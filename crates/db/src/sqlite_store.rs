//! Concrete SQLite store (`rusqlite`, bundled): the real implementation
//! behind the [`Store`] seam. Opens (creating if needed) the database
//! file, ensures the `settings` table exists, and exposes the settings
//! record read/write used by the HTTP layer.
//!
//! Settings row shape mirrors the original repository: a single row
//! with `id = 1` and a JSON `data` column. Reads merge over
//! [`crate::settings::merge_with_defaults`]; writes are atomic
//! read-merge-write upserts.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use serde_json::{Value, json};

use crate::settings::merge_with_defaults;
use crate::store::Store;

/// One cached `kv_get_all` result for a usage scope, keyed by an
/// exact fingerprint of everything that can change the rows:
///
/// - `write_gen`: bumped (while holding the connection lock) by
///   every `SqliteStore` method that writes `kv`, `usageHistory`,
///   `requestDetails`, or `usageDaily`, plus the raw-SQL
///   `Store::execute`/`query` seam and `replace_snapshot`.
///   SQLite's `data_version` does not move for same-connection
///   writes, so this covers them.
/// - `data_version` (`PRAGMA data_version`): incremented by SQLite
///   whenever *another* connection (a second store in this
///   process, or another process sharing the file) commits a
///   change. Same-connection writes do not move it, hence
///   `write_gen` above.
/// - `schema_version` (`PRAGMA schema_version`): covers DDL from
///   any connection (e.g. a compat table being dropped/created).
///
/// Together they are exact, not heuristic: if all three are
/// unchanged, no write that could affect the cached rows has
/// committed since they were read, so serving the clone is
/// byte-identical to re-reading. There is no TTL. (Raw access to
/// the private connection bypasses `write_gen`; it is not part of
/// the public API.)
type UsageRows = Vec<(String, Value)>;

struct CachedUsageRows {
    write_gen: u64,
    data_version: i64,
    schema_version: i64,
    rows: Arc<UsageRows>,
}

/// One queued `record_usage_detail` call waiting for the batch
/// leader to commit it. `result` is set exactly once, before the
/// waiting caller is woken; `Ok` means the batch transaction
/// containing this row committed.
struct PendingUsage {
    key: String,
    detail: Value,
    result: Mutex<Option<Result<(), String>>>,
}

impl PendingUsage {
    /// Record the outcome if not already recorded (a panicking
    /// leader's guard may race the normal completion path).
    fn complete(&self, result: Result<(), String>) {
        let mut slot = match self.result.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if slot.is_none() {
            *slot = Some(result);
        }
    }

    fn result(&self) -> Option<Result<(), String>> {
        let slot = match self.result.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        slot.clone()
    }
}

/// Group-commit queue for usage writes (see
/// `SqliteStore::record_usage_detail`). Every queued item has a
/// caller thread blocked waiting for its result, so a leader
/// handoff always has a waiter available to claim leadership.
#[derive(Default)]
struct UsageBatchState {
    queue: VecDeque<Arc<PendingUsage>>,
    leader_active: bool,
}

/// Max usage rows coalesced into one transaction. Bounds the
/// commit latency any one caller waits behind and the size of a
/// single WAL commit; excess rows form the next batch.
const USAGE_BATCH_MAX: usize = 128;
/// Batches one leader runs before handing leadership to a waiter,
/// so the leader's own (already-committed) request is not stuck
/// servicing an unbounded stream of later arrivals.
const USAGE_LEADER_TENURE_BATCHES: usize = 4;

/// Whole-batch failure. Only busy/locked failures are retried
/// row-by-row: those transactions definitely did not commit, so
/// a retry cannot double-count. Any other commit failure is
/// ambiguous (the commit may have landed despite the error), so
/// rows report the error instead of risking duplicate history /
/// daily / lifetime accounting.
enum BatchFailure {
    Retryable(String),
    Fatal(String),
}

impl BatchFailure {
    fn from_sqlite(e: rusqlite::Error) -> Self {
        let retryable = matches!(
            e.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        );
        if retryable {
            BatchFailure::Retryable(e.to_string())
        } else {
            BatchFailure::Fatal(e.to_string())
        }
    }

    fn message(self) -> String {
        match self {
            BatchFailure::Retryable(msg) | BatchFailure::Fatal(msg) => msg,
        }
    }
}

/// Compat-mirror table presence, probed once per batch.
struct UsageTables {
    history: bool,
    daily: bool,
    request: bool,
}

impl UsageTables {
    fn probe(conn: &rusqlite::Connection) -> Self {
        let mut tables = UsageTables {
            history: false,
            daily: false,
            request: false,
        };
        if let Ok(mut stmt) = conn.prepare(
            "SELECT name FROM sqlite_master WHERE type='table' \
             AND name IN ('usageHistory', 'usageDaily', 'requestDetails')",
        ) && let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0))
        {
            for name in rows.flatten() {
                match name.as_str() {
                    "usageHistory" => tables.history = true,
                    "usageDaily" => tables.daily = true,
                    "requestDetails" => tables.request = true,
                    _ => {}
                }
            }
        }
        tables
    }
}

/// Panic guard for the batch leader: if the leader thread
/// panics mid-batch, waiters must not hang forever and queued
/// rows must not be silently dropped. On unwind, leadership is
/// released and every in-flight/queued row is completed with an
/// error its caller can surface. Disarmed on normal exit.
struct UsageLeaderGuard<'a> {
    store: &'a SqliteStore,
    current: Vec<Arc<PendingUsage>>,
    armed: bool,
}

impl Drop for UsageLeaderGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let queued: Vec<Arc<PendingUsage>> = {
            let mut state = self.store.lock_usage_batch();
            state.leader_active = false;
            state.queue.drain(..).collect()
        };
        for pending in self.current.iter().chain(queued.iter()) {
            pending.complete(Err(
                "usage write leader panicked; row not recorded".to_string()
            ));
        }
        self.store.notify_usage_batch();
    }
}

pub struct SqliteStore {
    conn: Mutex<rusqlite::Connection>,
    write_gen: AtomicU64,
    /// Cache for the two large usage scopes only
    /// (`usageDetails` / `requestDetails`); small kv scopes are
    /// read directly so backup/export sweeps over many scopes do
    /// not retain copies. Lock order: `conn` before this.
    usage_cache: Mutex<HashMap<&'static str, CachedUsageRows>>,
    /// Group-commit state for `record_usage_detail`. Lock order:
    /// never hold this while acquiring `conn` (the leader drops it
    /// before executing a batch; waiters hold it only to check
    /// their result / claim leadership, then release it to lead).
    usage_batch: Mutex<UsageBatchState>,
    /// Woken whenever a batch completes or leadership is handed
    /// off. Waiters re-check their own result under `usage_batch`.
    usage_batch_cv: Condvar,
}

fn parse_local_date_key_from_ts(ts: &str) -> String {
    // `get`, not slicing: a multibyte timestamp can split a UTF-8
    // boundary at byte 10 and panic the usage-write path.
    if let Some(cand) = ts.get(0..10) {
        let b = cand.as_bytes();
        if b.len() == 10
            && b[4] == b'-'
            && b[7] == b'-'
            && b[0..4].iter().all(|c| c.is_ascii_digit())
        {
            return cand.to_string();
        }
    }
    now_iso_ms().get(..10).unwrap_or("1970-01-01").to_string()
}

fn num_f(v: &Value, keys: &[&str]) -> f64 {
    for k in keys {
        if let Some(n) = v.get(*k).and_then(Value::as_f64) {
            return n;
        }
    }
    0.0
}

fn add_counter_into(
    map: &mut serde_json::Map<String, Value>,
    key: &str,
    vals: (f64, f64, f64, f64),
    meta: &Value,
) {
    let entry = map.entry(key.to_string()).or_insert_with(|| {
        let mut m = serde_json::Map::new();
        m.insert("requests".to_string(), json!(0));
        m.insert("promptTokens".to_string(), json!(0));
        m.insert("completionTokens".to_string(), json!(0));
        m.insert("cachedTokens".to_string(), json!(0));
        m.insert("cost".to_string(), json!(0));
        if let Some(mo) = meta.as_object() {
            for (k, v) in mo {
                m.insert(k.clone(), v.clone());
            }
        }
        Value::Object(m)
    });
    if let Some(obj) = entry.as_object_mut() {
        let req = obj.get("requests").and_then(Value::as_f64).unwrap_or(0.0) + 1.0;
        obj.insert("requests".to_string(), json!(req as i64));
        for (k, delta) in [
            ("promptTokens", vals.0),
            ("completionTokens", vals.1),
            ("cachedTokens", vals.2),
            ("cost", vals.3),
        ] {
            let cur = obj.get(k).and_then(Value::as_f64).unwrap_or(0.0);
            obj.insert(k.to_string(), json!(cur + delta));
        }
    }
}

fn aggregate_detail_into_day(day: &mut Value, detail: &Value) {
    let tokens = detail.get("tokens").cloned().unwrap_or(Value::Null);
    let prompt = {
        let t = num_f(&tokens, &["prompt_tokens", "input_tokens"]);
        if t != 0.0 {
            t
        } else {
            num_f(detail, &["promptTokens"])
        }
    };
    let completion = {
        let t = num_f(&tokens, &["completion_tokens", "output_tokens"]);
        if t != 0.0 {
            t
        } else {
            num_f(detail, &["completionTokens"])
        }
    };
    let cached = {
        let t = num_f(&tokens, &["cached_tokens", "cache_read_input_tokens"]);
        if t != 0.0 {
            t
        } else {
            num_f(detail, &["cachedTokens"])
        }
    };
    let cost = num_f(detail, &["cost"]);
    let vals = (prompt, completion, cached, cost);
    if let Some(obj) = day.as_object_mut() {
        let req = obj.get("requests").and_then(Value::as_f64).unwrap_or(0.0) + 1.0;
        obj.insert("requests".to_string(), json!(req as i64));
        for (k, delta) in [
            ("promptTokens", prompt),
            ("completionTokens", completion),
            ("cachedTokens", cached),
            ("cost", cost),
        ] {
            let cur = obj.get(k).and_then(Value::as_f64).unwrap_or(0.0);
            obj.insert(k.to_string(), json!(cur + delta));
        }
        for map_name in [
            "byProvider",
            "byModel",
            "byAccount",
            "byApiKey",
            "byEndpoint",
        ] {
            if !obj.contains_key(map_name) {
                obj.insert(map_name.to_string(), json!({}));
            }
        }
        let provider = detail
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let model = detail
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let conn_id = detail
            .get("connectionId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let api_key_raw = detail.get("apiKey").and_then(Value::as_str).unwrap_or("");
        let endpoint_raw = detail.get("endpoint").and_then(Value::as_str).unwrap_or("");
        if !provider.is_empty()
            && let Some(m) = obj.get_mut("byProvider").and_then(Value::as_object_mut)
        {
            add_counter_into(m, &provider, vals, &json!({}));
        }
        let model_key = if !provider.is_empty() {
            format!("{model}|{provider}")
        } else {
            model.clone()
        };
        if let Some(m) = obj.get_mut("byModel").and_then(Value::as_object_mut) {
            add_counter_into(
                m,
                &model_key,
                vals,
                &json!({"rawModel":model,"provider":provider}),
            );
        }
        if !conn_id.is_empty()
            && let Some(m) = obj.get_mut("byAccount").and_then(Value::as_object_mut)
        {
            add_counter_into(
                m,
                &conn_id,
                vals,
                &json!({"rawModel":model,"provider":provider}),
            );
        }
        let api_key_val = if api_key_raw.is_empty() {
            "local-no-key".to_string()
        } else {
            api_key_raw.to_string()
        };
        let ak_key = format!(
            "{}|{}|{}",
            api_key_val,
            model,
            if provider.is_empty() {
                "unknown"
            } else {
                provider.as_str()
            }
        );
        let api_key_field = if api_key_raw.is_empty() {
            Value::Null
        } else {
            Value::String(api_key_raw.to_string())
        };
        if let Some(m) = obj.get_mut("byApiKey").and_then(Value::as_object_mut) {
            add_counter_into(
                m,
                &ak_key,
                vals,
                &json!({"rawModel":model,"provider":provider,"apiKey":api_key_field}),
            );
        }
        let endpoint = if endpoint_raw.is_empty() {
            "Unknown".to_string()
        } else {
            endpoint_raw.to_string()
        };
        let ep_key = format!(
            "{}|{}|{}",
            endpoint,
            model,
            if provider.is_empty() {
                "unknown"
            } else {
                provider.as_str()
            }
        );
        if let Some(m) = obj.get_mut("byEndpoint").and_then(Value::as_object_mut) {
            add_counter_into(
                m,
                &ep_key,
                vals,
                &json!({"endpoint":endpoint,"rawModel":model,"provider":provider}),
            );
        }
    }
}
impl SqliteStore {
    fn ensure_tables(conn: &rusqlite::Connection) -> Result<(), String> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS settings (id INTEGER PRIMARY KEY, data TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS apiKeys (id TEXT PRIMARY KEY, key TEXT UNIQUE NOT NULL, name TEXT, machineId TEXT, isActive INTEGER DEFAULT 1, createdAt TEXT NOT NULL, accessRestricted INTEGER DEFAULT 0, accessAllow TEXT);
             CREATE INDEX IF NOT EXISTS idx_ak_key ON apiKeys(key);
             CREATE TABLE IF NOT EXISTS combos (id TEXT PRIMARY KEY, name TEXT UNIQUE NOT NULL, kind TEXT, models TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS idx_combo_name ON combos(name);
             CREATE TABLE IF NOT EXISTS providerConnections (id TEXT PRIMARY KEY, provider TEXT NOT NULL, authType TEXT NOT NULL, name TEXT, email TEXT, priority INTEGER, isActive INTEGER DEFAULT 1, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS idx_pc_provider ON providerConnections(provider);
             CREATE INDEX IF NOT EXISTS idx_pc_provider_active ON providerConnections(provider, isActive);
             CREATE INDEX IF NOT EXISTS idx_pc_priority ON providerConnections(provider, priority);
             CREATE TABLE IF NOT EXISTS providerNodes (id TEXT PRIMARY KEY, type TEXT, name TEXT, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS idx_pn_type ON providerNodes(type);
             CREATE TABLE IF NOT EXISTS proxyPools (id TEXT PRIMARY KEY, isActive INTEGER DEFAULT 1, testStatus TEXT, data TEXT NOT NULL, createdAt TEXT NOT NULL, updatedAt TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS idx_pp_active ON proxyPools(isActive);
             CREATE INDEX IF NOT EXISTS idx_pp_status ON proxyPools(testStatus);
             CREATE TABLE IF NOT EXISTS kv (scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (scope, key));
             CREATE INDEX IF NOT EXISTS idx_kv_scope ON kv(scope);
             CREATE TABLE IF NOT EXISTS usageHistory (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, apiKey TEXT, endpoint TEXT, promptTokens INTEGER DEFAULT 0, completionTokens INTEGER DEFAULT 0, cost REAL DEFAULT 0, status TEXT, tokens TEXT, meta TEXT);
             CREATE INDEX IF NOT EXISTS idx_uh_ts ON usageHistory(timestamp DESC);
             CREATE INDEX IF NOT EXISTS idx_uh_provider ON usageHistory(provider);
             CREATE INDEX IF NOT EXISTS idx_uh_model ON usageHistory(model);
             CREATE INDEX IF NOT EXISTS idx_uh_conn ON usageHistory(connectionId);
             CREATE TABLE IF NOT EXISTS usageDaily (dateKey TEXT PRIMARY KEY, data TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS _meta (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE IF NOT EXISTS requestDetails (id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, status TEXT, data TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS idx_rd_ts ON requestDetails(timestamp DESC);
             CREATE INDEX IF NOT EXISTS idx_rd_provider ON requestDetails(provider);
             CREATE INDEX IF NOT EXISTS idx_rd_model ON requestDetails(model);
             CREATE INDEX IF NOT EXISTS idx_rd_conn ON requestDetails(connectionId);
             CREATE TABLE IF NOT EXISTS accountLocks (connectionId TEXT NOT NULL, provider TEXT NOT NULL DEFAULT '', model TEXT NOT NULL DEFAULT '__all', lockedUntilMs INTEGER NOT NULL, backoffLevel INTEGER NOT NULL DEFAULT 0, reason TEXT, updatedAtMs INTEGER NOT NULL, PRIMARY KEY (connectionId, model));
             CREATE INDEX IF NOT EXISTS idx_al_until ON accountLocks(lockedUntilMs);
             CREATE INDEX IF NOT EXISTS idx_al_provider ON accountLocks(provider);",
        )
        .map_err(|e| e.to_string())?;
        Self::backfill_account_locks(conn)
    }

    /// One-time migration: copy legacy flat `modelLock_*` /
    /// `rateLimitedUntil` fields from connection JSON into
    /// `accountLocks`. Guarded by `_meta` so a lock cleared after
    /// migration is never resurrected from the stale legacy field
    /// on the next open.
    fn backfill_account_locks(conn: &rusqlite::Connection) -> Result<(), String> {
        let done: Option<String> = conn
            .query_row(
                "SELECT value FROM _meta WHERE key = 'accountLocksBackfillV1'",
                [],
                |r| r.get(0),
            )
            .ok();
        if done.is_some() {
            return Ok(());
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let mut stmt = conn
            .prepare("SELECT id, provider, data FROM providerConnections")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut locks = Vec::new();
        for row in rows {
            let (id, provider, data) = row.map_err(|e| e.to_string())?;
            let mut record: Value = serde_json::from_str(&data).unwrap_or_else(|_| json!({}));
            if let Value::Object(ref mut m) = record {
                m.entry("id".to_string()).or_insert_with(|| json!(id));
                m.entry("provider".to_string())
                    .or_insert_with(|| json!(provider));
            }
            locks.extend(crate::account_locks::legacy_locks_from_connection(
                &record, now_ms,
            ));
        }
        drop(stmt);
        for lock in &locks {
            conn.execute(
                "INSERT INTO accountLocks(connectionId, provider, model, lockedUntilMs, backoffLevel, reason, updatedAtMs)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(connectionId, model) DO UPDATE SET
                   lockedUntilMs = MAX(lockedUntilMs, excluded.lockedUntilMs),
                   backoffLevel = MAX(backoffLevel, excluded.backoffLevel)",
                rusqlite::params![
                    lock.connection_id,
                    lock.provider,
                    lock.model,
                    lock.locked_until_ms,
                    lock.backoff_level,
                    lock.reason,
                    lock.updated_at_ms
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        conn.execute(
            "INSERT OR REPLACE INTO _meta(key, value) VALUES('accountLocksBackfillV1', ?1)",
            [now_ms.to_string()],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Connection pragmas: WAL journal + `synchronous=NORMAL` +
    /// a busy timeout.
    ///
    /// The per-request usage write is one small transaction
    /// (group-committed across concurrent chats, see
    /// `record_usage_detail`); under the default rollback journal with
    /// `synchronous=FULL` each one fsyncs the journal and the DB
    /// file. WAL appends to the log instead, and `NORMAL` in WAL
    /// mode syncs the WAL only at checkpoint boundaries: commits
    /// survive a process crash, and only an OS crash / power loss
    /// can drop the most recent transactions (the DB itself is
    /// never corrupted). `busy_timeout` lets the several store
    /// instances that share one file (server, gateway usage
    /// writer, background refresh) wait out each other's write
    /// locks instead of failing with `SQLITE_BUSY`.
    ///
    /// The NORMAL-vs-FULL tradeoff, measured write latency, and
    /// the backup/restore/file-copy rules that follow from WAL
    /// are documented in `docs/db-durability.md`; crash recovery
    /// is covered by `crates/db/tests/durability.rs`.
    ///
    /// Best-effort: if WAL is unavailable (in-memory DB, a
    /// filesystem without shared-memory support) the journal mode
    /// stays as-is and `synchronous` is left at its default —
    /// `NORMAL` is only paired with WAL, never with the rollback
    /// journal, where it would weaken durability further.
    fn configure(conn: &rusqlite::Connection) {
        let _ = conn.execute_batch("PRAGMA busy_timeout = 5000");
        let mode: Option<String> = conn
            .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
            .ok();
        if mode
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("wal"))
        {
            let _ = conn.execute_batch("PRAGMA synchronous = NORMAL");
        }
    }

    fn new(conn: rusqlite::Connection) -> Self {
        Self {
            conn: Mutex::new(conn),
            write_gen: AtomicU64::new(0),
            usage_cache: Mutex::new(HashMap::new()),
            usage_batch: Mutex::new(UsageBatchState::default()),
            usage_batch_cv: Condvar::new(),
        }
    }

    /// Invalidate cached usage rows after a write through this
    /// store. Callers hold the connection lock, so a concurrent
    /// `kv_get_all` either fingerprints before the write (old
    /// generation, old rows) or after it (new generation) — never
    /// a mix. Bumping on a write that later fails or turns out to
    /// be a no-op only costs one cache miss.
    fn bump_write_gen(&self) {
        self.write_gen.fetch_add(1, Ordering::SeqCst);
    }

    /// Open the database at `path` (parent dirs via the caller or
    /// created here), creating the tables if absent.
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
        {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let conn = rusqlite::Connection::open(path).map_err(|e| e.to_string())?;
        Self::configure(&conn);
        Self::ensure_tables(&conn)?;
        Ok(Self::new(conn))
    }

    /// In-memory store (tests, ephemeral runs).
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = rusqlite::Connection::open_in_memory().map_err(|e| e.to_string())?;
        Self::configure(&conn);
        Self::ensure_tables(&conn)?;
        Ok(Self::new(conn))
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, rusqlite::Connection>, String> {
        match self.conn.lock() {
            Ok(g) => Ok(g),
            Err(poisoned) => Ok(poisoned.into_inner()),
        }
    }

    /// Raw stored settings object (`{}` when no row exists yet).
    pub fn read_raw_settings(&self) -> Result<Value, String> {
        let conn = self.lock()?;
        Ok(Self::raw_settings_conn(&conn))
    }

    fn raw_settings_conn(conn: &rusqlite::Connection) -> Value {
        let row: Option<String> = conn
            .query_row("SELECT data FROM settings WHERE id = 1", [], |r| r.get(0))
            .ok();
        match row {
            Some(text) => serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({})),
            None => serde_json::json!({}),
        }
    }

    /// Stored settings merged over the defaults (the `getSettings` read).
    pub fn get_settings(&self) -> Result<Value, String> {
        merge_with_defaults(self.read_raw_settings()?)
    }

    /// Atomic read-merge-write of `updates` over the stored record,
    /// returning the merged-with-defaults view (the `updateSettings` write).
    pub fn update_settings(&self, updates: &Value) -> Result<Value, String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let current: Value = tx
            .query_row("SELECT data FROM settings WHERE id = 1", [], |r| {
                r.get::<_, String>(0)
            })
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        let mut next = match current {
            Value::Object(m) => m,
            _ => serde_json::Map::new(),
        };
        if let Value::Object(u) = updates {
            for (k, v) in u {
                next.insert(k.clone(), v.clone());
            }
        }
        let text = serde_json::to_string(&Value::Object(next)).map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO settings(id, data) VALUES(1, ?1) ON CONFLICT(id) DO UPDATE SET data = excluded.data",
            [text],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        drop(conn);
        self.get_settings()
    }

    // ---- apiKeys ------------------------------------------------------------

    fn key_row_to_value(row: &rusqlite::Row<'_>) -> Result<Value, rusqlite::Error> {
        let restricted: i64 = row.get("accessRestricted").unwrap_or(0);
        let allow_text: Option<String> = row.get("accessAllow")?;
        let allow: Value = allow_text
            .as_deref()
            .and_then(|t| serde_json::from_str(t).ok())
            .unwrap_or_else(|| serde_json::json!([]));
        let active: i64 = row.get("isActive").unwrap_or(1);
        Ok(serde_json::json!({
            "id": row.get::<_, String>("id")?,
            "key": row.get::<_, String>("key")?,
            "name": row.get::<_, Option<String>>("name")?,
            "machineId": row.get::<_, Option<String>>("machineId")?,
            "isActive": active == 1,
            "createdAt": row.get::<_, String>("createdAt")?,
            "access": {"restricted": restricted == 1, "allow": allow},
        }))
    }

    const KEY_COLS: &'static str =
        "id, key, name, machineId, isActive, createdAt, accessRestricted, accessAllow";

    pub fn get_api_keys(&self) -> Result<Vec<Value>, String> {
        let conn = self.lock()?;
        Self::api_keys_conn(&conn)
    }

    fn api_keys_conn(conn: &rusqlite::Connection) -> Result<Vec<Value>, String> {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {KEY} FROM apiKeys ORDER BY createdAt ASC",
                KEY = Self::KEY_COLS
            ))
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], Self::key_row_to_value)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, rusqlite::Error>>()
            .map_err(|e| e.to_string())
    }

    pub fn get_api_key_by_id(&self, id: &str) -> Result<Option<Value>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {KEY} FROM apiKeys WHERE id = ?1",
                KEY = Self::KEY_COLS
            ))
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([id], Self::key_row_to_value)
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(r) => Ok(Some(r.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    // One argument per `apiKeys` column, mirroring the JS insert;
    // callers (server crate) pass them positionally.
    #[allow(clippy::too_many_arguments)]
    pub fn create_api_key(
        &self,
        name: &Value,
        machine_id: &str,
        key: &str,
        id: &str,
        created_at: &str,
        access_restricted: i64,
        access_allow: &str,
    ) -> Result<Value, String> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO apiKeys(id, key, name, machineId, isActive, createdAt, accessRestricted, accessAllow) VALUES(?1, ?2, ?3, ?4, 1, ?5, ?6, ?7)",
            rusqlite::params![id, key, name.as_str(), machine_id, created_at, access_restricted, access_allow],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        self.get_api_key_by_id(id)?
            .ok_or_else(|| "created key vanished".to_string())
    }

    pub fn update_api_key(
        &self,
        id: &str,
        is_active: Option<i64>,
        access_restricted: Option<i64>,
        access_allow: Option<String>,
    ) -> Result<Option<Value>, String> {
        let existing = self.get_api_key_by_id(id)?;
        let Some(cur) = existing else { return Ok(None) };
        let conn = self.lock()?;
        conn.execute(
            "UPDATE apiKeys SET isActive = ?1, accessRestricted = ?2, accessAllow = ?3 WHERE id = ?4",
            rusqlite::params![
                is_active.unwrap_or(if cur["isActive"] == serde_json::json!(true) { 1 } else { 0 }),
                access_restricted.unwrap_or(if cur["access"]["restricted"] == serde_json::json!(true) { 1 } else { 0 }),
                access_allow.unwrap_or_else(|| fallback_allow_text(&cur)),
                id
            ],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        self.get_api_key_by_id(id)
    }

    /// `validateApiKey(key)`: row exists and `isActive === 1`.
    pub fn validate_api_key(&self, key: &str) -> Result<bool, String> {
        let conn = self.lock()?;
        let row: Option<i64> = conn
            .query_row("SELECT isActive FROM apiKeys WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .ok();
        Ok(row == Some(1))
    }

    pub fn delete_api_key(&self, id: &str) -> Result<bool, String> {
        let conn = self.lock()?;
        let n = conn
            .execute("DELETE FROM apiKeys WHERE id = ?1", [id])
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    // ---- combos ---------------------------------------------------------------

    fn combo_row_to_value(row: &rusqlite::Row<'_>) -> Result<Value, rusqlite::Error> {
        let models_text: String = row.get("models")?;
        Ok(serde_json::json!({
            "id": row.get::<_, String>("id")?,
            "name": row.get::<_, String>("name")?,
            "kind": row.get::<_, Option<String>>("kind")?,
            "models": serde_json::from_str::<Value>(&models_text).unwrap_or_else(|_| serde_json::json!([])),
            "createdAt": row.get::<_, String>("createdAt")?,
            "updatedAt": row.get::<_, String>("updatedAt")?,
        }))
    }

    pub fn get_combos(&self) -> Result<Vec<Value>, String> {
        let conn = self.lock()?;
        Self::combos_conn(&conn)
    }

    fn combos_conn(conn: &rusqlite::Connection) -> Result<Vec<Value>, String> {
        let mut stmt = conn
            .prepare("SELECT id, name, kind, models, createdAt, updatedAt FROM combos ORDER BY createdAt ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], Self::combo_row_to_value)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, rusqlite::Error>>()
            .map_err(|e| e.to_string())
    }

    pub fn get_combo_by_id(&self, id: &str) -> Result<Option<Value>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, kind, models, createdAt, updatedAt FROM combos WHERE id = ?1",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([id], Self::combo_row_to_value)
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(r) => Ok(Some(r.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    pub fn get_combo_by_name(&self, name: &str) -> Result<Option<Value>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, kind, models, createdAt, updatedAt FROM combos WHERE name = ?1",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([name], Self::combo_row_to_value)
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(r) => Ok(Some(r.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    pub fn create_combo(
        &self,
        id: &str,
        name: &str,
        kind: Option<&str>,
        models: &Value,
        now_iso: &str,
    ) -> Result<Value, String> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO combos(id, name, kind, models, createdAt, updatedAt) VALUES(?1, ?2, ?3, ?4, ?5, ?5)",
            rusqlite::params![id, name, kind, models.to_string(), now_iso],
        )
        .map_err(|e| e.to_string())?;
        drop(conn);
        self.get_combo_by_id(id)?
            .ok_or_else(|| "created combo vanished".to_string())
    }

    pub fn update_combo(
        &self,
        id: &str,
        name: &str,
        kind: Option<&str>,
        models: &Value,
        now_iso: &str,
    ) -> Result<Option<Value>, String> {
        let conn = self.lock()?;
        let n = conn
            .execute(
                "UPDATE combos SET name = ?1, kind = ?2, models = ?3, updatedAt = ?4 WHERE id = ?5",
                rusqlite::params![name, kind, models.to_string(), now_iso, id],
            )
            .map_err(|e| e.to_string())?;
        drop(conn);
        if n == 0 {
            return Ok(None);
        }
        self.get_combo_by_id(id)
    }

    pub fn delete_combo(&self, id: &str) -> Result<bool, String> {
        let conn = self.lock()?;
        let n = conn
            .execute("DELETE FROM combos WHERE id = ?1", [id])
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }
}

fn json_obj(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| serde_json::json!({}))
}

fn json_text(v: &Value) -> String {
    v.to_string()
}

// ---- providerConnections (connectionsRepo) ---------------------------------

fn conn_row_to_value(row: &rusqlite::Row<'_>) -> Result<Value, rusqlite::Error> {
    let data_text: String = row.get("data")?;
    let mut obj = match json_obj(&data_text) {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    let active: i64 = row.get("isActive").unwrap_or(1);
    let put = |obj: &mut serde_json::Map<String, Value>, k: &str, v: Value| {
        obj.insert(k.to_string(), v);
    };
    put(&mut obj, "id", Value::String(row.get::<_, String>("id")?));
    put(
        &mut obj,
        "provider",
        Value::String(row.get::<_, String>("provider")?),
    );
    put(
        &mut obj,
        "authType",
        Value::String(row.get::<_, String>("authType")?),
    );
    put(
        &mut obj,
        "name",
        row.get::<_, Option<String>>("name")?
            .map_or(Value::Null, Value::String),
    );
    put(
        &mut obj,
        "email",
        row.get::<_, Option<String>>("email")?
            .map_or(Value::Null, Value::String),
    );
    put(
        &mut obj,
        "priority",
        row.get::<_, Option<i64>>("priority")?
            .map_or(Value::Null, Value::from),
    );
    put(&mut obj, "isActive", Value::Bool(active == 1));
    put(
        &mut obj,
        "createdAt",
        Value::String(row.get::<_, String>("createdAt")?),
    );
    put(
        &mut obj,
        "updatedAt",
        Value::String(row.get::<_, String>("updatedAt")?),
    );
    Ok(Value::Object(obj))
}

/// Typed `providerConnections` columns split out by [`conn_split`]:
/// `(id, provider, authType, name, email, priority, isActive, data)`.
type ConnRowParts = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<i64>,
    i64,
    String,
);

/// `connToRow` split: typed columns out of a connection object; the
/// remaining fields serialize into the JSON `data` column.
fn conn_split(c: &Value) -> ConnRowParts {
    let get = |k: &str| c.get(k).cloned().unwrap_or(Value::Null);
    let mut rest = serde_json::Map::new();
    if let Value::Object(o) = c {
        for (k, v) in o {
            match k.as_str() {
                "id" | "provider" | "authType" | "name" | "email" | "priority" | "isActive"
                | "createdAt" | "updatedAt" => {}
                _ => {
                    rest.insert(k.clone(), v.clone());
                }
            }
        }
    }
    let active = if get("isActive") == Value::Bool(false) {
        0
    } else {
        1
    };
    (
        get("id").as_str().unwrap_or_default().to_string(),
        get("provider").as_str().unwrap_or_default().to_string(),
        get("authType").as_str().unwrap_or_default().to_string(),
        get("name").as_str().map(str::to_string),
        get("email").as_str().map(str::to_string),
        get("priority").as_i64(),
        active,
        json_text(&Value::Object(rest)),
    )
}

const CONN_COLS: &str =
    "id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt";

impl SqliteStore {
    pub fn get_provider_connections(
        &self,
        provider: Option<&str>,
        is_active: Option<bool>,
    ) -> Result<Vec<Value>, String> {
        let conn = self.lock()?;
        Self::provider_connections_conn(&conn, provider, is_active)
    }

    fn provider_connections_conn(
        conn: &rusqlite::Connection,
        provider: Option<&str>,
        is_active: Option<bool>,
    ) -> Result<Vec<Value>, String> {
        let (mut sql, mut params): (String, Vec<rusqlite::types::Value>) = (
            format!("SELECT {CONN_COLS} FROM providerConnections"),
            Vec::new(),
        );
        let mut clauses: Vec<String> = Vec::new();
        if let Some(p) = provider {
            clauses.push(format!("provider = ?{}", params.len() + 1));
            params.push(rusqlite::types::Value::Text(p.to_string()));
        }
        if let Some(a) = is_active {
            clauses.push(format!("isActive = ?{}", params.len() + 1));
            params.push(rusqlite::types::Value::Integer(if a { 1 } else { 0 }));
        }
        if !clauses.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&clauses.join(" AND "));
        }
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params), conn_row_to_value)
            .map_err(|e| e.to_string())?;
        let mut list: Vec<Value> = rows
            .collect::<Result<Vec<_>, rusqlite::Error>>()
            .map_err(|e| e.to_string())?;
        // JS: stable sort by (priority || 999) asc.
        list.sort_by_key(|c| {
            c.get("priority")
                .and_then(Value::as_i64)
                .filter(|p| *p != 0)
                .unwrap_or(999)
        });
        Ok(list)
    }

    pub fn get_provider_connection_by_id(&self, id: &str) -> Result<Option<Value>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {CONN_COLS} FROM providerConnections WHERE id = ?1"
            ))
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([id], conn_row_to_value)
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(r) => Ok(Some(r.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    pub fn get_connections_by_provider(&self, provider: &str) -> Result<Vec<Value>, String> {
        self.get_provider_connections(Some(provider), None)
    }

    fn conn_upsert(&self, c: &Value) -> Result<(), String> {
        let (id, provider, auth_type, name, email, priority, active, data) = conn_split(c);
        let created = c
            .get("createdAt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let updated = c
            .get("updatedAt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO providerConnections(id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO UPDATE SET provider=excluded.provider, authType=excluded.authType, name=excluded.name,
               email=excluded.email, priority=excluded.priority, isActive=excluded.isActive, data=excluded.data, updatedAt=excluded.updatedAt",
            rusqlite::params![id, provider, auth_type, name, email, priority, active, data, created, updated],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn create_provider_connection(&self, data: &Value) -> Result<Value, String> {
        let now = now_iso_ms();
        let str_of = |k: &str| data.get(k).and_then(Value::as_str).map(str::to_string);
        let provider = str_of("provider").unwrap_or_default();
        let auth_type = data
            .get("authType")
            .and_then(Value::as_str)
            .unwrap_or("oauth")
            .to_string();
        let is_apikey_named = auth_type == "apikey"
            && data
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
        let pool: Vec<Value> = if is_apikey_named {
            let name = data["name"].as_str().unwrap_or_default();
            self.get_provider_connections(Some(&provider), None)?
                .into_iter()
                .filter(|c| {
                    c.get("authType").and_then(Value::as_str) == Some("apikey")
                        && c.get("name").and_then(Value::as_str) == Some(name)
                })
                .collect()
        } else {
            self.get_connections_by_provider(&provider)?
        };
        let pool_size = if is_apikey_named {
            self.get_connections_by_provider(&provider)?.len()
        } else {
            pool.len()
        };

        let mut existing_id: Option<String> = None;
        if auth_type == "oauth" {
            if let Some(email) = data
                .get("email")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let incoming_ws = data
                    .get("providerSpecificData")
                    .and_then(|p| p.get("chatgptAccountId"))
                    .cloned();
                let incoming_user = data
                    .get("providerSpecificData")
                    .and_then(|p| p.get("username"))
                    .cloned();
                let truthy =
                    |v: &Value| !v.is_null() && v.as_str().map(|s| !s.is_empty()).unwrap_or(true);
                for c in &pool {
                    if c.get("authType").and_then(Value::as_str) != Some("oauth")
                        || c.get("email").and_then(Value::as_str) != Some(email)
                    {
                        continue;
                    }
                    let ex_ws = c
                        .get("providerSpecificData")
                        .and_then(|p| p.get("chatgptAccountId"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let ex_user = c
                        .get("providerSpecificData")
                        .and_then(|p| p.get("username"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let hit = if provider == "codex" {
                        truthy(incoming_ws.as_ref().unwrap_or(&Value::Null))
                            && truthy(&ex_ws)
                            && incoming_ws == Some(ex_ws.clone())
                    } else if truthy(incoming_ws.as_ref().unwrap_or(&Value::Null)) && truthy(&ex_ws)
                    {
                        incoming_ws == Some(ex_ws.clone())
                    } else if truthy(incoming_ws.as_ref().unwrap_or(&Value::Null)) || truthy(&ex_ws)
                    {
                        false
                    } else if truthy(incoming_user.as_ref().unwrap_or(&Value::Null))
                        && truthy(&ex_user)
                    {
                        incoming_user == Some(ex_user.clone())
                    } else {
                        !(truthy(incoming_user.as_ref().unwrap_or(&Value::Null))
                            || truthy(&ex_user))
                    };
                    if hit {
                        existing_id = c.get("id").and_then(Value::as_str).map(str::to_string);
                        break;
                    }
                }
            }
        } else if is_apikey_named {
            let name = data["name"].as_str().unwrap_or_default();
            for c in &pool {
                if c.get("authType").and_then(Value::as_str) == Some("apikey")
                    && c.get("name").and_then(Value::as_str) == Some(name)
                {
                    existing_id = c.get("id").and_then(Value::as_str).map(str::to_string);
                    break;
                }
            }
        }

        let mut conn_obj: serde_json::Map<String, Value>;
        if let Some(eid) = existing_id {
            let existing = self
                .get_provider_connection_by_id(&eid)?
                .ok_or_else(|| "existing connection vanished".to_string())?;
            if data.get("allowOverwrite") == Some(&Value::Bool(false)) {
                let name = existing
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return Err(format!(
                    "PROVIDER_NAME_CONFLICT\u{1f}{eid}\u{1f}{name}\u{1f}A connection named \"{name}\" already exists for provider \"{provider}\". Pass allowOverwrite: true to replace it."
                ));
            }
            let normalized = reset_health_on_activation(&existing, data);
            let mut merged = existing.as_object().cloned().unwrap_or_default();
            if let Value::Object(n) = normalized {
                for (k, v) in n {
                    merged.insert(k, v);
                }
            }
            merged.insert("updatedAt".into(), Value::String(now));
            conn_obj = merged;
            let val = Value::Object(conn_obj.clone());
            self.conn_upsert(&val)?;
            return Ok(val);
        }

        let mut connection_name = data
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if connection_name.is_none() && (auth_type == "oauth" || auth_type == "access_token") {
            let fallback = data
                .get("email")
                .and_then(Value::as_str)
                .map(str::to_string);
            connection_name = Some(
                derive_connection_name(data, fallback.as_deref())
                    .unwrap_or_else(|| format!("Account {}", pool_size + 1)),
            );
        }
        let priority = match data
            .get("priority")
            .and_then(Value::as_i64)
            .filter(|p| *p != 0)
        {
            Some(p) => p,
            None => {
                let max = pool
                    .iter()
                    .filter_map(|c| c.get("priority").and_then(Value::as_i64))
                    .max()
                    .unwrap_or(0);
                max + 1
            }
        };
        conn_obj = serde_json::Map::new();
        conn_obj.insert("id".into(), Value::String(new_uuid_v4()));
        conn_obj.insert("provider".into(), Value::String(provider.clone()));
        conn_obj.insert("authType".into(), Value::String(auth_type));
        conn_obj.insert(
            "name".into(),
            connection_name.map_or(Value::Null, Value::String),
        );
        conn_obj.insert("priority".into(), Value::from(priority));
        conn_obj.insert(
            "isActive".into(),
            Value::Bool(
                data.get("isActive")
                    .is_none_or(|v| v != &Value::Bool(false)),
            ),
        );
        conn_obj.insert("createdAt".into(), Value::String(now.clone()));
        conn_obj.insert("updatedAt".into(), Value::String(now));
        const OPTIONAL: &[&str] = &[
            "displayName",
            "email",
            "globalPriority",
            "defaultModel",
            "accessToken",
            "refreshToken",
            "expiresAt",
            "tokenType",
            "scope",
            "projectId",
            "apiKey",
            "testStatus",
            "lastTested",
            "lastError",
            "lastErrorAt",
            "rateLimitedUntil",
            "expiresIn",
            "errorCode",
            "consecutiveUseCount",
            "idToken",
            "lastRefreshAt",
        ];
        for f in OPTIONAL {
            if let Some(v) = data.get(f)
                && !v.is_null()
            {
                conn_obj.insert(f.to_string(), v.clone());
            }
        }
        if let Some(psd) = data.get("providerSpecificData")
            && psd.as_object().is_some_and(|o| !o.is_empty())
        {
            conn_obj.insert("providerSpecificData".into(), psd.clone());
        }
        if let Some(email) = data.get("email") {
            conn_obj.insert("email".into(), email.clone());
        }
        let val = Value::Object(conn_obj);
        self.conn_upsert(&val)?;
        Ok(val)
    }

    pub fn update_provider_connection(
        &self,
        id: &str,
        data: &Value,
    ) -> Result<Option<Value>, String> {
        let existing = match self.get_provider_connection_by_id(id)? {
            Some(e) => e,
            None => return Ok(None),
        };
        let normalized = reset_health_on_activation(&existing, data);
        let mut merged = existing.as_object().cloned().unwrap_or_default();
        if let Value::Object(n) = normalized {
            for (k, v) in n {
                merged.insert(k, v);
            }
        }
        merged.insert("updatedAt".into(), Value::String(now_iso_ms()));
        let val = Value::Object(merged);
        self.conn_upsert(&val)?;
        let is_priority_patch = data.as_object().is_some_and(|o| o.contains_key("priority"));
        let out = self.get_provider_connection_by_id(id)?;
        if is_priority_patch
            && let Some(cur) = &out
            && let Some(p) = cur
                .get("provider")
                .and_then(Value::as_str)
                .map(str::to_string)
        {
            self.reorder_provider_connections(&p)?;
        }
        Ok(out)
    }

    pub fn delete_provider_connection(&self, id: &str) -> Result<bool, String> {
        let provider = {
            let conn = self.lock()?;
            let row: Option<String> = conn
                .query_row(
                    "SELECT provider FROM providerConnections WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .ok();
            match row {
                None => return Ok(false),
                Some(p) => {
                    conn.execute("DELETE FROM providerConnections WHERE id = ?1", [id])
                        .map_err(|e| e.to_string())?;
                    p
                }
            }
        };
        self.reorder_provider_connections(&provider)?;
        Ok(true)
    }

    pub fn delete_provider_connections_by_provider(&self, provider: &str) -> Result<usize, String> {
        let before = self.get_connections_by_provider(provider)?.len();
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM providerConnections WHERE provider = ?1",
            [provider],
        )
        .map_err(|e| e.to_string())?;
        Ok(before)
    }

    pub fn reorder_provider_connections(&self, provider: &str) -> Result<(), String> {
        let mut list = self.get_connections_by_provider(provider)?;
        list.sort_by(|a, b| {
            let pa = a.get("priority").and_then(Value::as_i64).unwrap_or(0);
            let pb = b.get("priority").and_then(Value::as_i64).unwrap_or(0);
            pa.cmp(&pb).then_with(|| {
                let ua = a
                    .get("updatedAt")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let ub = b
                    .get("updatedAt")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                ub.cmp(ua)
            })
        });
        let conn = self.lock()?;
        for (i, c) in list.iter().enumerate() {
            let want = (i + 1) as i64;
            let cur = c.get("priority").and_then(Value::as_i64).unwrap_or(0);
            if cur != want
                && let Some(cid) = c.get("id").and_then(Value::as_str)
            {
                conn.execute(
                    "UPDATE providerConnections SET priority = ?1 WHERE id = ?2",
                    rusqlite::params![want, cid],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
}

fn reset_health_on_activation(existing: &Value, patch: &Value) -> Value {
    if patch.get("testStatus") != Some(&Value::String("active".into())) {
        return patch.clone();
    }
    let mut normalized = serde_json::Map::new();
    normalized.insert("testStatus".into(), Value::String("active".into()));
    normalized.insert(
        "lastError".into(),
        match patch.as_object().and_then(|o| o.get("lastError")) {
            Some(v) => v.clone(),
            None => Value::Null,
        },
    );
    normalized.insert(
        "lastErrorAt".into(),
        match patch.as_object().and_then(|o| o.get("lastErrorAt")) {
            Some(v) => v.clone(),
            None => Value::Null,
        },
    );
    normalized.insert("errorCode".into(), Value::Null);
    normalized.insert("rateLimitedUntil".into(), Value::Null);
    normalized.insert("backoffLevel".into(), Value::from(0));
    if let Value::Object(p) = patch {
        for (k, v) in p {
            normalized.insert(k.clone(), v.clone());
        }
    }
    normalized.insert("errorCode".into(), Value::Null);
    normalized.insert("rateLimitedUntil".into(), Value::Null);
    normalized.insert("backoffLevel".into(), Value::from(0));
    if let Value::Object(e) = existing {
        for k in e.keys() {
            if k.starts_with("modelLock_") {
                normalized.insert(k.clone(), Value::Null);
            }
        }
    }
    Value::Object(normalized)
}

fn derive_connection_name(data: &Value, fallback: Option<&str>) -> Option<String> {
    if data.get("provider").and_then(Value::as_str) == Some("github") {
        let psd = data.get("providerSpecificData");
        let pick = |k: &str| {
            psd.and_then(|p| p.get(k))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        pick("githubLogin")
            .or_else(|| pick("githubEmail"))
            .or_else(|| {
                data.get("email")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| pick("githubName"))
            .or_else(|| fallback.map(str::to_string))
    } else {
        fallback.map(str::to_string)
    }
}

// ---- providerNodes (nodesRepo) ----------------------------------------------

fn node_row_to_value(row: &rusqlite::Row<'_>) -> Result<Value, rusqlite::Error> {
    let data_text: String = row.get("data")?;
    let mut obj = match json_obj(&data_text) {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    obj.insert("id".into(), Value::String(row.get::<_, String>("id")?));
    obj.insert(
        "type".into(),
        row.get::<_, Option<String>>("type")?
            .map_or(Value::Null, Value::String),
    );
    obj.insert(
        "name".into(),
        row.get::<_, Option<String>>("name")?
            .map_or(Value::Null, Value::String),
    );
    obj.insert(
        "createdAt".into(),
        Value::String(row.get::<_, String>("createdAt")?),
    );
    obj.insert(
        "updatedAt".into(),
        Value::String(row.get::<_, String>("updatedAt")?),
    );
    Ok(Value::Object(obj))
}

impl SqliteStore {
    pub fn get_provider_nodes(&self, node_type: Option<&str>) -> Result<Vec<Value>, String> {
        let conn = self.lock()?;
        Self::provider_nodes_conn(&conn, node_type)
    }

    fn provider_nodes_conn(
        conn: &rusqlite::Connection,
        node_type: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        let (sql, params): (String, Vec<rusqlite::types::Value>) = match node_type {
            Some(t) => (
                "SELECT id, type, name, data, createdAt, updatedAt FROM providerNodes WHERE type = ?1".to_string(),
                vec![rusqlite::types::Value::Text(t.to_string())],
            ),
            None => (
                "SELECT id, type, name, data, createdAt, updatedAt FROM providerNodes".to_string(),
                Vec::new(),
            ),
        };
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params), node_row_to_value)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, rusqlite::Error>>()
            .map_err(|e| e.to_string())
    }

    pub fn get_provider_node_by_id(&self, id: &str) -> Result<Option<Value>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT id, type, name, data, createdAt, updatedAt FROM providerNodes WHERE id = ?1")
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([id], node_row_to_value)
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(r) => Ok(Some(r.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    pub fn create_provider_node(&self, data: &Value) -> Result<Value, String> {
        let now = now_iso_ms();
        let id = data
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(new_uuid_v4);
        let pick = |k: &str| data.get(k).cloned().unwrap_or(Value::Null);
        let mut node = serde_json::Map::new();
        node.insert("id".into(), Value::String(id.clone()));
        node.insert("type".into(), pick("type"));
        node.insert("name".into(), pick("name"));
        node.insert("prefix".into(), pick("prefix"));
        node.insert("apiType".into(), pick("apiType"));
        node.insert("baseUrl".into(), pick("baseUrl"));
        node.insert("createdAt".into(), Value::String(now.clone()));
        node.insert("updatedAt".into(), Value::String(now));
        let node_val = Value::Object(node);
        self.node_upsert(&node_val)?;
        Ok(node_val)
    }

    fn node_upsert(&self, n: &Value) -> Result<(), String> {
        let get = |k: &str| n.get(k).cloned().unwrap_or(Value::Null);
        let mut rest = serde_json::Map::new();
        if let Value::Object(o) = n {
            for (k, v) in o {
                match k.as_str() {
                    "id" | "type" | "name" | "createdAt" | "updatedAt" => {}
                    _ => {
                        rest.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO providerNodes(id, type, name, data, createdAt, updatedAt)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET type=excluded.type, name=excluded.name, data=excluded.data, updatedAt=excluded.updatedAt",
            rusqlite::params![
                get("id").as_str().unwrap_or_default(),
                get("type").as_str(),
                get("name").as_str(),
                json_text(&Value::Object(rest)),
                get("createdAt").as_str().unwrap_or_default(),
                get("updatedAt").as_str().unwrap_or_default()
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn update_provider_node(&self, id: &str, data: &Value) -> Result<Option<Value>, String> {
        let existing = match self.get_provider_node_by_id(id)? {
            Some(e) => e,
            None => return Ok(None),
        };
        let mut merged = existing.as_object().cloned().unwrap_or_default();
        if let Value::Object(d) = data {
            for (k, v) in d {
                merged.insert(k.clone(), v.clone());
            }
        }
        merged.insert("updatedAt".into(), Value::String(now_iso_ms()));
        let val = Value::Object(merged);
        self.node_upsert(&val)?;
        self.get_provider_node_by_id(id)
    }

    pub fn delete_provider_node(&self, id: &str) -> Result<Option<Value>, String> {
        let existing = self.get_provider_node_by_id(id)?;
        if existing.is_none() {
            return Ok(None);
        }
        {
            let conn = self.lock()?;
            self.bump_write_gen();
            conn.execute("DELETE FROM providerNodes WHERE id = ?1", [id])
                .map_err(|e| e.to_string())?;
            conn.execute(
                "DELETE FROM kv WHERE scope = 'customModels' AND key LIKE ?1",
                [format!("{id}|%")],
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(existing)
    }
}

// ---- proxyPools (proxyPoolsRepo) --------------------------------------------

fn pool_row_to_value(row: &rusqlite::Row<'_>) -> Result<Value, rusqlite::Error> {
    let data_text: String = row.get("data")?;
    let mut obj = match json_obj(&data_text) {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    obj.insert("id".into(), Value::String(row.get::<_, String>("id")?));
    let active: i64 = row.get("isActive").unwrap_or(1);
    obj.insert("isActive".into(), Value::Bool(active == 1));
    obj.insert(
        "testStatus".into(),
        row.get::<_, Option<String>>("testStatus")?
            .map_or(Value::Null, Value::String),
    );
    obj.insert(
        "createdAt".into(),
        Value::String(row.get::<_, String>("createdAt")?),
    );
    obj.insert(
        "updatedAt".into(),
        Value::String(row.get::<_, String>("updatedAt")?),
    );
    Ok(Value::Object(obj))
}

impl SqliteStore {
    pub fn get_proxy_pools(
        &self,
        is_active: Option<bool>,
        test_status: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        let conn = self.lock()?;
        Self::proxy_pools_conn(&conn, is_active, test_status)
    }

    fn proxy_pools_conn(
        conn: &rusqlite::Connection,
        is_active: Option<bool>,
        test_status: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        let (mut sql, mut params): (String, Vec<rusqlite::types::Value>) = (
            "SELECT id, isActive, testStatus, data, createdAt, updatedAt FROM proxyPools"
                .to_string(),
            Vec::new(),
        );
        let mut clauses: Vec<String> = Vec::new();
        if let Some(a) = is_active {
            clauses.push(format!("isActive = ?{}", params.len() + 1));
            params.push(rusqlite::types::Value::Integer(if a { 1 } else { 0 }));
        }
        if let Some(t) = test_status {
            clauses.push(format!("testStatus = ?{}", params.len() + 1));
            params.push(rusqlite::types::Value::Text(t.to_string()));
        }
        if !clauses.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&clauses.join(" AND "));
        }
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(params), pool_row_to_value)
            .map_err(|e| e.to_string())?;
        let mut list: Vec<Value> = rows
            .collect::<Result<Vec<_>, rusqlite::Error>>()
            .map_err(|e| e.to_string())?;
        list.sort_by(|a, b| {
            let ua = a
                .get("updatedAt")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let ub = b
                .get("updatedAt")
                .and_then(Value::as_str)
                .unwrap_or_default();
            ub.cmp(ua)
        });
        Ok(list)
    }

    pub fn get_proxy_pool_by_id(&self, id: &str) -> Result<Option<Value>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT id, isActive, testStatus, data, createdAt, updatedAt FROM proxyPools WHERE id = ?1")
            .map_err(|e| e.to_string())?;
        let mut rows = stmt
            .query_map([id], pool_row_to_value)
            .map_err(|e| e.to_string())?;
        match rows.next() {
            Some(r) => Ok(Some(r.map_err(|e| e.to_string())?)),
            None => Ok(None),
        }
    }

    fn pool_upsert(&self, p: &Value) -> Result<(), String> {
        let get = |k: &str| p.get(k).cloned().unwrap_or(Value::Null);
        let mut rest = serde_json::Map::new();
        if let Value::Object(o) = p {
            for (k, v) in o {
                match k.as_str() {
                    "id" | "isActive" | "testStatus" | "createdAt" | "updatedAt" => {}
                    _ => {
                        rest.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO proxyPools(id, isActive, testStatus, data, createdAt, updatedAt)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET isActive=excluded.isActive, testStatus=excluded.testStatus, data=excluded.data, updatedAt=excluded.updatedAt",
            rusqlite::params![
                get("id").as_str().unwrap_or_default(),
                if get("isActive") == Value::Bool(false) { 0 } else { 1 },
                get("testStatus").as_str(),
                json_text(&Value::Object(rest)),
                get("createdAt").as_str().unwrap_or_default(),
                get("updatedAt").as_str().unwrap_or_default()
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn create_proxy_pool(&self, data: &Value) -> Result<Value, String> {
        let now = now_iso_ms();
        let truthy = |v: Option<&Value>| match v {
            None | Some(Value::Null) | Some(Value::Bool(false)) => false,
            Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
            Some(Value::String(s)) => !s.is_empty(),
            Some(_) => true,
        };
        let str_or = |k: &str, dflt: &str| {
            data.get(k)
                .and_then(Value::as_str)
                .filter(|s| truthy(Some(&Value::String(s.to_string()))))
                .unwrap_or(dflt)
                .to_string()
        };
        let mut pool = serde_json::Map::new();
        pool.insert(
            "id".into(),
            Value::String(
                data.get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(new_uuid_v4),
            ),
        );
        pool.insert(
            "name".into(),
            data.get("name").cloned().unwrap_or(Value::Null),
        );
        pool.insert(
            "proxyUrl".into(),
            data.get("proxyUrl").cloned().unwrap_or(Value::Null),
        );
        pool.insert("noProxy".into(), Value::String(str_or("noProxy", "")));
        pool.insert("type".into(), Value::String(str_or("type", "http")));
        pool.insert(
            "isActive".into(),
            Value::Bool(match data.get("isActive") {
                None => true,
                Some(v) => truthy(Some(v)),
            }),
        );
        pool.insert(
            "strictProxy".into(),
            Value::Bool(data.get("strictProxy") == Some(&Value::Bool(true))),
        );
        pool.insert(
            "testStatus".into(),
            Value::String(str_or("testStatus", "unknown")),
        );
        pool.insert(
            "lastTestedAt".into(),
            data.get("lastTestedAt")
                .cloned()
                .filter(|v| !v.is_null())
                .unwrap_or(Value::Null),
        );
        pool.insert(
            "lastError".into(),
            data.get("lastError")
                .cloned()
                .filter(|v| !v.is_null())
                .unwrap_or(Value::Null),
        );
        pool.insert("createdAt".into(), Value::String(now.clone()));
        pool.insert("updatedAt".into(), Value::String(now));
        let val = Value::Object(pool);
        self.pool_upsert(&val)?;
        Ok(val)
    }

    pub fn update_proxy_pool(&self, id: &str, data: &Value) -> Result<Option<Value>, String> {
        let existing = match self.get_proxy_pool_by_id(id)? {
            Some(e) => e,
            None => return Ok(None),
        };
        let mut merged = existing.as_object().cloned().unwrap_or_default();
        if let Value::Object(d) = data {
            for (k, v) in d {
                merged.insert(k.clone(), v.clone());
            }
        }
        merged.insert("updatedAt".into(), Value::String(now_iso_ms()));
        let val = Value::Object(merged);
        self.pool_upsert(&val)?;
        self.get_proxy_pool_by_id(id)
    }

    pub fn delete_proxy_pool(&self, id: &str) -> Result<Option<Value>, String> {
        let existing = self.get_proxy_pool_by_id(id)?;
        if existing.is_none() {
            return Ok(None);
        }
        let conn = self.lock()?;
        conn.execute("DELETE FROM proxyPools WHERE id = ?1", [id])
            .map_err(|e| e.to_string())?;
        Ok(existing)
    }
}

// ---- kv store (disabledModels / modelAliases / customModels) ----------------

impl SqliteStore {
    pub fn kv_get(&self, scope: &str, key: &str) -> Result<Option<Value>, String> {
        let conn = self.lock()?;
        let row: Option<String> = conn
            .query_row(
                "SELECT value FROM kv WHERE scope = ?1 AND key = ?2",
                [scope, key],
                |r| r.get(0),
            )
            .ok();
        Ok(row.and_then(|t| serde_json::from_str(&t).ok()))
    }

    pub fn kv_get_all(&self, scope: &str) -> Result<Vec<(String, Value)>, String> {
        // Compat: 9router/OpenProxy JS stores usage history in SQL table
        // `usageHistory` (not kv). Expose those rows as synthetic kv rows so the
        // Rust usage endpoints can aggregate legacy/imported DBs.
        // These two scopes are the large ones the usage dashboard
        // re-reads (and re-parses) on every stats/chart/logs call,
        // so they go through the exact-fingerprint cache (see
        // `CachedUsageRows`); the returned clone is byte-identical
        // to a fresh read.
        if scope == "usageDetails" {
            return self.cached_usage_rows("usageDetails", Self::compat_usage_details);
        }
        // Compat: JS stores per-request details in SQL table `requestDetails`.
        if scope == "requestDetails" {
            return self.cached_usage_rows("requestDetails", Self::compat_request_details);
        }
        let conn = self.lock()?;
        Self::kv_scope_conn(&conn, scope)
    }

    /// Raw `kv` rows for one scope — no compat-table merging.
    /// This is the persisted state a backup snapshot must capture:
    /// the synthetic rows `kv_get_all` derives from the
    /// `usageHistory` / `requestDetails` tables are not in `kv`,
    /// those tables are not wiped by `replace_snapshot`, and
    /// materializing the synthetic rows into a backup would
    /// duplicate them on every restore cycle.
    fn kv_scope_conn(
        conn: &rusqlite::Connection,
        scope: &str,
    ) -> Result<Vec<(String, Value)>, String> {
        let mut stmt = conn
            .prepare("SELECT key, value FROM kv WHERE scope = ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([scope], |r| {
                let k: String = r.get(0)?;
                let t: String = r.get(1)?;
                Ok((k, serde_json::from_str::<Value>(&t).unwrap_or(Value::Null)))
            })
            .map_err(|e| e.to_string())?;
        // Collect while `stmt` lives: the iterator borrows it, and the
        // closure above must materialize rows before prepare is dropped.
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// `kv_get_all` for a usage scope, served from
    /// `usage_cache` when the exact fingerprint (see
    /// `CachedUsageRows`) is unchanged. The fingerprint and the
    /// rows are read under the same connection-lock hold, so a
    /// racing write through this store cannot be cached under a
    /// pre-write fingerprint; a write through another connection
    /// moves `data_version` before its commit is visible here.
    fn cached_usage_rows(
        &self,
        scope: &'static str,
        read: fn(&rusqlite::Connection) -> Result<UsageRows, String>,
    ) -> Result<UsageRows, String> {
        let conn = self.lock()?;
        let write_gen = self.write_gen.load(Ordering::SeqCst);
        let pragma_i64 = |name: &str| -> Option<i64> {
            conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
                .ok()
        };
        // A fingerprint that cannot be read exactly must never
        // match: bypass the cache rather than guess.
        let (Some(data_version), Some(schema_version)) =
            (pragma_i64("data_version"), pragma_i64("schema_version"))
        else {
            return read(&conn);
        };
        if let Ok(cache) = self.usage_cache.lock()
            && let Some(hit) = cache.get(scope)
            && hit.write_gen == write_gen
            && hit.data_version == data_version
            && hit.schema_version == schema_version
        {
            let rows = Arc::clone(&hit.rows);
            drop(cache);
            drop(conn);
            return Ok((*rows).clone());
        }
        let rows = Arc::new(read(&conn)?);
        if let Ok(mut cache) = self.usage_cache.lock() {
            cache.insert(
                scope,
                CachedUsageRows {
                    write_gen,
                    data_version,
                    schema_version,
                    rows: Arc::clone(&rows),
                },
            );
        }
        drop(conn);
        Ok((*rows).clone())
    }

    fn compat_usage_details(conn: &rusqlite::Connection) -> Result<Vec<(String, Value)>, String> {
        // First: rows persisted by Rust server in kv scope usageDetails.
        let mut out = Self::kv_scope_conn(conn, "usageDetails")?;
        // Rust-recorded rows are mirrored into usageHistory (see
        // record_usage_detail_conn), so merging both sources verbatim
        // double-counts every request in stats/details. A history row
        // is a mirror when its meta carries a kv row's id (new writes)
        // or, for rows mirrored before meta carried the id, when its
        // full fingerprint (millisecond timestamp + provider/model/
        // connection/endpoint/tokens/cost/status) matches a kv row.
        // Fingerprints are consumed as a multiset so N identical kv
        // rows suppress exactly N mirrors, never a genuine extra row.
        #[allow(clippy::too_many_arguments)]
        fn fingerprint(
            timestamp: &str,
            provider: &str,
            model: &str,
            connection_id: &str,
            endpoint: &str,
            prompt_tokens: f64,
            completion_tokens: f64,
            cost: f64,
            status: &str,
        ) -> String {
            format!(
                "{timestamp}\u{1f}{provider}\u{1f}{model}\u{1f}{connection_id}\u{1f}{endpoint}\u{1f}{prompt_tokens}\u{1f}{completion_tokens}\u{1f}{cost}\u{1f}{status}"
            )
        }
        let mut kv_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut kv_fingerprints: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for (key, v) in &out {
            kv_ids.insert(key.clone());
            if let Some(id) = v.get("id").and_then(Value::as_str) {
                kv_ids.insert(id.to_string());
            }
            let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("");
            let n = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
            let status = {
                let st = s("status");
                if st.is_empty() { "ok" } else { st }
            };
            *kv_fingerprints
                .entry(fingerprint(
                    s("timestamp"),
                    s("provider"),
                    s("model"),
                    s("connectionId"),
                    s("endpoint"),
                    n("promptTokens"),
                    n("completionTokens"),
                    n("cost"),
                    status,
                ))
                .or_default() += 1;
        }
        // Then: legacy JS usageHistory table rows (best-effort).
        let has_table: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='usageHistory'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if !has_table {
            return Ok(out);
        }
        let mut stmt = conn
            .prepare("SELECT id, timestamp, provider, model, connectionId, endpoint, promptTokens, completionTokens, cost, status, tokens, meta FROM usageHistory ORDER BY id DESC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                let id: i64 = r.get(0)?;
                let timestamp: String = r.get::<_, Option<String>>(1)?.unwrap_or_default();
                let provider: String = r.get::<_, Option<String>>(2)?.unwrap_or_default();
                let model: String = r.get::<_, Option<String>>(3)?.unwrap_or_default();
                let connection_id: String = r.get::<_, Option<String>>(4)?.unwrap_or_default();
                let endpoint: String = r.get::<_, Option<String>>(5)?.unwrap_or_default();
                let prompt_tokens: f64 = r.get::<_, Option<f64>>(6)?.unwrap_or(0.0);
                let completion_tokens: f64 = r.get::<_, Option<f64>>(7)?.unwrap_or(0.0);
                let cost: f64 = r.get::<_, Option<f64>>(8)?.unwrap_or(0.0);
                let status: String = r
                    .get::<_, Option<String>>(9)?
                    .unwrap_or_else(|| "ok".to_string());
                let tokens_text: String = r.get::<_, Option<String>>(10)?.unwrap_or_default();
                let meta_text: String = r.get::<_, Option<String>>(11)?.unwrap_or_default();
                Ok((
                    id,
                    timestamp,
                    provider,
                    model,
                    connection_id,
                    endpoint,
                    prompt_tokens,
                    completion_tokens,
                    cost,
                    status,
                    tokens_text,
                    meta_text,
                ))
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (
                id,
                timestamp,
                provider,
                model,
                connection_id,
                endpoint,
                prompt_tokens,
                completion_tokens,
                cost,
                status,
                tokens_text,
                meta_text,
            ) = row.map_err(|e| e.to_string())?;
            // Skip Rust mirrors of kv rows (see above); legacy rows
            // with no kv counterpart are kept.
            let meta_id = serde_json::from_str::<Value>(&meta_text)
                .ok()
                .and_then(|m| m.get("id").and_then(Value::as_str).map(str::to_string));
            if let Some(meta_id) = &meta_id
                && kv_ids.contains(meta_id)
            {
                continue;
            }
            let fp = fingerprint(
                &timestamp,
                &provider,
                &model,
                &connection_id,
                &endpoint,
                prompt_tokens,
                completion_tokens,
                cost,
                &status,
            );
            if let Some(count) = kv_fingerprints.get_mut(&fp)
                && *count > 0
            {
                *count -= 1;
                continue;
            }
            let mut detail = serde_json::Map::new();
            if !timestamp.is_empty() {
                detail.insert("timestamp".into(), Value::String(timestamp));
            }
            if !provider.is_empty() {
                detail.insert("provider".into(), Value::String(provider));
            }
            if !model.is_empty() {
                detail.insert("model".into(), Value::String(model));
            }
            if !connection_id.is_empty() {
                detail.insert("connectionId".into(), Value::String(connection_id));
            }
            if !endpoint.is_empty() {
                detail.insert("endpoint".into(), Value::String(endpoint));
            }
            detail.insert("promptTokens".into(), json!(prompt_tokens));
            detail.insert("completionTokens".into(), json!(completion_tokens));
            detail.insert("cost".into(), json!(cost));
            detail.insert("status".into(), Value::String(status));
            if let Ok(tv) = serde_json::from_str::<Value>(&tokens_text)
                && let Some(cached) = tv
                    .get("cached_tokens")
                    .or_else(|| tv.get("cache_read_input_tokens"))
                    .and_then(Value::as_f64)
            {
                detail.insert("cachedTokens".into(), json!(cached));
            }
            out.push((format!("usageHistory:{id}"), Value::Object(detail)));
        }
        Ok(out)
    }

    fn compat_request_details(conn: &rusqlite::Connection) -> Result<Vec<(String, Value)>, String> {
        let has_table: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='requestDetails'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if !has_table {
            return Ok(Vec::new());
        }
        let mut stmt = conn
            .prepare("SELECT id, timestamp, provider, model, connectionId, status, data FROM requestDetails ORDER BY timestamp DESC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                let id: String = r.get::<_, Option<String>>(0)?.unwrap_or_default();
                let timestamp: String = r.get::<_, Option<String>>(1)?.unwrap_or_default();
                let provider: String = r.get::<_, Option<String>>(2)?.unwrap_or_default();
                let model: String = r.get::<_, Option<String>>(3)?.unwrap_or_default();
                let connection_id: String = r.get::<_, Option<String>>(4)?.unwrap_or_default();
                let status: String = r.get::<_, Option<String>>(5)?.unwrap_or_default();
                let data_text: String = r.get::<_, Option<String>>(6)?.unwrap_or_default();
                Ok((
                    id,
                    timestamp,
                    provider,
                    model,
                    connection_id,
                    status,
                    data_text,
                ))
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let (id, timestamp, provider, model, connection_id, status, data_text) =
                row.map_err(|e| e.to_string())?;
            let mut v = serde_json::from_str::<Value>(&data_text).unwrap_or_else(|_| json!({}));
            if let Some(obj) = v.as_object_mut() {
                if !id.is_empty() {
                    obj.entry("id".to_string())
                        .or_insert(Value::String(id.clone()));
                }
                if !timestamp.is_empty() {
                    obj.entry("timestamp".to_string())
                        .or_insert(Value::String(timestamp.clone()));
                }
                if !provider.is_empty() {
                    obj.entry("provider".to_string())
                        .or_insert(Value::String(provider.clone()));
                }
                if !model.is_empty() {
                    obj.entry("model".to_string())
                        .or_insert(Value::String(model.clone()));
                }
                if !connection_id.is_empty() {
                    obj.entry("connectionId".to_string())
                        .or_insert(Value::String(connection_id.clone()));
                }
                if !status.is_empty() {
                    obj.entry("status".to_string())
                        .or_insert(Value::String(status.clone()));
                }
            }
            let key = if id.is_empty() {
                format!("requestDetails:{}", out.len())
            } else {
                id
            };
            out.push((key, v));
        }
        Ok(out)
    }

    pub fn kv_set(&self, scope: &str, key: &str, value: &Value) -> Result<(), String> {
        let conn = self.lock()?;
        self.bump_write_gen();
        Self::kv_set_conn(&conn, scope, key, &json_text(value))
    }

    fn kv_set_conn(
        conn: &rusqlite::Connection,
        scope: &str,
        key: &str,
        value_text: &str,
    ) -> Result<(), String> {
        conn.execute(
            "INSERT INTO kv(scope, key, value) VALUES(?1, ?2, ?3) ON CONFLICT(scope, key) DO UPDATE SET value = excluded.value",
            rusqlite::params![scope, key, value_text],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn table_exists(conn: &rusqlite::Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name=?1",
            [name],
            |r| r.get(0),
        )
        .unwrap_or(false)
    }

    /// Best-effort compat write for JS/oracle usageHistory table. No-op when
    /// table is missing; errors are returned to caller (caller may ignore).
    pub fn insert_usage_history_compat(&self, detail: &Value) -> Result<(), String> {
        let conn = self.lock()?;
        self.bump_write_gen();
        if !Self::table_exists(&conn, "usageHistory") {
            return Ok(());
        }
        Self::insert_usage_history_conn(&conn, detail)
    }

    /// `usageHistory` insert; caller has checked the table exists
    /// and provides the transaction (or autocommit) context.
    fn insert_usage_history_conn(
        conn: &rusqlite::Connection,
        detail: &Value,
    ) -> Result<(), String> {
        let s = |k: &str| {
            detail
                .get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let n = |k: &str| detail.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        let tokens = detail.get("tokens").cloned().unwrap_or_else(|| {
            let mut m = serde_json::Map::new();
            if let Some(v) = detail.get("cachedTokens").and_then(Value::as_f64) {
                m.insert("cached_tokens".into(), json!(v));
            }
            Value::Object(m)
        });
        conn.execute(
            "INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            rusqlite::params![
                s("timestamp"),
                s("provider"),
                s("model"),
                s("connectionId"),
                s("apiKey"),
                s("endpoint"),
                n("promptTokens") as i64,
                n("completionTokens") as i64,
                n("cost"),
                { let st=s("status"); if st.is_empty() {"ok".to_string()} else {st} },
                serde_json::to_string(&tokens).unwrap_or_else(|_| "{}".to_string()),
                // Carry the detail id so compat reads can tell this
                // mirror apart from a legacy row (see
                // compat_usage_details); "{}" when the detail has none.
                match detail.get("id").and_then(Value::as_str) {
                    Some(id) if !id.is_empty() => json!({ "id": id }).to_string(),
                    _ => "{}".to_string(),
                }
            ],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Best-effort compat write for JS/oracle requestDetails table. No-op when
    /// table is missing; errors are returned to caller (caller may ignore).
    pub fn insert_request_detail_compat(&self, key: &str, detail: &Value) -> Result<(), String> {
        let conn = self.lock()?;
        self.bump_write_gen();
        if !Self::table_exists(&conn, "requestDetails") {
            return Ok(());
        }
        Self::insert_request_detail_conn(&conn, key, detail, &json_text(detail))
    }

    /// `requestDetails` upsert; caller has checked the table
    /// exists. `detail_text` is `detail` serialized once by the
    /// caller (the batch path reuses the kv row's serialization;
    /// `json_text` and `serde_json::to_string` produce identical
    /// bytes for a `Value`).
    fn insert_request_detail_conn(
        conn: &rusqlite::Connection,
        key: &str,
        detail: &Value,
        detail_text: &str,
    ) -> Result<(), String> {
        let s = |k: &str| {
            detail
                .get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let id = if key.is_empty() {
            s("id")
        } else {
            key.to_string()
        };
        conn.execute(
            "INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) VALUES(?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(id) DO UPDATE SET timestamp=excluded.timestamp, provider=excluded.provider, model=excluded.model, connectionId=excluded.connectionId, status=excluded.status, data=excluded.data",
            rusqlite::params![
                id,
                s("timestamp"),
                s("provider"),
                s("model"),
                s("connectionId"),
                { let st=s("status"); if st.is_empty() {"ok".to_string()} else {st} },
                detail_text,
            ],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn insert_usage_daily_compat(&self, detail: &Value) -> Result<(), String> {
        let conn = self.lock()?;
        self.bump_write_gen();
        if !Self::table_exists(&conn, "usageDaily") {
            return Ok(());
        }
        // One transaction for the whole read-modify-write: the
        // daily upsert, the `_meta` ensure, and the lifetime
        // counter used to be three autocommit writes (three
        // journal syncs) per request; now they commit — and sync
        // — once, atomically. Statement order and the ignored
        // `_meta` errors are unchanged.
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        Self::insert_usage_daily_conn(&tx, detail)?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Daily aggregate + lifetime counter; caller has checked
    /// `usageDaily` exists and provides the transaction context
    /// (the read-modify-write must not interleave with another
    /// daily update, and a failure must roll the counter back
    /// with the aggregate). `_meta` errors stay ignored, as
    /// before.
    fn insert_usage_daily_conn(conn: &rusqlite::Connection, detail: &Value) -> Result<(), String> {
        let ts = detail
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let date_key = parse_local_date_key_from_ts(&ts);
        let existing: Option<String> = conn
            .query_row(
                "SELECT data FROM usageDaily WHERE dateKey = ?1",
                [&date_key],
                |r| r.get(0),
            )
            .ok();
        let mut day: Value = match existing.as_deref() {
            Some(txt) => serde_json::from_str(txt).unwrap_or_else(|_| json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0,"byProvider":{},"byModel":{},"byAccount":{},"byApiKey":{},"byEndpoint":{}})),
            None => json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0,"byProvider":{},"byModel":{},"byAccount":{},"byApiKey":{},"byEndpoint":{}}),
        };
        aggregate_detail_into_day(&mut day, detail);
        conn.execute("INSERT INTO usageDaily(dateKey, data) VALUES(?1, ?2) ON CONFLICT(dateKey) DO UPDATE SET data = excluded.data", rusqlite::params![date_key, serde_json::to_string(&day).unwrap_or_else(|_| "{}".to_string())]).map_err(|e| e.to_string())?;
        let _ = conn
            .execute_batch("CREATE TABLE IF NOT EXISTS _meta (key TEXT PRIMARY KEY, value TEXT)");
        let cur: i64 = conn
            .query_row(
                "SELECT value FROM _meta WHERE key = 'totalRequestsLifetime'",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let next = cur + 1;
        let _ = conn.execute("INSERT INTO _meta(key, value) VALUES('totalRequestsLifetime', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value", rusqlite::params![next.to_string()]);
        Ok(())
    }

    /// Record one proxied request's usage detail — the kv row in
    /// scope `usageDetails` plus the `usageHistory` /
    /// `usageDaily` (+ lifetime counter) / `requestDetails`
    /// compat mirrors — in a single transaction, group-committed
    /// with concurrent callers.
    ///
    /// This replaces the old per-chat sequence of four separate
    /// writes (four connection-lock acquisitions, four commits,
    /// readers able to observe a half-recorded request, a crash
    /// mid-sequence leaving mirrors missing). Semantics preserved
    /// exactly:
    ///
    /// - Statement order per row is kv, history, daily, request
    ///   details; rows apply in enqueue order, so daily
    ///   aggregates, the lifetime counter, and `usageHistory`
    ///   autoincrement ids match the old sequence.
    /// - The kv row is primary: it is written first as a single
    ///   statement, so if it fails that row records nothing and
    ///   the error is returned. A failing row never rolls back
    ///   other rows in its batch.
    /// - Mirrors stay best-effort as before: a missing compat
    ///   table is a no-op, and a failing mirror does not lose
    ///   the kv row or the other mirrors. Each mirror's
    ///   propagating write is a single statement, so SQLite
    ///   statement atomicity isolates its failure (the daily
    ///   mirror's lifetime-counter writes are best-effort, as
    ///   they were in its old dedicated transaction).
    /// - Duplicate keys upsert kv/requestDetails and append
    ///   history/daily, as the old sequence did.
    ///
    /// Flush guarantee: there is no deferred queue or timer.
    /// The call blocks until the batch transaction containing
    /// this row commits (or fails), so `Ok` means the row is
    /// durable to the same extent as any committed transaction
    /// (see `configure` for WAL/`synchronous=NORMAL`), a reader
    /// after the call sees the row, and shutdown has nothing
    /// left to flush. Concurrent callers coalesce: the first
    /// becomes leader and commits up to `USAGE_BATCH_MAX` queued
    /// rows per transaction, handing leadership to a waiter
    /// after `USAGE_LEADER_TENURE_BATCHES` batches. If a batch
    /// fails busy/locked (definitely not committed), rows are
    /// retried one transaction each so contention cannot lose
    /// them; other commit failures are reported per row rather
    /// than retried into possible duplicates.
    pub fn record_usage_detail(&self, key: &str, detail: &Value) -> Result<(), String> {
        // Fast path: no leader and nobody queued (the common
        // single-chat case) — claim leadership and write this
        // row directly, without cloning it into the queue, then
        // drain any callers that queued during the write.
        {
            let mut state = self.lock_usage_batch();
            if !state.leader_active && state.queue.is_empty() {
                state.leader_active = true;
                drop(state);
                let mut guard = UsageLeaderGuard {
                    store: self,
                    current: Vec::new(),
                    armed: true,
                };
                let result = match self.execute_usage_batch(&[(key, detail)]) {
                    Ok(mut results) => results
                        .pop()
                        .unwrap_or_else(|| Err("usage batch returned no result".to_string())),
                    Err(failure) => Err(failure.message()),
                };
                self.run_usage_batch_leader();
                guard.armed = false;
                return result;
            }
        }
        let pending = Arc::new(PendingUsage {
            key: key.to_string(),
            detail: detail.clone(),
            result: Mutex::new(None),
        });
        let mut leader = {
            let mut state = self.lock_usage_batch();
            state.queue.push_back(Arc::clone(&pending));
            if state.leader_active {
                false
            } else {
                state.leader_active = true;
                true
            }
        };
        'outer: loop {
            if leader {
                self.run_usage_batch_leader();
            }
            let mut state = self.lock_usage_batch();
            loop {
                if let Some(result) = pending.result() {
                    return result;
                }
                // Leadership handoff: no leader but rows queued
                // (this caller's among them, since its result is
                // unset) — claim it instead of waiting forever.
                if !state.leader_active && !state.queue.is_empty() {
                    state.leader_active = true;
                    leader = true;
                    continue 'outer;
                }
                state = self.wait_usage_batch(state);
            }
        }
    }

    fn lock_usage_batch(&self) -> MutexGuard<'_, UsageBatchState> {
        match self.usage_batch.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn wait_usage_batch<'a>(
        &self,
        state: MutexGuard<'a, UsageBatchState>,
    ) -> MutexGuard<'a, UsageBatchState> {
        match self.usage_batch_cv.wait(state) {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Wake batch waiters. Taking the state lock first closes
    /// the missed-wakeup race: results/leadership are recorded
    /// before this lock is acquired, so a waiter either observes
    /// them under the lock or is already parked in `wait`.
    fn notify_usage_batch(&self) {
        let _state = self.lock_usage_batch();
        self.usage_batch_cv.notify_all();
    }

    /// Leader loop: drain and commit batches until the queue is
    /// empty or the tenure cap is hit, then release leadership
    /// and wake waiters (one claims leadership if rows remain).
    fn run_usage_batch_leader(&self) {
        let mut guard = UsageLeaderGuard {
            store: self,
            current: Vec::new(),
            armed: true,
        };
        for _ in 0..USAGE_LEADER_TENURE_BATCHES {
            let batch: Vec<Arc<PendingUsage>> = {
                let mut state = self.lock_usage_batch();
                let n = state.queue.len().min(USAGE_BATCH_MAX);
                state.queue.drain(..n).collect()
            };
            if batch.is_empty() {
                break;
            }
            guard.current.clone_from(&batch);
            let items: Vec<(&str, &Value)> = batch
                .iter()
                .map(|pending| (pending.key.as_str(), &pending.detail))
                .collect();
            let results = match self.execute_usage_batch(&items) {
                Ok(results) => results,
                Err(failure) if batch.len() == 1 => vec![Err(failure.message())],
                // Busy/locked: the batch transaction definitely
                // did not commit (rolled back on drop), so retry
                // rows individually — one row's contention cannot
                // lose the rest, and retries cannot double-count.
                Err(BatchFailure::Retryable(_)) => batch
                    .iter()
                    .map(|pending| {
                        match self.execute_usage_batch(&[(pending.key.as_str(), &pending.detail)]) {
                            Ok(mut results) => results.pop().unwrap_or_else(|| {
                                Err("usage batch returned no result".to_string())
                            }),
                            Err(failure) => Err(failure.message()),
                        }
                    })
                    .collect(),
                // Ambiguous failure: report it for every row
                // rather than retrying into possible duplicates.
                Err(BatchFailure::Fatal(msg)) => batch.iter().map(|_| Err(msg.clone())).collect(),
            };
            for (pending, result) in batch.iter().zip(results) {
                pending.complete(result);
            }
            guard.current.clear();
            self.notify_usage_batch();
        }
        {
            let mut state = self.lock_usage_batch();
            state.leader_active = false;
        }
        guard.armed = false;
        self.notify_usage_batch();
    }

    /// Commit one batch in a single transaction. Outer `Err` is
    /// a whole-batch failure (nothing committed); inner results
    /// are per-row (kv failure isolated per row).
    fn execute_usage_batch(
        &self,
        batch: &[(&str, &Value)],
    ) -> Result<Vec<Result<(), String>>, BatchFailure> {
        let conn = self.lock().map_err(BatchFailure::Fatal)?;
        // Bump while holding the connection lock, once per batch:
        // cached usage rows invalidate exactly as for the old
        // four writes (see `CachedUsageRows`).
        self.bump_write_gen();
        let tx = conn
            .unchecked_transaction()
            .map_err(BatchFailure::from_sqlite)?;
        // Compat-table presence probed once per batch (one
        // query), not once per row per mirror as the old
        // sequence did.
        let tables = UsageTables::probe(&tx);
        let mut results = Vec::with_capacity(batch.len());
        for (key, detail) in batch {
            results.push(Self::record_usage_detail_conn(&tx, &tables, key, detail));
        }
        tx.commit().map_err(BatchFailure::from_sqlite)?;
        Ok(results)
    }

    /// One row inside the batch transaction. `Err` is this
    /// row's kv failure (nothing recorded for the row, batch
    /// continues).
    fn record_usage_detail_conn(
        conn: &rusqlite::Connection,
        tables: &UsageTables,
        key: &str,
        detail: &Value,
    ) -> Result<(), String> {
        let detail_text = json_text(detail);
        // Kv first, single statement: on failure the statement
        // (including any trigger writes) is rolled back by
        // SQLite and no mirror is attempted — the old sequence's
        // server-side semantics, without a savepoint.
        Self::kv_set_conn(conn, "usageDetails", key, &detail_text)?;
        // Single-statement mirrors: statement atomicity already
        // isolates a failure; best-effort as before.
        if tables.history {
            let _ = Self::insert_usage_history_conn(conn, detail);
        }
        if tables.daily {
            // The daily mirror's only propagating write is the
            // aggregate upsert (single statement, atomic); the
            // `_meta` lifetime-counter writes after it are
            // best-effort/ignored exactly as in the old dedicated
            // transaction, so no savepoint is needed. If the
            // helper gains another propagating statement, it
            // must regain one.
            let _ = Self::insert_usage_daily_conn(conn, detail);
        }
        if tables.request {
            let _ = Self::insert_request_detail_conn(conn, key, detail, &detail_text);
        }
        Ok(())
    }

    pub fn get_usage_daily(&self, date_key: &str) -> Result<Option<Value>, String> {
        let conn = self.lock()?;
        let has_table: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='usageDaily'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if !has_table {
            return Ok(None);
        }
        let txt: Option<String> = conn
            .query_row(
                "SELECT data FROM usageDaily WHERE dateKey = ?1",
                [date_key],
                |r| r.get(0),
            )
            .ok();
        Ok(txt.and_then(|t| serde_json::from_str(&t).ok()))
    }

    pub fn list_usage_daily(&self) -> Result<Vec<(String, Value)>, String> {
        let conn = self.lock()?;
        let has_table: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='usageDaily'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if !has_table {
            return Ok(Vec::new());
        }
        let mut stmt = conn
            .prepare("SELECT dateKey, data FROM usageDaily ORDER BY dateKey ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                let k: String = r.get(0)?;
                let t: String = r.get(1)?;
                Ok((k, serde_json::from_str::<Value>(&t).unwrap_or(Value::Null)))
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn get_total_requests_lifetime(&self) -> Result<i64, String> {
        let conn = self.lock()?;
        let has_table: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='_meta'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if !has_table {
            return Ok(0);
        }
        Ok(conn
            .query_row(
                "SELECT value FROM _meta WHERE key = 'totalRequestsLifetime'",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0))
    }
    pub fn kv_delete(&self, scope: &str, key: &str) -> Result<(), String> {
        let conn = self.lock()?;
        self.bump_write_gen();
        conn.execute("DELETE FROM kv WHERE scope = ?1 AND key = ?2", [scope, key])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_disabled_models(&self) -> Result<Value, String> {
        let mut out = serde_json::Map::new();
        for (k, v) in self.kv_get_all("disabledModels")? {
            out.insert(k, if v.is_null() { json!([]) } else { v });
        }
        Ok(Value::Object(out))
    }

    pub fn disable_models(&self, provider_alias: &str, ids: &[Value]) -> Result<(), String> {
        if provider_alias.is_empty() {
            return Ok(());
        }
        let current = self
            .kv_get("disabledModels", provider_alias)?
            .filter(|v| v.is_array())
            .unwrap_or_else(|| json!([]));
        let mut merged: Vec<Value> = match &current {
            Value::Array(a) => a.clone(),
            _ => Vec::new(),
        };
        for id in ids {
            if !merged.contains(id) {
                merged.push(id.clone());
            }
        }
        self.kv_set("disabledModels", provider_alias, &Value::Array(merged))
    }

    pub fn enable_models(&self, provider_alias: &str, id: Option<&Value>) -> Result<(), String> {
        if provider_alias.is_empty() {
            return Ok(());
        }
        let empty_list =
            id.is_none() || id == Some(&Value::Null) || id.and_then(Value::as_str) == Some("");
        if empty_list {
            return self.kv_delete("disabledModels", provider_alias);
        }
        let target = id.unwrap().clone();
        let current = self
            .kv_get("disabledModels", provider_alias)?
            .filter(|v| v.is_array())
            .unwrap_or_else(|| json!([]));
        let next: Vec<Value> = match &current {
            Value::Array(a) => a.iter().filter(|v| *v != &target).cloned().collect(),
            _ => Vec::new(),
        };
        if next.is_empty() {
            self.kv_delete("disabledModels", provider_alias)
        } else {
            self.kv_set("disabledModels", provider_alias, &Value::Array(next))
        }
    }

    pub fn get_model_aliases(&self) -> Result<Value, String> {
        let mut out = serde_json::Map::new();
        for (k, v) in self.kv_get_all("modelAliases")? {
            out.insert(k, v);
        }
        Ok(Value::Object(out))
    }

    pub fn set_model_alias(&self, alias: &str, model: &str) -> Result<(), String> {
        self.kv_set("modelAliases", alias, &Value::String(model.to_string()))
    }

    pub fn delete_model_alias(&self, alias: &str) -> Result<(), String> {
        self.kv_delete("modelAliases", alias)
    }

    pub fn get_custom_models(&self) -> Result<Vec<Value>, String> {
        Ok(self
            .kv_get_all("customModels")?
            .into_iter()
            .map(|(_, v)| v)
            .collect())
    }
}

fn fallback_allow_text(cur: &Value) -> String {
    let allow = cur.get("access").and_then(|a| a.get("allow"));
    match allow {
        Some(v) => v.to_string(),
        None => "[]".to_string(),
    }
}

// ---- machine id + api key generation (shared/utils) ---------------------------

fn random_hex(bytes: usize) -> String {
    use sha2::Digest;
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seed = format!(
        "{}:{}:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let mut out = String::new();
    let mut counter = 0u32;
    while out.len() < bytes * 2 {
        let digest = sha2::Sha256::digest(format!("{seed}:{counter}").as_bytes());
        out.extend(digest.iter().map(|b| format!("{b:02x}")));
        counter += 1;
    }
    out.truncate(bytes * 2);
    out
}

/// UUID v4 (random hex, ponytail: std entropy from time+pid+counter —
/// the original used `crypto.randomUUID()`; upgrade the entropy source
/// below `random_hex` when a CSPRNG dep is added).
pub fn new_uuid_v4() -> String {
    let h = random_hex(16);
    let byte = |i: usize| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).unwrap_or(0);
    let mut d = [
        byte(0),
        byte(1),
        byte(2),
        byte(3),
        byte(4),
        byte(5),
        byte(6),
        byte(7),
        byte(8),
        byte(9),
        byte(10),
        byte(11),
        byte(12),
        byte(13),
        byte(14),
        byte(15),
    ];
    d[6] = (d[6] & 0x0f) | 0x40;
    d[8] = (d[8] & 0x3f) | 0x80;
    let hex: String = d.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

pub fn data_dir() -> std::path::PathBuf {
    if let Ok(v) = std::env::var("DATA_DIR")
        && !v.is_empty()
    {
        return std::path::PathBuf::from(v);
    }
    // Windows usually has no HOME; `std::env::home_dir` falls back
    // to USERPROFILE there (settings-crate pattern). Without this
    // the dir silently became cwd-relative on Windows.
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(std::env::home_dir)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    home.join(".9router")
}

fn load_raw_machine_id_in(dir: &Path) -> String {
    let file = dir.join("machine-id");
    if let Ok(text) = std::fs::read_to_string(&file) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let raw = {
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("ioreg")
                .args(["-rd1", "-c", "IOPlatformExpert"])
                .output()
                .ok()
                .and_then(|o| {
                    let s = String::from_utf8_lossy(&o.stdout);
                    s.lines()
                        .find(|l| l.contains("IOPlatformUUID"))
                        .and_then(|l| l.split('"').nth(3).map(str::to_string))
                })
                .filter(|s| !s.is_empty())
        }
        #[cfg(not(target_os = "macos"))]
        {
            None::<String>
        }
    }
    .unwrap_or_else(new_uuid_v4);
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(&file, &raw);
    raw
}

/// `getConsistentMachineId()` — sha256(raw + salt) hex, first 16 chars.
/// Salt from `MACHINE_ID_SALT` env or the default; persisted raw id
/// lives in `<data_dir>/machine-id` (created 0600-ish via default perms).
pub fn consistent_machine_id() -> String {
    let dir = data_dir();
    consistent_machine_id_in(&dir, machine_id_salt().as_str())
}

fn machine_id_salt() -> String {
    std::env::var("MACHINE_ID_SALT")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "endpoint-proxy-salt".to_string())
}

/// Explicit-dir variant of [`consistent_machine_id`] (tests/processes
/// that pass a data dir instead of relying on env).
pub fn consistent_machine_id_in(dir: &Path, salt: &str) -> String {
    use sha2::Digest;
    let raw = load_raw_machine_id_in(dir);
    // `9r-cli-auth` salt branch (machineId.js): extra = persisted
    // random cli-secret from `<data_dir>/auth/cli-secret` (generated
    // 0600 on first use), appended after the salt.
    let extra = if salt == "9r-cli-auth" {
        load_cli_secret_in(dir)
    } else {
        String::new()
    };
    let digest = sha2::Sha256::digest(format!("{raw}{salt}{extra}").as_bytes());
    digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()[..16]
        .to_string()
}

fn load_cli_secret_in(dir: &Path) -> String {
    let auth_dir = dir.join("auth");
    let file = auth_dir.join("cli-secret");
    if let Ok(text) = std::fs::read_to_string(&file) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let generated = random_hex(32);
    let _ = std::fs::create_dir_all(&auth_dir);
    let _ = std::fs::write(&file, &generated);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
    }
    generated
}

/// `generateApiKeyWithMachine(machineId)` — `sk-{machineId}-{keyId6}-{crc8}`
/// where crc8 is HMAC-SHA256 hex slice with the `API_KEY_SECRET` env
/// secret (default literal, same fallback as the original).
pub fn generate_api_key_with_machine(machine_id: &str) -> String {
    use hmac::{Hmac, Mac};
    let chars: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let seed = random_hex(16);
    let key_id: String = (0..6)
        .map(|i| chars[(seed.as_bytes()[i] as usize) % 36] as char)
        .collect();
    let secret = std::env::var("API_KEY_SECRET")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "endpoint-proxy-api-key-secret".to_string());
    let mut mac = <Hmac<sha2::Sha256> as Mac>::new_from_slice(secret.as_bytes())
        .expect("HMAC accepts any key length");
    mac.update(machine_id.as_bytes());
    mac.update(key_id.as_bytes());
    let crc = mac.finalize().into_bytes();
    let crc8: String = crc[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("sk-{machine_id}-{key_id}-{crc8}")
}

/// ISO-8601 UTC timestamp with milliseconds (`new Date().toISOString()` shape),
/// computed without a date library (civil-from-days algorithm).
pub fn now_iso_ms() -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let secs = (ms / 1000) as i64;
    let millis = ms % 1000;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (h, mi, s) = (sod / 3600, (sod % 3600) / 60, sod % 60);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{millis:03}Z")
}

fn civil_from_days(z0: i64) -> (i64, u32, u32) {
    // Howard Hinnant civil_from_days: shift epoch to 0000-03-01.
    let z = z0 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11], March = 0
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if month <= 2 { y + 1 } else { y };
    (year, month as u32, d as u32)
}

impl Store for SqliteStore {
    type Error = String;

    fn execute(&self, sql: &str, params: &[Value]) -> Result<usize, String> {
        let conn = self.lock()?;
        self.bump_write_gen();
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let bound: Vec<rusqlite::types::Value> = params.iter().map(value_to_sql).collect();
        stmt.execute(rusqlite::params_from_iter(bound))
            .map_err(|e| e.to_string())
    }

    fn query(&self, sql: &str, params: &[Value]) -> Result<Vec<Value>, String> {
        let conn = self.lock()?;
        // Raw SQL can write (e.g. INSERT ... RETURNING); treat
        // every call as a potential write for cache invalidation.
        self.bump_write_gen();
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let bound: Vec<rusqlite::types::Value> = params.iter().map(value_to_sql).collect();
        let mut rows = stmt
            .query(rusqlite::params_from_iter(bound))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let mut obj = serde_json::Map::new();
            for i in 0..row.as_ref().column_count() {
                let name = row.as_ref().column_name(i).unwrap_or("").to_string();
                let v: rusqlite::types::Value = row.get(i).unwrap_or(rusqlite::types::Value::Null);
                obj.insert(name, sql_to_value(v));
            }
            out.push(Value::Object(obj));
        }
        Ok(out)
    }
}

fn value_to_sql(v: &Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as S;
    match v {
        Value::Null => S::Null,
        Value::Bool(b) => S::Integer(if *b { 1 } else { 0 }),
        Value::Number(n) => n
            .as_i64()
            .map(S::Integer)
            .or_else(|| n.as_f64().map(S::Real))
            .unwrap_or(S::Null),
        Value::String(s) => S::Text(s.clone()),
        _ => S::Text(v.to_string()),
    }
}

fn sql_to_value(v: rusqlite::types::Value) -> Value {
    use rusqlite::types::Value as S;
    match v {
        S::Null => Value::Null,
        S::Integer(n) => Value::from(n),
        S::Real(f) => serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number),
        S::Text(s) => Value::String(s),
        S::Blob(b) => Value::Array(b.into_iter().map(Value::from).collect()),
    }
}

impl SqliteStore {
    // ---- accountLocks (persistent failure cooldowns) ----------------

    fn lock_row(
        r: &rusqlite::Row<'_>,
    ) -> Result<crate::account_locks::AccountLock, rusqlite::Error> {
        Ok(crate::account_locks::AccountLock {
            connection_id: r.get(0)?,
            provider: r.get(1)?,
            model: r.get(2)?,
            locked_until_ms: r.get(3)?,
            backoff_level: r.get(4)?,
            reason: r.get(5)?,
            updated_at_ms: r.get(6)?,
        })
    }

    const LOCK_COLS: &'static str =
        "connectionId, provider, model, lockedUntilMs, backoffLevel, reason, updatedAtMs";

    /// Insert or replace one lock. A shorter new lock never
    /// shortens an existing longer one for the same
    /// (connection, model) — concurrent failures only extend.
    pub fn upsert_account_lock(
        &self,
        lock: &crate::account_locks::AccountLock,
    ) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO accountLocks(connectionId, provider, model, lockedUntilMs, backoffLevel, reason, updatedAtMs)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(connectionId, model) DO UPDATE SET
               provider = excluded.provider,
               lockedUntilMs = MAX(lockedUntilMs, excluded.lockedUntilMs),
               backoffLevel = excluded.backoffLevel,
               reason = excluded.reason,
               updatedAtMs = excluded.updatedAtMs",
            rusqlite::params![
                lock.connection_id,
                lock.provider,
                lock.model,
                lock.locked_until_ms,
                lock.backoff_level,
                lock.reason,
                lock.updated_at_ms
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// All locks, optionally for one provider, latest expiry first.
    pub fn list_account_locks(
        &self,
        provider: Option<&str>,
    ) -> Result<Vec<crate::account_locks::AccountLock>, String> {
        let conn = self.lock()?;
        let sql = match provider {
            Some(_) => format!(
                "SELECT {} FROM accountLocks WHERE provider = ?1 ORDER BY lockedUntilMs DESC",
                Self::LOCK_COLS
            ),
            None => format!(
                "SELECT {} FROM accountLocks ORDER BY lockedUntilMs DESC",
                Self::LOCK_COLS
            ),
        };
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = match provider {
            Some(p) => stmt
                .query_map([p], Self::lock_row)
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>(),
            None => stmt
                .query_map([], Self::lock_row)
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>(),
        };
        rows.map_err(|e| e.to_string())
    }

    /// Locks for one connection.
    pub fn account_locks_for(
        &self,
        connection_id: &str,
    ) -> Result<Vec<crate::account_locks::AccountLock>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {} FROM accountLocks WHERE connectionId = ?1 ORDER BY lockedUntilMs DESC",
                Self::LOCK_COLS
            ))
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([connection_id], Self::lock_row)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// The active lock governing `(connection, model)` at `now_ms`
    /// (model-specific or account-level, latest expiry), if any.
    pub fn governing_account_lock(
        &self,
        connection_id: &str,
        model: Option<&str>,
        now_ms: i64,
    ) -> Result<Option<crate::account_locks::AccountLock>, String> {
        let locks = self.account_locks_for(connection_id)?;
        Ok(crate::account_locks::governing_lock(&locks, connection_id, model, now_ms).cloned())
    }

    /// Clear locks for a connection: one model, or all when
    /// `model` is `None` (success reset). Returns rows removed.
    pub fn clear_account_lock(
        &self,
        connection_id: &str,
        model: Option<&str>,
    ) -> Result<usize, String> {
        let conn = self.lock()?;
        let n = match model {
            Some(m) => conn.execute(
                "DELETE FROM accountLocks WHERE connectionId = ?1 AND model = ?2",
                rusqlite::params![connection_id, m],
            ),
            None => conn.execute(
                "DELETE FROM accountLocks WHERE connectionId = ?1",
                [connection_id],
            ),
        }
        .map_err(|e| e.to_string())?;
        Ok(n)
    }

    /// Delete expired locks. Returns rows removed.
    pub fn prune_expired_account_locks(&self, now_ms: i64) -> Result<usize, String> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM accountLocks WHERE lockedUntilMs <= ?1",
            [now_ms],
        )
        .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn settings_roundtrip_merges_defaults() {
        let store = SqliteStore::open_in_memory().unwrap();
        let initial = store.get_settings().unwrap();
        assert_eq!(initial["tunnelEnabled"], json!(false));
        let next = store
            .update_settings(&json!({"tunnelEnabled": true, "tunnelUrl": "https://x.example"}))
            .unwrap();
        assert_eq!(next["tunnelEnabled"], json!(true));
        assert_eq!(next["tunnelUrl"], json!("https://x.example"));
        // Persisted raw record keeps only the written keys.
        let raw = store.read_raw_settings().unwrap();
        assert_eq!(raw["tunnelEnabled"], json!(true));
        assert!(raw.get("cloudEnabled").is_none());
    }

    #[test]
    fn usage_batch_leader_handoff_drains_oversized_queue() {
        // Queue deeper than one leader tenure
        // (USAGE_LEADER_TENURE_BATCHES * USAGE_BATCH_MAX = 512):
        // the claiming caller must hand leadership off and
        // reclaim it until its own row (queued last) commits,
        // with every queued row recorded exactly once.
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        let detail = json!({
            "provider": "openai", "model": "gpt-x",
            "timestamp": "2026-12-13T00:00:00.000Z",
            "promptTokens": 1, "completionTokens": 1,
            "tokens": {"prompt_tokens": 1, "completion_tokens": 1},
        });
        let mut fakes = Vec::new();
        {
            let mut state = store.lock_usage_batch();
            // Simulate a busy leader so the caller queues as a
            // waiter instead of leading immediately.
            state.leader_active = true;
            for i in 0..600 {
                let pending = Arc::new(PendingUsage {
                    key: format!("fake-{i}"),
                    detail: detail.clone(),
                    result: Mutex::new(None),
                });
                state.queue.push_back(Arc::clone(&pending));
                fakes.push(pending);
            }
        }
        let caller_store = Arc::clone(&store);
        let caller_detail = detail.clone();
        let caller =
            std::thread::spawn(move || caller_store.record_usage_detail("real", &caller_detail));
        // Simulate the busy leader's tenure ending. If the caller
        // has not queued yet it simply becomes leader itself;
        // either way it must drain the whole queue.
        store.lock_usage_batch().leader_active = false;
        store.notify_usage_batch();
        caller.join().unwrap().unwrap();
        for pending in &fakes {
            assert_eq!(pending.result(), Some(Ok(())));
        }
        assert_eq!(store.get_total_requests_lifetime().unwrap(), 601);
        // kv rows only: the usageHistory mirrors of the same rows
        // must not double-count on read.
        assert_eq!(store.kv_get_all("usageDetails").unwrap().len(), 601);
    }

    #[test]
    fn store_query_execute_roundtrip() {
        let store = SqliteStore::open_in_memory().unwrap();
        store
            .execute(
                "INSERT INTO settings(id, data) VALUES(1, ?1)",
                &[json!("{}")],
            )
            .unwrap();
        let rows = store
            .query("SELECT data FROM settings WHERE id = 1", &[])
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["data"], json!("{}"));
    }

    #[test]
    fn api_key_roundtrip_and_access() {
        let store = SqliteStore::open_in_memory().unwrap();
        let created = store
            .create_api_key(
                &json!("mykey"),
                "mid123",
                "sk-mid123-abc123-deadbeef",
                "id-1",
                "2026-01-01T00:00:00.000Z",
                0,
                "[]",
            )
            .unwrap();
        assert_eq!(created["key"], json!("sk-mid123-abc123-deadbeef"));
        assert_eq!(created["isActive"], json!(true));
        assert_eq!(created["access"]["restricted"], json!(false));
        // Restrict access + deactivate; untouched fields must stick.
        let updated = store
            .update_api_key("id-1", Some(0), Some(1), Some("[\"paid\"]".to_string()))
            .unwrap()
            .unwrap();
        assert_eq!(updated["isActive"], json!(false));
        assert_eq!(updated["access"]["restricted"], json!(true));
        assert_eq!(updated["access"]["allow"], json!(["paid"]));
        assert_eq!(updated["name"], json!("mykey"));
        let list = store.get_api_keys().unwrap();
        assert_eq!(list.len(), 1);
        assert!(store.delete_api_key("id-1").unwrap());
        assert!(!store.delete_api_key("id-1").unwrap());
        assert!(store.get_api_key_by_id("id-1").unwrap().is_none());
    }

    #[test]
    fn combo_roundtrip_duplicate_name() {
        let store = SqliteStore::open_in_memory().unwrap();
        let created = store
            .create_combo(
                "c1",
                "my-combo",
                None,
                &json!(["gpt-4o", "claude"]),
                "2026-01-01T00:00:00.000Z",
            )
            .unwrap();
        assert_eq!(created["models"], json!(["gpt-4o", "claude"]));
        assert_eq!(created["kind"], Value::Null);
        assert!(store.get_combo_by_name("my-combo").unwrap().is_some());
        // UNIQUE(name) — the repo relies on this error path too.
        assert!(
            store
                .create_combo(
                    "c2",
                    "my-combo",
                    None,
                    &json!([]),
                    "2026-01-01T00:00:01.000Z"
                )
                .is_err()
        );
        let updated = store
            .update_combo(
                "c1",
                "my-combo",
                Some("llm"),
                &json!(["x"]),
                "2026-01-02T00:00:00.000Z",
            )
            .unwrap()
            .unwrap();
        assert_eq!(updated["kind"], json!("llm"));
        assert_eq!(updated["updatedAt"], json!("2026-01-02T00:00:00.000Z"));
        assert!(store.delete_combo("c1").unwrap());
        assert!(!store.delete_combo("c1").unwrap());
    }

    #[test]
    fn key_generation_format() {
        let key = generate_api_key_with_machine("aabbccddeeff0011");
        let parts: Vec<&str> = key.split('-').collect();
        assert_eq!(parts.len(), 4, "key: {key}");
        assert_eq!(parts[0], "sk");
        assert_eq!(parts[1], "aabbccddeeff0011");
        assert_eq!(parts[2].len(), 6);
        assert_eq!(parts[3].len(), 8);
        assert!(parts[3].chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(key, generate_api_key_with_machine("aabbccddeeff0011"));
    }

    #[test]
    fn machine_id_stable_16_hex() {
        let dir = std::env::temp_dir().join(format!(
            "openproxy-db-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // Seed a fixed raw id; the hash must be stable and 16 hex chars.
        std::fs::write(dir.join("machine-id"), "raw-seed-value\n").unwrap();
        let a = consistent_machine_id_in(&dir, "endpoint-proxy-salt");
        let b = consistent_machine_id_in(&dir, "endpoint-proxy-salt");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(a.len(), 16);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()), "mid: {a}");
        assert_eq!(a, b);
        // sha256("raw-seed-value" + "endpoint-proxy-salt") first 16 hex.
        use sha2::Digest;
        let expect: String = sha2::Sha256::digest(b"raw-seed-valueendpoint-proxy-salt")
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<String>()[..16]
            .to_string();
        assert_eq!(a, expect);
    }

    #[test]
    fn now_iso_shape() {
        let s = now_iso_ms();
        assert_eq!(s.len(), 24, "iso: {s}");
        assert!(s.ends_with('Z'));
        assert_eq!(&s[4..5], "-");
        assert_eq!(&s[10..11], "T");
        assert_eq!(&s[13..14], ":");
    }

    #[test]
    fn civil_from_days_known_dates() {
        // 1970-01-01 = day 0; 2000-02-29; 2026-12-09 (today per repo date).
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(20_796), (2026, 12, 9));
    }
}

#[cfg(test)]
mod providers_models_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kv_get_all_usage_details_reads_legacy_usage_history_rows() {
        let store = SqliteStore::open_in_memory().expect("store");
        {
            let conn = store.lock().expect("lock");
            conn.execute(
                "INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                rusqlite::params![
                    "2026-12-11T00:00:00.000Z","openai","gpt-5","conn1","k","/v1/chat/completions",10i64,5i64,0.01f64,"ok",
                    r#"{"cached_tokens":3}"#,
                    "{}"
                ],
            ).expect("insert");
        }
        let rows = store.kv_get_all("usageDetails").expect("rows");
        assert_eq!(rows.len(), 1);
        let (_, v) = &rows[0];
        assert_eq!(v.get("provider").and_then(Value::as_str), Some("openai"));
        assert_eq!(v.get("model").and_then(Value::as_str), Some("gpt-5"));
        assert_eq!(v.get("cachedTokens").and_then(Value::as_f64), Some(3.0));
    }

    #[test]
    fn kv_get_all_usage_details_dedupes_rust_mirrors_keeps_legacy() {
        let store = SqliteStore::open_in_memory().expect("store");
        // Two Rust-recorded rows (kv + usageHistory mirror each) and
        // one pre-existing legacy history row with no kv counterpart.
        for (key, ts) in [
            ("r1", "2026-12-11T00:00:00.000Z"),
            ("r2", "2026-12-11T00:00:01.000Z"),
        ] {
            store
                .record_usage_detail(
                    key,
                    &json!({"id": key, "timestamp": ts, "provider": "openai",
                        "model": "gpt-5", "connectionId": "conn1",
                        "endpoint": "/v1/chat/completions", "status": "ok",
                        "promptTokens": 10, "completionTokens": 5, "cost": 0.01}),
                )
                .expect("record");
        }
        {
            let conn = store.lock().expect("lock");
            conn.execute(
                "INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                rusqlite::params![
                    "2026-12-10T00:00:00.000Z","openai","gpt-5","conn1","k","/v1/chat/completions",7i64,2i64,0.01f64,"ok",
                    "{}",
                    "{}"
                ],
            ).expect("legacy insert");
        }
        let rows = store.kv_get_all("usageDetails").expect("rows");
        assert_eq!(rows.len(), 3, "mirrors must not double-count: {rows:?}");
    }

    #[test]
    fn kv_get_all_request_details_reads_legacy_table() {
        let store = SqliteStore::open_in_memory().expect("store");
        {
            let conn = store.lock().expect("lock");
            conn.execute(
                "INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                rusqlite::params![
                    "rd1","2026-12-11T00:00:00.000Z","openai","gpt-5","conn1","ok",
                    r#"{"request":{"messages":[{"role":"user","content":"hi"}]},"response":{"ok":true}}"#
                ],
            ).expect("insert");
        }
        let rows = store.kv_get_all("requestDetails").expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "rd1");
        assert_eq!(
            rows[0].1.get("provider").and_then(Value::as_str),
            Some("openai")
        );
        assert!(rows[0].1.get("request").is_some());
    }

    #[test]
    fn usage_daily_compat_aggregates_and_counts_lifetime() {
        let store = SqliteStore::open_in_memory().expect("store");
        let detail = json!({"timestamp":"2026-12-11T10:00:00.000Z","provider":"openai","model":"gpt-5","connectionId":"conn1","apiKey":"sk-test-1234567890abcd","promptTokens":10,"completionTokens":5,"cachedTokens":2,"cost":0.01,"status":"ok","endpoint":"/v1/chat/completions","tokens":{"prompt_tokens":10,"completion_tokens":5,"cached_tokens":2}});
        store.insert_usage_daily_compat(&detail).expect("daily");
        let day = store
            .get_usage_daily("2026-12-11")
            .expect("get")
            .expect("some");
        assert_eq!(day.get("requests").and_then(Value::as_i64), Some(1));
        assert_eq!(day.get("promptTokens").and_then(Value::as_f64), Some(10.0));
        let by_model = day
            .get("byModel")
            .and_then(Value::as_object)
            .expect("byModel");
        assert!(by_model.contains_key("gpt-5|openai"));
        let by_key = day
            .get("byApiKey")
            .and_then(Value::as_object)
            .expect("byApiKey");
        assert!(!by_key.is_empty());
        assert_eq!(store.get_total_requests_lifetime().expect("lifetime"), 1);
        // second insert increments lifetime and aggregates
        store.insert_usage_daily_compat(&detail).expect("daily2");
        let day2 = store
            .get_usage_daily("2026-12-11")
            .expect("get2")
            .expect("some2");
        assert_eq!(day2.get("requests").and_then(Value::as_i64), Some(2));
        assert_eq!(store.get_total_requests_lifetime().expect("lifetime2"), 2);
    }

    fn temp_db_path(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "openproxy-db-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("test.db")
    }

    fn cleanup_db(path: &std::path::Path) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn file_db_opens_in_wal_with_normal_synchronous() {
        let path = temp_db_path("wal");
        {
            let store = SqliteStore::open(&path).expect("open");
            let conn = store.lock().expect("lock");
            let mode: String = conn
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .expect("journal_mode");
            assert_eq!(mode, "wal");
            let synchronous: i64 = conn
                .query_row("PRAGMA synchronous", [], |r| r.get(0))
                .expect("synchronous");
            // 1 = NORMAL (only paired with WAL; see `configure`).
            assert_eq!(synchronous, 1);
            let busy_timeout: i64 = conn
                .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
                .expect("busy_timeout");
            assert_eq!(busy_timeout, 5000);
        }
        cleanup_db(&path);
    }

    #[test]
    fn usage_cache_byte_identical_and_invalidated_by_own_writes() {
        let store = SqliteStore::open_in_memory().expect("store");
        let detail = json!({"id":"a","timestamp":"2026-12-11T10:00:00.000Z","provider":"openai","model":"gpt-5","connectionId":"conn1","apiKey":"k","promptTokens":10,"completionTokens":5,"cachedTokens":2,"cost":0.01,"status":"ok","endpoint":"/v1/chat/completions","tokens":{"prompt_tokens":10,"completion_tokens":5,"cached_tokens":2}});
        store.kv_set("usageDetails", "a", &detail).expect("kv");
        store.insert_usage_history_compat(&detail).expect("hist");
        store
            .insert_request_detail_compat("a", &detail)
            .expect("rd");

        let first = store.kv_get_all("usageDetails").expect("rows1");
        let first_bytes = serde_json::to_vec(&first).expect("bytes1");
        let cached_ptr = {
            let cache = store.usage_cache.lock().expect("cache");
            Arc::as_ptr(&cache.get("usageDetails").expect("cached").rows)
        };
        // Second read: byte-identical and served from the same
        // cached allocation (no re-read/re-parse).
        let second = store.kv_get_all("usageDetails").expect("rows2");
        assert_eq!(serde_json::to_vec(&second).expect("bytes2"), first_bytes);
        {
            let cache = store.usage_cache.lock().expect("cache");
            assert!(std::ptr::eq(
                cached_ptr,
                Arc::as_ptr(&cache.get("usageDetails").expect("cached").rows)
            ));
        }
        let rd_first = store.kv_get_all("requestDetails").expect("rd1");
        assert_eq!(rd_first.len(), 1);
        assert_eq!(
            serde_json::to_vec(&store.kv_get_all("requestDetails").expect("rd2"))
                .expect("rd bytes"),
            serde_json::to_vec(&rd_first).expect("rd bytes1")
        );

        // In-place update with the same serialized length must
        // still invalidate (write_gen, not a size/count heuristic).
        let mut updated = detail.clone();
        updated["model"] = json!("gpt-6");
        store.kv_set("usageDetails", "a", &updated).expect("kv2");
        let after_update = store.kv_get_all("usageDetails").expect("rows3");
        assert_ne!(
            serde_json::to_vec(&after_update).expect("bytes3"),
            first_bytes
        );
        assert!(
            after_update
                .iter()
                .any(|(k, v)| k == "a" && v.get("model").and_then(Value::as_str) == Some("gpt-6"))
        );

        // History insert, request-detail insert, kv delete, and
        // snapshot replace each invalidate.
        // Distinct row: re-inserting `detail` itself would now be
        // deduped as a mirror of the kv row (same id/fingerprint).
        let mut hist2 = detail.clone();
        hist2["id"] = json!("hist2");
        hist2["timestamp"] = json!("2026-12-11T10:00:01.000Z");
        store.insert_usage_history_compat(&hist2).expect("hist2");
        assert_eq!(
            store.kv_get_all("usageDetails").expect("rows4").len(),
            after_update.len() + 1
        );
        store
            .insert_request_detail_compat("b", &detail)
            .expect("rd b");
        assert_eq!(store.kv_get_all("requestDetails").expect("rd3").len(), 2);
        store.kv_delete("usageDetails", "a").expect("del");
        assert!(
            store
                .kv_get_all("usageDetails")
                .expect("rows5")
                .iter()
                .all(|(k, _)| k != "a")
        );
        store.replace_snapshot(&json!({})).expect("snapshot");
        // kv rows are gone; legacy usageHistory rows remain.
        let after_snapshot = store.kv_get_all("usageDetails").expect("rows6");
        assert!(!after_snapshot.is_empty());
        assert!(
            after_snapshot
                .iter()
                .all(|(k, _)| k.starts_with("usageHistory:"))
        );
    }

    #[test]
    fn usage_cache_invalidated_by_other_connection_writes() {
        let path = temp_db_path("cache-xconn");
        let detail = json!({"id":"a","timestamp":"2026-12-11T10:00:00.000Z","provider":"openai","model":"gpt-5","connectionId":"conn1","apiKey":"k","promptTokens":10,"completionTokens":5,"cost":0.01,"status":"ok","endpoint":"/v1/chat/completions","tokens":{"prompt_tokens":10,"completion_tokens":5}});
        {
            let store_a = SqliteStore::open(&path).expect("open a");
            store_a.kv_set("usageDetails", "a", &detail).expect("kv a");
            let first = store_a.kv_get_all("usageDetails").expect("rows1");
            assert_eq!(first.len(), 1);
            // Warm both caches on A.
            assert_eq!(store_a.kv_get_all("requestDetails").expect("rd1").len(), 0);

            // A second store (another connection, as the gateway
            // usage writer / another process would be) writes:
            // data_version must invalidate A's cache, including a
            // same-length in-place update.
            let store_b = SqliteStore::open(&path).expect("open b");
            let mut updated = detail.clone();
            updated["model"] = json!("gpt-6");
            store_b.kv_set("usageDetails", "a", &updated).expect("kv b");
            store_b
                .insert_request_detail_compat("a", &detail)
                .expect("rd b");
            let after = store_a.kv_get_all("usageDetails").expect("rows2");
            assert_eq!(after.len(), 1);
            assert_eq!(
                after[0].1.get("model").and_then(Value::as_str),
                Some("gpt-6")
            );
            assert_eq!(store_a.kv_get_all("requestDetails").expect("rd2").len(), 1);

            // Raw SQL through a bare connection (external process)
            // also invalidates.
            {
                let raw = rusqlite::Connection::open(&path).expect("raw");
                raw.execute(
                    "INSERT INTO kv(scope, key, value) VALUES('usageDetails', 'raw', ?1)",
                    [serde_json::to_string(&detail).expect("json")],
                )
                .expect("raw insert");
            }
            let after_raw = store_a.kv_get_all("usageDetails").expect("rows3");
            assert_eq!(after_raw.len(), 2);
            assert!(after_raw.iter().any(|(k, _)| k == "raw"));
        }
        cleanup_db(&path);
    }

    #[test]
    fn kv_and_disabled_roundtrip() {
        let store = SqliteStore::open_in_memory().unwrap();
        store
            .disable_models("anthropic", &[json!("m1"), json!("m2")])
            .unwrap();
        let all = store.get_disabled_models().unwrap();
        assert_eq!(all["anthropic"], json!(["m1", "m2"]));
        store
            .disable_models("anthropic", &[json!("m2"), json!("m3")])
            .unwrap();
        assert_eq!(
            store.get_disabled_models().unwrap()["anthropic"],
            json!(["m1", "m2", "m3"])
        );
        store
            .enable_models("anthropic", Some(&json!("m1")))
            .unwrap();
        assert_eq!(
            store.get_disabled_models().unwrap()["anthropic"],
            json!(["m2", "m3"])
        );
        store.enable_models("anthropic", None).unwrap();
        assert_eq!(store.get_disabled_models().unwrap(), json!({}));
    }

    #[test]
    fn provider_connection_crud_and_dedupe() {
        let store = SqliteStore::open_in_memory().unwrap();
        let created = store
            .create_provider_connection(&json!({
                "provider": "anthropic", "authType": "apikey",
                "name": "c1", "apiKey": "sk-x", "priority": 1,
                "isActive": true, "testStatus": "unknown",
            }))
            .unwrap();
        let id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["name"], json!("c1"));
        assert_eq!(created["apiKey"], json!("sk-x"));
        let got = store.get_provider_connection_by_id(&id).unwrap().unwrap();
        assert_eq!(got["apiKey"], json!("sk-x"));
        // Same name + allowOverwrite=false -> conflict error string.
        let dup = store.create_provider_connection(&json!({
            "provider": "anthropic", "authType": "apikey",
            "name": "c1", "apiKey": "sk-y", "allowOverwrite": false,
        }));
        assert!(dup.is_err(), "dup must conflict: {dup:?}");
        // With allowOverwrite=true the apiKey rotates in place.
        let rotated = store
            .create_provider_connection(&json!({
                "provider": "anthropic", "authType": "apikey",
                "name": "c1", "apiKey": "sk-y", "allowOverwrite": true,
            }))
            .unwrap();
        assert_eq!(rotated["id"].as_str().unwrap(), id.as_str());
        assert_eq!(rotated["apiKey"], json!("sk-y"));
        // Update + delete.
        let updated = store
            .update_provider_connection(&id, &json!({"isActive": false}))
            .unwrap()
            .unwrap();
        assert_eq!(updated["isActive"], json!(false));
        assert!(store.delete_provider_connection(&id).unwrap());
        assert!(store.get_provider_connection_by_id(&id).unwrap().is_none());
    }

    #[test]
    fn provider_node_and_pool_roundtrip() {
        let store = SqliteStore::open_in_memory().unwrap();
        let node = store
            .create_provider_node(&json!({
                "id": "openai-compat-x", "type": "openai-compat",
                "name": "My Node", "prefix": "mx", "apiType": "chat",
                "baseUrl": "https://example.com/v1",
            }))
            .unwrap();
        assert_eq!(node["prefix"], json!("mx"));
        let got = store
            .get_provider_node_by_id("openai-compat-x")
            .unwrap()
            .unwrap();
        assert_eq!(got["baseUrl"], json!("https://example.com/v1"));
        let updated = store
            .update_provider_node("openai-compat-x", &json!({"name": "Renamed"}))
            .unwrap()
            .unwrap();
        assert_eq!(updated["name"], json!("Renamed"));
        assert!(
            store
                .delete_provider_node("openai-compat-x")
                .unwrap()
                .is_some()
        );

        let pool = store
            .create_proxy_pool(&json!({"name": "p1", "proxyUrl": "http://127.0.0.1:8080"}))
            .unwrap();
        let pid = pool["id"].as_str().unwrap().to_string();
        assert_eq!(pool["type"], json!("http"));
        assert!(store.get_proxy_pool_by_id(&pid).unwrap().is_some());
        assert!(store.delete_proxy_pool(&pid).unwrap().is_some());
    }
}

impl SqliteStore {
    /// Dump the backup snapshot (the shape `replace_snapshot`
    /// consumes, minus the caller's `schemaVersion`/`exportedAt`
    /// stamps) as one consistent point-in-time read.
    ///
    /// All tables are read inside a single deferred read
    /// transaction. In WAL mode that pins one committed snapshot —
    /// including frames still only in the `-wal` file, so a backup
    /// taken before any checkpoint captures the latest committed
    /// state — while writers on other connections (the gateway
    /// usage writer, background refresh, a second process) keep
    /// committing without tearing the dump across tables. Reading
    /// table-by-table through the individual getters instead
    /// could capture e.g. an API key from before a rotation and
    /// the combo from after it.
    ///
    /// `kv` scopes are read raw (see `kv_scope_conn`): no
    /// compat-table synthetic rows. Only non-empty scopes appear
    /// under `kv`. Any read error aborts the dump — a backup must
    /// never silently degrade to empty arrays, which a later
    /// restore would faithfully apply as a wipe.
    pub fn dump_snapshot(&self, kv_scopes: &[&str]) -> Result<Value, String> {
        let conn = self.lock()?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let settings = merge_with_defaults(Self::raw_settings_conn(&tx))?;
        let api_keys = Self::api_keys_conn(&tx)?;
        let combos = Self::combos_conn(&tx)?;
        let provider_connections = Self::provider_connections_conn(&tx, None, None)?;
        let provider_nodes = Self::provider_nodes_conn(&tx, None)?;
        let proxy_pools = Self::proxy_pools_conn(&tx, None, None)?;
        let mut kv = serde_json::Map::new();
        for scope in kv_scopes {
            let entries = Self::kv_scope_conn(&tx, scope)?;
            if !entries.is_empty() {
                let mut m = serde_json::Map::new();
                for (k, v) in entries {
                    m.insert(k, v);
                }
                kv.insert((*scope).to_string(), Value::Object(m));
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(json!({
            "settings": settings,
            "apiKeys": api_keys,
            "combos": combos,
            "providerConnections": provider_connections,
            "providerNodes": provider_nodes,
            "proxyPools": proxy_pools,
            "kv": Value::Object(kv),
        }))
    }

    /// Replace all persisted state with `snapshot` (shape produced by
    /// `dump_snapshot` / db-backups export). Transactional.
    pub fn replace_snapshot(&self, snapshot: &Value) -> Result<(), String> {
        let conn = self.lock()?;
        self.bump_write_gen();
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        for t in [
            "settings",
            "apiKeys",
            "combos",
            "providerConnections",
            "providerNodes",
            "proxyPools",
            "kv",
        ] {
            tx.execute(&format!("DELETE FROM {t}"), [])
                .map_err(|e| e.to_string())?;
        }
        // settings
        if let Some(settings) = snapshot.get("settings") {
            let data = serde_json::to_string(settings).unwrap_or_else(|_| "{}".into());
            tx.execute(
                "INSERT INTO settings(id,data) VALUES(1, ?1)",
                rusqlite::params![data],
            )
            .map_err(|e| e.to_string())?;
        }
        // apiKeys
        if let Some(arr) = snapshot.get("apiKeys").and_then(Value::as_array) {
            for v in arr {
                tx.execute("INSERT OR REPLACE INTO apiKeys(id,key,name,machineId,isActive,createdAt,accessRestricted,accessAllow) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                    rusqlite::params![v.get("id").and_then(Value::as_str).unwrap_or_default(), v.get("key").and_then(Value::as_str).unwrap_or_default(), v.get("name").and_then(Value::as_str), v.get("machineId").and_then(Value::as_str), if v.get("isActive")==Some(&Value::Bool(false)) {0} else {1}, v.get("createdAt").and_then(Value::as_str).unwrap_or_default(), if v.get("accessRestricted")==Some(&Value::Bool(true)) {1} else {0}, serde_json::to_string(v.get("accessAllow").unwrap_or(&json!([]))).unwrap_or_else(|_| "[]".into())]).map_err(|e| e.to_string())?;
            }
        }
        // combos
        if let Some(arr) = snapshot.get("combos").and_then(Value::as_array) {
            for v in arr {
                tx.execute("INSERT OR REPLACE INTO combos(id,name,kind,models,createdAt,updatedAt) VALUES(?1,?2,?3,?4,?5,?6)",
                    rusqlite::params![v.get("id").and_then(Value::as_str).unwrap_or_default(), v.get("name").and_then(Value::as_str).unwrap_or_default(), v.get("kind").and_then(Value::as_str), serde_json::to_string(v.get("models").unwrap_or(&json!([]))).unwrap_or_else(|_| "[]".into()), v.get("createdAt").and_then(Value::as_str).unwrap_or_default(), v.get("updatedAt").and_then(Value::as_str).unwrap_or_default()]).map_err(|e| e.to_string())?;
            }
        }
        // providerConnections
        if let Some(arr) = snapshot
            .get("providerConnections")
            .and_then(Value::as_array)
        {
            for v in arr {
                let mut rest = serde_json::Map::new();
                if let Some(o) = v.as_object() {
                    for (k, val) in o {
                        match k.as_str() {
                            "id" | "provider" | "authType" | "name" | "email" | "priority"
                            | "isActive" | "createdAt" | "updatedAt" => {}
                            _ => {
                                rest.insert(k.clone(), val.clone());
                            }
                        }
                    }
                }
                tx.execute("INSERT OR REPLACE INTO providerConnections(id,provider,authType,name,email,priority,isActive,data,createdAt,updatedAt) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                    rusqlite::params![v.get("id").and_then(Value::as_str).unwrap_or_default(), v.get("provider").and_then(Value::as_str).unwrap_or_default(), v.get("authType").and_then(Value::as_str).unwrap_or("oauth"), v.get("name").and_then(Value::as_str), v.get("email").and_then(Value::as_str), v.get("priority").and_then(Value::as_i64), if v.get("isActive")==Some(&Value::Bool(false)) {0} else {1}, serde_json::to_string(&Value::Object(rest)).unwrap_or_else(|_| "{}".into()), v.get("createdAt").and_then(Value::as_str).unwrap_or_default(), v.get("updatedAt").and_then(Value::as_str).unwrap_or_default()]).map_err(|e| e.to_string())?;
            }
        }
        // providerNodes
        if let Some(arr) = snapshot.get("providerNodes").and_then(Value::as_array) {
            for v in arr {
                let mut rest = serde_json::Map::new();
                if let Some(o) = v.as_object() {
                    for (k, val) in o {
                        match k.as_str() {
                            "id" | "type" | "name" | "createdAt" | "updatedAt" => {}
                            _ => {
                                rest.insert(k.clone(), val.clone());
                            }
                        }
                    }
                }
                tx.execute("INSERT OR REPLACE INTO providerNodes(id,type,name,data,createdAt,updatedAt) VALUES(?1,?2,?3,?4,?5,?6)",
                    rusqlite::params![v.get("id").and_then(Value::as_str).unwrap_or_default(), v.get("type").and_then(Value::as_str), v.get("name").and_then(Value::as_str), serde_json::to_string(&Value::Object(rest)).unwrap_or_else(|_| "{}".into()), v.get("createdAt").and_then(Value::as_str).unwrap_or_default(), v.get("updatedAt").and_then(Value::as_str).unwrap_or_default()]).map_err(|e| e.to_string())?;
            }
        }
        // proxyPools
        if let Some(arr) = snapshot.get("proxyPools").and_then(Value::as_array) {
            for v in arr {
                let mut rest = serde_json::Map::new();
                if let Some(o) = v.as_object() {
                    for (k, val) in o {
                        match k.as_str() {
                            "id" | "isActive" | "testStatus" | "createdAt" | "updatedAt" => {}
                            _ => {
                                rest.insert(k.clone(), val.clone());
                            }
                        }
                    }
                }
                tx.execute("INSERT OR REPLACE INTO proxyPools(id,isActive,testStatus,data,createdAt,updatedAt) VALUES(?1,?2,?3,?4,?5,?6)",
                    rusqlite::params![v.get("id").and_then(Value::as_str).unwrap_or_default(), if v.get("isActive")==Some(&Value::Bool(false)) {0} else {1}, v.get("testStatus").and_then(Value::as_str), serde_json::to_string(&Value::Object(rest)).unwrap_or_else(|_| "{}".into()), v.get("createdAt").and_then(Value::as_str).unwrap_or_default(), v.get("updatedAt").and_then(Value::as_str).unwrap_or_default()]).map_err(|e| e.to_string())?;
            }
        }
        // kv: {scope:{key:value}}
        if let Some(kv) = snapshot.get("kv").and_then(Value::as_object) {
            for (scope, entries) in kv {
                if let Some(m) = entries.as_object() {
                    for (k, v) in m {
                        let data = serde_json::to_string(v).unwrap_or_else(|_| "null".into());
                        tx.execute(
                            "INSERT OR REPLACE INTO kv(scope,key,value) VALUES(?1,?2,?3)",
                            rusqlite::params![scope, k, data],
                        )
                        .map_err(|e| e.to_string())?;
                    }
                }
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }
}
