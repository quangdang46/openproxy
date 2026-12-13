//! Catalog-sync route pure cores (summary + response bodies), the
//! GET handler (reads the on-disk catalog and restores the sync
//! state from it — `sync.js` `restoreEtag`, `getSyncState`), and
//! the auto-sync policy: env config, staleness expiry, and the
//! timer's next-wake computation ([`CatalogAutoSyncConfig`],
//! [`catalog_age`], [`next_auto_sync_delay`]).
//! POST and the periodic timer are wired live in the server
//! (`crates/server/src/models_extra_routes.rs::catalog_sync_post` /
//! `spawn_catalog_auto_sync`: fetch `https://models.dev/api.json`,
//! build via `openproxy_core::models_catalog::build_catalog`, write
//! atomically with the slim raw copy); duplicating that
//! fetch/build/write flow here would be a second implementation of
//! the same module, so `post` points at it instead of
//! re-implementing it. This crate owns only the pure policy the
//! server timer drives, so interval/staleness/env parsing is
//! testable without a network or a runtime.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `CATALOG_URL`.
pub const CATALOG_SYNC_URL: &str = "https://models.dev/api.json";
/// `SYNC_INTERVAL_MS`: 24h in ms. Kept as the default staleness
/// budget ([`DEFAULT_CATALOG_MAX_AGE`]): the oracle re-synced daily,
/// so a catalog older than this is expired.
pub const CATALOG_SYNC_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;

/// Default timer wake/check period: hourly. A wake only stats the
/// catalog file; a fetch happens only when the catalog is missing,
/// corrupt, or older than the max age, and attempts (including
/// failed ones) are spaced at least this far apart, so the check
/// period doubles as the failure-retry rate limit.
pub const DEFAULT_CATALOG_SYNC_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// Default staleness expiry: 24h (the oracle `SYNC_INTERVAL_MS`).
pub const DEFAULT_CATALOG_MAX_AGE: Duration = Duration::from_millis(CATALOG_SYNC_INTERVAL_MS);
/// Env-configured intervals below this are clamped up to it, so a
/// typo cannot turn the failure-retry path into a models.dev
/// hammer. (Direct struct construction in tests bypasses the
/// clamp; only env parsing applies it.)
pub const MIN_CATALOG_SYNC_INTERVAL: Duration = Duration::from_secs(60);

/// Periodic catalog auto-sync policy, from the environment:
///
/// - `OPENPROXY_CATALOG_AUTO_SYNC` — on by default;
///   `0`/`false`/`off`/`no` disables the timer entirely (manual
///   `POST /api/models/catalog-sync` still works).
/// - `OPENPROXY_CATALOG_SYNC_INTERVAL_SECS` — timer check period
///   and minimum spacing between auto-sync attempts (default
///   3600, clamped to at least 60; `0` disables the timer).
/// - `OPENPROXY_CATALOG_MAX_AGE_SECS` — staleness expiry: a
///   catalog older than this (by its `syncedAt`, else file mtime)
///   is re-synced at the next wake (default 86400; `0` = never
///   expires, so only a missing/corrupt catalog auto-syncs).
///
/// Unparseable values fall back to the defaults (same policy as
/// `ServeConfig::from_env` — a typo in an optional knob must not
/// refuse to start).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogAutoSyncConfig {
    pub enabled: bool,
    pub interval: Duration,
    /// `None` = catalog never expires by age.
    pub max_age: Option<Duration>,
}

impl Default for CatalogAutoSyncConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: DEFAULT_CATALOG_SYNC_INTERVAL,
            max_age: Some(DEFAULT_CATALOG_MAX_AGE),
        }
    }
}

impl CatalogAutoSyncConfig {
    pub fn from_env() -> Self {
        Self::parse(
            std::env::var("OPENPROXY_CATALOG_AUTO_SYNC").ok().as_deref(),
            std::env::var("OPENPROXY_CATALOG_SYNC_INTERVAL_SECS")
                .ok()
                .as_deref(),
            std::env::var("OPENPROXY_CATALOG_MAX_AGE_SECS")
                .ok()
                .as_deref(),
        )
    }

    pub fn parse(
        auto_sync: Option<&str>,
        interval_secs: Option<&str>,
        max_age_secs: Option<&str>,
    ) -> Self {
        let defaults = Self::default();
        let mut enabled = match auto_sync.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") => defaults.enabled,
            Some("0" | "false" | "off" | "no") => false,
            Some("1" | "true" | "on" | "yes") => true,
            // Unrecognized: keep the default rather than guess.
            Some(_) => defaults.enabled,
        };
        let interval = match interval_secs.and_then(|v| v.trim().parse::<u64>().ok()) {
            Some(0) => {
                enabled = false;
                defaults.interval
            }
            Some(secs) => Duration::from_secs(secs).max(MIN_CATALOG_SYNC_INTERVAL),
            None => defaults.interval,
        };
        let max_age = match max_age_secs.and_then(|v| v.trim().parse::<u64>().ok()) {
            Some(0) => None,
            Some(secs) => Some(Duration::from_secs(secs)),
            None => defaults.max_age,
        };
        Self {
            enabled,
            interval,
            max_age,
        }
    }
}

/// Age of the on-disk catalog: `now - syncedAt` when the file
/// carries a numeric `syncedAt`, else `now - mtime`. `None` when
/// the file is missing or unparseable (both count as stale: an
/// auto-sync rewrites a corrupt file, self-healing it). A
/// timestamp in the future (clock skew) saturates to age zero.
pub fn catalog_age(file: &Path, now_ms: u64) -> Option<Duration> {
    let text = std::fs::read_to_string(file).ok()?;
    let parsed: Value = serde_json::from_str(&text).ok()?;
    let stamp_ms = match parsed.get("syncedAt").and_then(Value::as_u64) {
        Some(ms) => ms,
        None => {
            let mtime = std::fs::metadata(file).ok()?.modified().ok()?;
            let d = mtime.duration_since(std::time::UNIX_EPOCH).ok()?;
            d.as_millis() as u64
        }
    };
    Some(Duration::from_millis(now_ms.saturating_sub(stamp_ms)))
}

/// Staleness expiry: missing/corrupt (`age == None`) is always
/// stale; a present catalog is stale once its age reaches the max
/// age, and never stale by age when expiry is disabled
/// (`max_age == None`).
pub fn is_stale(age: Option<Duration>, max_age: Option<Duration>) -> bool {
    match (age, max_age) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(age), Some(max_age)) => age >= max_age,
    }
}

/// How long the auto-sync timer should sleep before its next wake,
/// given the catalog `age` (`None` = missing/corrupt) and how long
/// ago the last auto-sync attempt started (`None` = none yet this
/// process). The caller re-evaluates after sleeping and syncs iff
/// [`is_stale`] then holds, so:
///
/// - stale/missing: wake now, unless the last attempt was less
///   than `interval` ago (failure-retry rate limit);
/// - fresh: wake at expiry or after `interval`, whichever is
///   sooner (the interval wake notices a deleted/corrupted file
///   and bounds expiry overshoot); never-expires wakes per
///   `interval` for the same reason.
pub fn next_auto_sync_delay(
    config: &CatalogAutoSyncConfig,
    age: Option<Duration>,
    since_last_attempt: Option<Duration>,
) -> Duration {
    if is_stale(age, config.max_age) {
        return match since_last_attempt {
            Some(since) if since < config.interval => config.interval - since,
            _ => Duration::ZERO,
        };
    }
    let until_expiry = match (age, config.max_age) {
        (Some(age), Some(max_age)) => max_age.saturating_sub(age),
        _ => config.interval,
    };
    until_expiry.min(config.interval)
}

/// Default catalog file (`sync.js` `CATALOG_FILE`):
/// `<DATA_DIR>/model-catalog.json`.
pub fn default_catalog_file() -> PathBuf {
    openproxy_db::sqlite_store::data_dir().join("model-catalog.json")
}

/// Fresh `getSyncState` before any sync/restore, with the default
/// auto-sync policy. `intervalMs`/`intervalSeconds` report the
/// timer check period; `autoSync`/`maxAgeMs`/`stale` expose the
/// policy and the catalog's current freshness to the dashboard
/// card. `running`/`lastError`/`lastResult`/`nextSync` are the
/// server timer's runtime fields, overlaid by the server route;
/// the pure cores here report them idle.
pub fn default_sync_state(file: &Path) -> Value {
    default_sync_state_with_config(file, &CatalogAutoSyncConfig::default())
}

/// [`default_sync_state`] for an explicit auto-sync policy (the
/// server passes the env-derived config).
pub fn default_sync_state_with_config(file: &Path, config: &CatalogAutoSyncConfig) -> Value {
    json!({
        "running": false,
        "lastSync": Value::Null,
        "lastError": Value::Null,
        "lastResult": Value::Null,
        "nextSync": Value::Null,
        "etag": Value::Null,
        "fileVersion": Value::Null,
        "file": file.display().to_string(),
        "url": CATALOG_SYNC_URL,
        "intervalMs": config.interval.as_millis() as u64,
        "intervalSeconds": config.interval.as_secs(),
        "autoSync": config.enabled,
        "maxAgeMs": config.max_age.map(|d| d.as_millis() as u64),
        "stale": true,
    })
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `(state, catalog summary)` for GET: restore `etag` /
/// `fileVersion` / `lastSync` from the catalog file like
/// `restoreEtag`; any read/parse/stat failure
/// leaves the default state and a `null` catalog (the route's
/// catch, `route.js:18-20`).
pub fn sync_state_for(file: &Path) -> (Value, Option<Value>) {
    sync_state_for_with_config(file, &CatalogAutoSyncConfig::default())
}

/// [`sync_state_for`] for an explicit auto-sync policy; also
/// resolves `stale` against the catalog's age at `now`.
pub fn sync_state_for_with_config(
    file: &Path,
    config: &CatalogAutoSyncConfig,
) -> (Value, Option<Value>) {
    let mut default = default_sync_state_with_config(file, config);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    if let Some(obj) = default.as_object_mut() {
        obj.insert(
            "stale".into(),
            json!(is_stale(catalog_age(file, now_ms), config.max_age)),
        );
    }
    let Ok(text) = std::fs::read_to_string(file) else {
        return (default, None);
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
        return (default, None);
    };
    let Ok(meta) = std::fs::metadata(file) else {
        return (default, None);
    };
    let mut state = default;
    if let Some(obj) = state.as_object_mut() {
        let etag = parsed
            .get("etag")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or(Value::Null);
        obj.insert("etag".into(), etag);
        // `state.fileVersion = parsed.v || 1`.
        let file_version = parsed
            .get("v")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!(1));
        obj.insert("fileVersion".into(), file_version);
        if let Ok(mtime) = meta.modified()
            && let Ok(d) = mtime.duration_since(std::time::UNIX_EPOCH)
        {
            obj.insert("lastSync".into(), json!(d.as_millis() as u64));
        }
    }
    let summary = catalog_summary(&parsed, meta.len());
    (state, Some(summary))
}

/// GET handler over an explicit catalog file
/// `{...getSyncState, catalog}`
/// where `catalog` is the on-disk summary or `null`.
pub fn get_from(file: &Path) -> Value {
    get_from_with_config(file, &CatalogAutoSyncConfig::default())
}

/// [`get_from`] for an explicit auto-sync policy.
pub fn get_from_with_config(file: &Path, config: &CatalogAutoSyncConfig) -> Value {
    let (state, summary) = sync_state_for_with_config(file, config);
    get_body(&state, summary.as_ref())
}

/// GET handler over the default
/// catalog file.
pub async fn get() -> Result<Value, String> {
    Ok(get_from(&default_catalog_file()))
}

/// Catalog summary: `syncedAt` passes through;
/// `models`/`providers` count the keys of the parsed objects
/// (`Object.keys(parsed.models || {}).length`); `bytes` is the file
/// size, passed in.
pub fn catalog_summary(parsed: &Value, bytes: u64) -> Value {
    let count = |k: &str| {
        parsed
            .get(k)
            .and_then(Value::as_object)
            .map(|o| o.len())
            .unwrap_or(0)
    };
    json!({
        "syncedAt": parsed.get("syncedAt").cloned().unwrap_or(Value::Null),
        "models": count("models"),
        "providers": count("providers"),
        "bytes": bytes,
    })
}

/// GET body: `{...state, catalog }` — the sync state
/// spread with the catalog summary (or null) winning on key collision.
pub fn get_body(state: &Value, catalog: Option<&Value>) -> Value {
    let mut out = state.as_object().cloned().unwrap_or_default();
    out.insert("catalog".into(), catalog.cloned().unwrap_or(Value::Null));
    Value::Object(out)
}

/// POST success body.
pub fn post_success_body(result: &Value) -> Value {
    json!({ "success": true, "result": result })
}

/// POST busy body: `{ error: getSyncState.lastError ||
/// "sync in progress" }` — the caller supplies the last error ("" when
/// unset, which falls back to "sync in progress").
pub fn post_busy_body(last_error: &str) -> Value {
    let msg = if last_error.is_empty() {
        "sync in progress"
    } else {
        last_error
    };
    json!({ "error": msg })
}

/// POST handler — wired live in the server
/// (`crates/server/src/models_extra_routes.rs::catalog_sync_post`);
/// this crate does not re-implement the fetch/build/write flow
/// (see the module doc). Use that route.
pub async fn post() -> Result<Value, String> {
    Err("catalog sync POST is wired in the server (crates/server/src/models_extra_routes.rs::catalog_sync_post)".to_string())
}
