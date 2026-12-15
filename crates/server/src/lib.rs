use openproxy_core::upstream_body::{
    read_body_capped, read_json_capped, read_text_capped, SseByteLineBuffer, SseLineBuffer,
    MAX_UPSTREAM_BODY_BYTES, MAX_UPSTREAM_MEDIA_BYTES,
};
use std::path::PathBuf;

use futures_util::Stream;

use axum::{
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::get,
    Router,
};
use openproxy_http_api::{combos, health_version, keys, tags, v1};
use serde_json::{json, Value};

fn cors_headers(map: &serde_json::Map<String, Value>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (k, v) in map {
        if let Some(s) = v.as_str() {
            if let Ok(name) = axum::http::HeaderName::from_bytes(k.as_bytes()) {
                if let Ok(value) = HeaderValue::from_str(s) {
                    headers.insert(name, value);
                }
            }
        }
    }
    headers
}

async fn health_get() -> Response {
    let mut resp = Json(health_version::health_body()).into_response();
    resp.headers_mut()
        .extend(cors_headers(&health_version::cors_headers()));
    resp
}

async fn health_options() -> Response {
    let status =
        StatusCode::from_u16(health_version::options_status()).unwrap_or(StatusCode::NO_CONTENT);
    let mut resp = status.into_response();
    resp.headers_mut()
        .extend(cors_headers(&health_version::cors_headers()));
    resp
}

/// Convert a `{status, headers}` Value (as returned by the v1 OPTIONS
/// cores) into an empty-body response. Status defaults to 200.
fn value_to_response(v: &Value) -> Response {
    let status = v
        .get("status")
        .and_then(Value::as_u64)
        .and_then(|n| StatusCode::from_u16(n as u16).ok())
        .unwrap_or(StatusCode::OK);
    let mut resp = status.into_response();
    if let Some(headers) = v.get("headers").and_then(Value::as_object) {
        resp.headers_mut().extend(cors_headers(headers));
    }
    resp
}

/// Build a v1 OPTIONS response. The `options_*` cores currently have no
/// Rust implementation, so on `Err` fall back to the CORS-header cores
/// ported from the original JS route files (200, empty body) — matching
/// `js/9router/src/app/api/v1/api/chat/route.js` etc.
async fn v1_options<F>(f: F, fallback_headers: Value) -> Response
where
    F: std::future::Future<Output = Result<Value, String>>,
{
    match f.await {
        Ok(v) => value_to_response(&v),
        Err(_) => {
            let mut resp = StatusCode::OK.into_response();
            if let Some(headers) = fallback_headers.as_object() {
                resp.headers_mut().extend(cors_headers(headers));
            }
            resp
        }
    }
}

// GET /api/tags — crate handler serves static ollamaModels config
// (js/9router/src/app/api/tags/route.js + open-sse/config/ollamaModels.js).
async fn tags_get() -> Response {
    let v = tags::get().await.unwrap_or_else(|_| json!({}));
    let mut resp = Json(
        v.get("body")
            .cloned()
            .unwrap_or_else(|| json!({"models": []})),
    )
    .into_response();
    resp.headers_mut()
        .extend(cors_headers(&tags::get_headers()));
    resp
}

// GET /api/version — misc_routes::version_get (workspace product
// version vs this product's GitHub-release update feed, cached:
// success 1h, failure 5m — audit R2; oracle response shape). Not
// the oracle npm lookup: that compares against a different
// product's version line.

async fn version_get() -> Response {
    misc_routes::version_get().await
}

// GET/PATCH /api/settings — backed by the SQLite settings store
// (shared state). Mirrors the JS route: secrets are stripped from
// responses (`password`, `oidcClientSecret`), `oidcConfigured` and
// `hasPassword` are derived, and PATCH refuses mass-assignment of
// protected keys. Password rotation (`newPassword`) verifies current
// password (or default-123456 bootstrap) then stores a bcrypt hash.
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<openproxy_db::sqlite_store::SqliteStore>,
    pub data_dir: Option<std::path::PathBuf>,
}

impl AppState {
    pub fn data_dir_or_default(&self) -> std::path::PathBuf {
        if let Some(d) = &self.data_dir {
            return d.clone();
        }
        if let Ok(v) = std::env::var("DATA_DIR") {
            if !v.trim().is_empty() {
                return std::path::PathBuf::from(v);
            }
        }
        // Windows usually has no HOME; `std::env::home_dir` falls
        // back to USERPROFILE there (settings-crate pattern).
        if let Some(home) = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(std::env::home_dir)
        {
            let openproxy = home.join(".openproxy");
            if openproxy.exists() {
                return openproxy;
            }
            let nine_router = home.join(".9router"); // oracle default dir name
            if nine_router.exists() {
                return nine_router;
            }
            return openproxy;
        }
        std::path::PathBuf::from(".openproxy")
    }
}

/// Builder for the hot upstream streaming clients (shared chat/
/// media dispatch here, MITM forwarder in `missing_api_routes`).
///
/// Socket tuning (round 34 audit, see `crate::serve` module docs):
/// - `tcp_nodelay(true)` is reqwest's own default; set explicitly
///   so a future default change cannot reintroduce the Nagle/
///   delayed-ACK stall on the small writes of a streamed request/
///   response exchange. Every other reqwest/wreq builder in the
///   workspace inherits the same default-on behaviour (verified
///   against reqwest 0.12 / wreq 0.16 sources), so they need no
///   per-site opt-in.
/// - `tcp_keepalive(60s)`: reqwest leaves `SO_KEEPALIVE` unset by
///   default. These clients hold streams for up to 120–600 s and
///   pool idle connections for reqwest's default 90 s; a provider
///   that goes silent mid-stream (long reasoning) or a NAT/LB
///   mapping that expires under a pooled connection otherwise
///   surfaces only as a hung stream or a failed first write on
///   reuse. A 60 s idle probe sits under both the 90 s pool-idle
///   expiry and typical 60–120 s NAT idle windows, at the cost of
///   one probe segment per idle minute. One-shot clients (token
///   exchange, model lists, health probes) deliberately keep the
///   unset default: their connections never idle that long.
pub(crate) fn upstream_client_builder(timeout_secs: u64) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .tcp_nodelay(true)
        .tcp_keepalive(std::time::Duration::from_secs(60))
}

/// Process-shared upstream HTTP client for a timeout budget.
///
/// Chat/media dispatch used to build a fresh `reqwest::Client` per
/// attempt: that rebuilds the TLS/resolver config and, worse, throws
/// away the connection pool, so every proxied request paid a new
/// TCP (+TLS, for real upstreams) handshake to the provider.
/// `Client` is an `Arc` handle — cloning the shared one is cheap and
/// all clones share one pool. Config is the per-attempt builders'
/// timeout plus the socket tuning in [`upstream_client_builder`]
/// (proxy env is read once at first use instead of per request).
/// A build failure is cached and returned as the same error string
/// the per-attempt build produced, so callers keep their existing
/// 500 handling. Unknown budgets build fresh (no caller currently
/// passes one).
pub(crate) fn shared_http_client(timeout_secs: u64) -> Result<reqwest::Client, String> {
    use std::sync::OnceLock;
    type Slot = OnceLock<Result<reqwest::Client, String>>;
    static C120: Slot = OnceLock::new();
    static C180: Slot = OnceLock::new();
    static C300: Slot = OnceLock::new();
    let slot = match timeout_secs {
        120 => &C120,
        180 => &C180,
        300 => &C300,
        _ => {
            return upstream_client_builder(timeout_secs)
                .build()
                .map_err(|e| e.to_string());
        }
    };
    slot.get_or_init(|| {
        upstream_client_builder(timeout_secs)
            .build()
            .map_err(|e| e.to_string())
    })
    .clone()
}

// ---------------------------------------------------------------------------
// Browser pool: process-global pooled CDP sessions
// (`openproxy_providers::browser_pool::CdpBrowserPool`) for the web
// executors. `AppState` has many constructors, so the pool lives in a
// `OnceLock` instead of a new required field; every router/state in
// the process shares the one pool (sessions are keyed
// `provider:account`, never shared across accounts).
//
// Config is read once, at first use, from the environment:
// - `OPENPROXY_BROWSER_BIN` / `CHROME_PATH`: explicit browser binary.
//   When set it is authoritative — a nonexistent path yields honest
//   `BrowserError::Unavailable` on acquire instead of silently
//   falling back to some other installed browser.
// - `OPENPROXY_BROWSER_POOL_MAX_SESSIONS`: live-session cap (default 4).
// - `OPENPROXY_BROWSER_PROFILE_ROOT`: persistent per-key profile root
//   (default: temp profiles deleted with the session).
// - `OPENPROXY_BROWSER_HEADLESS=0` launches headed (default headless;
//   web-login capture runs on a pooled lease when the pool can serve
//   it — see `web_login_routes` for the headed-interactive fallback).
// ---------------------------------------------------------------------------

/// Lease returned by [`acquire_browser_session`]; the session returns
/// to the pool on drop unless `discard()` was called.
pub type BrowserSessionLease = openproxy_providers::browser_pool::BrowserLease<
    openproxy_providers::browser_pool::CdpBrowserSession,
    Box<
        dyn Fn(
                &str,
            ) -> Result<
                openproxy_providers::browser_pool::CdpBrowserSession,
                openproxy_providers::browser_pool::BrowserError,
            > + Send
            + Sync,
    >,
>;

/// Pool config from the process environment (see section docs).
/// Split from [`browser_pool`] so tests can build a fresh pool with
/// an env-pointed-at-nothing binary without touching the singleton.
pub fn browser_pool_config_from_env() -> openproxy_providers::browser_pool::BrowserPoolConfig {
    use openproxy_providers::browser_pool::BrowserPoolConfig;
    let mut config = BrowserPoolConfig::default();
    for var in ["OPENPROXY_BROWSER_BIN", "CHROME_PATH"] {
        if let Ok(v) = std::env::var(var) {
            if !v.trim().is_empty() {
                config.browser_bin = Some(PathBuf::from(v.trim()));
                break;
            }
        }
    }
    if let Ok(v) = std::env::var("OPENPROXY_BROWSER_POOL_MAX_SESSIONS") {
        if let Ok(n) = v.trim().parse::<usize>() {
            if n > 0 {
                config.max_sessions = n;
            }
        }
    }
    if let Ok(v) = std::env::var("OPENPROXY_BROWSER_PROFILE_ROOT") {
        if !v.trim().is_empty() {
            config.profile_root = Some(PathBuf::from(v.trim()));
        }
    }
    if let Ok(v) = std::env::var("OPENPROXY_BROWSER_HEADLESS") {
        config.headless = !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off"
        );
    }
    config
}

/// The process-global browser pool (created lazily on first use;
/// no browser process is spawned until the first acquire).
pub fn browser_pool() -> Arc<openproxy_providers::browser_pool::CdpBrowserPool> {
    static POOL: std::sync::OnceLock<Arc<openproxy_providers::browser_pool::CdpBrowserPool>> =
        std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        openproxy_providers::browser_pool::CdpBrowserPool::new_cdp(browser_pool_config_from_env())
    })
    .clone()
}

/// Acquire a pooled CDP session for one provider account (web
/// executors: chatgpt-web / deepseek-web / grok-web / …). Drive CDP
/// via `lease.session().ws_url` / `.cdp_http_url`; call
/// `lease.discard()` after a crashed-page error. When no browser
/// binary exists this is an honest
/// `BrowserError::Unavailable` — never a fabricated session.
pub fn acquire_browser_session(
    provider: &str,
    account_id: &str,
) -> Result<BrowserSessionLease, openproxy_providers::browser_pool::BrowserError> {
    browser_pool().acquire(&openproxy_providers::browser_pool::browser_pool_key(
        provider, account_id,
    ))
}

/// Whether a browser binary is discoverable under the pool config
/// (explicit env binary is authoritative, as on acquire).
pub fn browser_pool_available() -> bool {
    let config = browser_pool_config_from_env();
    openproxy_providers::browser_pool::discover_browser_binary(config.browser_bin.as_deref())
        .is_some()
}

/// Pool stats as an additive JSON object for status responses
/// (`browserPool` field; oracle responses have no such field and
/// the UI ignores unknown keys).
pub(crate) fn browser_pool_stats_json() -> Value {
    let pool = browser_pool();
    let stats = pool.stats();
    json!({
        "total": stats.total,
        "idle": stats.idle,
        "launched": stats.launched,
        "reused": stats.reused,
        "evicted": stats.evicted,
        "maxSessions": pool.config().max_sessions,
    })
}

/// Shut the global pool down (idle sessions killed now, leased ones
/// on release). Called by `main.rs` on serve exit / ctrl-c.
pub fn shutdown_browser_pool() {
    browser_pool().shutdown();
}

// ---------------------------------------------------------------------------
// Account-lock selection: wiring for
// `openproxy_gateway::account_selection` over the `accountLocks`
// table merged with legacy `modelLock_*` connection fields.
// Oracle: `getProviderCredentials` / `markAccountUnavailable` /
// `clearAccountError` +
// `checkFallbackError` (`open-sse/services/accountFallback.js`,
// ported in `openproxy_usage::account`).
// ---------------------------------------------------------------------------

pub(crate) fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// All active accounts for `provider`/`model` are locked until
/// `retry_after_ms` (oracle `allRateLimited` result, auth.js:132-138).
#[derive(Clone, Debug)]
pub(crate) struct AllAccountsLocked {
    pub provider: String,
    pub model: String,
    pub retry_after_ms: i64,
    pub last_error: Option<String>,
    /// Oracle `credentials.lastErrorCode` (auth.js:136): the first
    /// locked connection's `errorCode`, used as the exhausted
    /// status by non-chat handlers (embeddings.js:109 et al.).
    pub last_error_code: Option<u16>,
}

impl AllAccountsLocked {
    /// Oracle message: `[provider/model] <lastError|Unavailable>
    /// (reset after …)` (chat.js:284-289 + error.js:110-124).
    fn message(&self, now_ms: i64) -> String {
        let human = openproxy_usage::account::format_retry_after(
            Some(&openproxy_usage::account::Timestamp::EpochMs(
                self.retry_after_ms as f64,
            )),
            now_ms as f64,
        );
        // Search/fetch lock keys are capability-scoped
        // (`websearch:{provider}` / `webfetch:{provider}`); the
        // oracle message is `[providerId] …` there
        // (search.js:189, fetch.js:180), `[provider/model] …`
        // elsewhere (chat.js:288).
        if self.model.starts_with("websearch:") || self.model.starts_with("webfetch:") {
            format!(
                "[{}] {} ({human})",
                self.provider,
                self.last_error.as_deref().unwrap_or("Unavailable")
            )
        } else {
            format!(
                "[{}/{}] {} ({human})",
                self.provider,
                self.model,
                self.last_error.as_deref().unwrap_or("Unavailable")
            )
        }
    }

    /// Chat passes 503
    /// (chat.js:286); embeddings/images/audio/search/fetch pass
    /// `lastStatus || lastErrorCode || 503` (embeddings.js:109).
    pub(crate) fn into_response_with_status(self, status: StatusCode, cors: Value) -> Response {
        let now_ms = now_epoch_ms();
        let retry_after_sec = ((self.retry_after_ms - now_ms) as f64 / 1000.0)
            .ceil()
            .max(1.0) as i64;
        let mut resp = (
            status,
            Json(json!({"error": {"message": self.message(now_ms)}})),
        )
            .into_response();
        if let Ok(v) = HeaderValue::from_str(&retry_after_sec.to_string()) {
            resp.headers_mut().insert("retry-after", v);
        }
        if let Some(map) = cors.as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        resp
    }
}

/// Target-resolution error: a plain `(status, message)` (the shape
/// existing callers such as `misc2_routes` already consume) or the
/// oracle all-accounts-locked result, which needs its own body
/// shape + `retry-after` header.
pub(crate) enum TargetError {
    Plain(StatusCode, String),
    AllLocked(AllAccountsLocked),
}

impl TargetError {
    fn into_tuple(self) -> (StatusCode, String) {
        match self {
            TargetError::Plain(status, message) => (status, message),
            TargetError::AllLocked(locked) => (
                StatusCode::SERVICE_UNAVAILABLE,
                locked.message(now_epoch_ms()),
            ),
        }
    }
}

impl From<(StatusCode, String)> for TargetError {
    fn from((status, message): (StatusCode, String)) -> Self {
        TargetError::Plain(status, message)
    }
}

/// Pick the first active, unlocked connection for `provider`/`model`
/// (priority order from the store, oracle fill-first), filtering
/// table + legacy locks via `account_selection`. No active
/// connection at all keeps the existing 400; active-but-all-locked
/// is the oracle 503 all-rate-limited result.
pub(crate) fn select_active_connection(
    store: &openproxy_db::sqlite_store::SqliteStore,
    provider: &str,
    model: Option<&str>,
) -> Result<Value, TargetError> {
    select_active_connection_excluding(store, provider, model, &[])
}

/// [`select_active_connection`] additionally excluding connection
/// ids already tried in this request (oracle chat.js
/// `excludeConnectionIds` account-rotation loop). Excluded accounts
/// are never re-picked, even if their cooldown already elapsed or
/// marking failed; when every active account is locked or excluded
/// the result is the all-locked 503 (retry-after from the earliest
/// governing lock) whenever any governing lock exists.
pub(crate) fn select_active_connection_excluding(
    store: &openproxy_db::sqlite_store::SqliteStore,
    provider: &str,
    model: Option<&str>,
    exclude_ids: &[String],
) -> Result<Value, TargetError> {
    let connections = store
        .get_connections_by_provider(provider)
        .map_err(|e| TargetError::Plain(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let active: Vec<Value> = connections
        .into_iter()
        .filter(|c| c.get("isActive").and_then(Value::as_bool).unwrap_or(true))
        .collect();
    if active.is_empty() {
        return Err(TargetError::Plain(
            StatusCode::BAD_REQUEST,
            format!("No active connection configured for provider \"{provider}\""),
        ));
    }
    let locks = store
        .list_account_locks(Some(provider))
        .map_err(|e| TargetError::Plain(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let now_ms = now_epoch_ms();
    let merged = openproxy_gateway::account_selection::merged_locks(&active, &locks);
    let available = active.iter().find(|conn| {
        let Some(id) = conn.get("id").and_then(Value::as_str) else {
            return false;
        };
        !exclude_ids.iter().any(|excluded| excluded == id)
            && openproxy_db::account_locks::governing_lock(&merged, id, model, now_ms).is_none()
    });
    if let Some(conn) = available {
        return Ok(conn.clone());
    }
    // Earliest governing unlock among active accounts (excluded
    // ones included: they were just marked, so their cooldown is
    // the honest retry-after when rotation is exhausted).
    let retry_after_ms = active
        .iter()
        .filter_map(|conn| conn.get("id").and_then(Value::as_str))
        .filter_map(|id| openproxy_db::account_locks::governing_lock(&merged, id, model, now_ms))
        .map(|lock| lock.locked_until_ms)
        .min();
    match retry_after_ms {
        Some(retry_after_ms) => Err(TargetError::AllLocked(AllAccountsLocked {
            provider: provider.to_string(),
            model: model.unwrap_or("__all").to_string(),
            retry_after_ms,
            // Oracle: `lastError` of the first locked connection.
            last_error: active
                .first()
                .and_then(|c| c.get("lastError"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            last_error_code: active
                .first()
                .and_then(|c| c.get("errorCode"))
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| (100..600).contains(n)),
        })),
        // Filtered out for a non-lock reason (e.g. a legacy record
        // with no `id`): keep the pre-lock behavior rather than
        // inventing a cooldown — but never re-pick an excluded
        // account during rotation.
        None if exclude_ids.is_empty() => Ok(active.into_iter().next().expect("active non-empty")),
        None => Err(TargetError::Plain(
            StatusCode::SERVICE_UNAVAILABLE,
            "All accounts unavailable".to_string(),
        )),
    }
}

/// Record an upstream outcome for the connection that served a
/// request. Returns the oracle `shouldFallback` verdict (chat.js
/// account-rotation loop): `true` only for an account-fault failure
/// that was just marked unavailable, so the caller may retry the
/// next account; success and request-scoped failures return `false`.
///
/// Success follows oracle `clearAccountError` (auth.js:306-345)
/// exactly: clear only the governing locks — `modelLock_<model>`
/// plus the account-level `modelLock___all` when a model succeeded
/// (with no model, only expired locks) — lazy-clean expired locks,
/// retain other models' active locks, and reset the error state
/// (`testStatus`/`lastError`/`errorCode`/`lastErrorAt`/
/// `backoffLevel`) only when no active lock remains. The
/// `accountLocks` table and the legacy `modelLock_*` mirror are
/// cleared in lockstep so merged selection cannot re-lock from a
/// stale field.
///
/// An account-fault failure (`checkFallbackError.shouldFallback`)
/// persists a cooldown lock (table + legacy mirror, oracle
/// `markAccountUnavailable`). Request-scoped 4xx verdicts do not
/// lock. Best-effort: lock bookkeeping never fails the request.
pub(crate) fn record_account_outcome_for(
    store: &openproxy_db::sqlite_store::SqliteStore,
    provider: &str,
    model: Option<&str>,
    connection: Option<&Value>,
    status: u16,
    error_text: &str,
) -> bool {
    let Some(connection) = connection else {
        return false;
    };
    let Some(conn_id) = connection
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && *id != "noauth")
    else {
        return false;
    };
    let now_ms = now_epoch_ms();
    if (200..300).contains(&status) {
        // Fresh read — the snapshot may predate a concurrent mark.
        let fresh = store
            .get_provider_connection_by_id(conn_id)
            .ok()
            .flatten()
            .unwrap_or_else(|| connection.clone());
        let table_locks = store.account_locks_for(conn_id).unwrap_or_default();
        let legacy_locks =
            openproxy_db::account_locks::legacy_locks_from_connection(&fresh, now_ms);
        // Models whose locks clear (oracle keysToClear): the
        // succeeded model + account-level lock, plus any expired.
        let mut clear_models: Vec<String> = Vec::new();
        if let Some(model) = model.filter(|m| !m.is_empty()) {
            clear_models.push(model.to_string());
            clear_models.push(openproxy_db::account_locks::ACCOUNT_LOCK_ALL.to_string());
        }
        for lock in table_locks.iter().chain(legacy_locks.iter()) {
            if lock.locked_until_ms <= now_ms && !clear_models.contains(&lock.model) {
                clear_models.push(lock.model.clone());
            }
        }
        // Active locks that survive the clear (other models).
        let remaining_active = table_locks
            .iter()
            .chain(legacy_locks.iter())
            .any(|lock| lock.locked_until_ms > now_ms && !clear_models.contains(&lock.model));
        let mut cleared = 0usize;
        for clear_model in &clear_models {
            // Skip the DELETE when no table row exists for this
            // model (the common success path: no locks at all).
            // Deleting an absent row is a semantic no-op returning
            // 0, but still costs a write transaction on the
            // store's single connection mutex — two of them per
            // successful chat measurably queue concurrent chats
            // (round 22 load test). Legacy-only locks have no
            // table row; their mirror fields are patched below.
            if table_locks.iter().any(|lock| &lock.model == clear_model) {
                cleared += store
                    .clear_account_lock(conn_id, Some(clear_model))
                    .unwrap_or(0);
            }
        }
        // Legacy mirror fields for the cleared models.
        let mut patch = serde_json::Map::new();
        if let Some(obj) = fresh.as_object() {
            for (key, value) in obj {
                if value.is_null() {
                    continue;
                }
                let clear = match key.strip_prefix("modelLock_") {
                    // Empty suffix is the account-level lock.
                    Some(suffix) => {
                        let lock_model = if suffix.is_empty() {
                            openproxy_db::account_locks::ACCOUNT_LOCK_ALL
                        } else {
                            suffix
                        };
                        clear_models.iter().any(|m| m == lock_model)
                    }
                    // Account-level mirrors of `modelLock___all`.
                    None => {
                        matches!(key.as_str(), "rateLimitedUntil" | "unavailableUntil")
                            && clear_models
                                .iter()
                                .any(|m| m == openproxy_db::account_locks::ACCOUNT_LOCK_ALL)
                    }
                };
                if clear {
                    patch.insert(key.clone(), Value::Null);
                }
            }
        }
        let has_error_state = fresh.get("testStatus").and_then(Value::as_str)
            == Some("unavailable")
            || fresh
                .get("lastError")
                .is_some_and(|v| !v.is_null() && v.as_str() != Some(""));
        // Oracle: reset error state only if no active locks remain;
        // with locks retained, only the cleared keys are written.
        if !remaining_active && (cleared > 0 || !patch.is_empty() || has_error_state) {
            patch.insert("testStatus".into(), json!("active"));
            patch.insert("lastError".into(), Value::Null);
            patch.insert("errorCode".into(), Value::Null);
            patch.insert("lastErrorAt".into(), Value::Null);
            patch.insert("backoffLevel".into(), json!(0));
        }
        if !patch.is_empty() {
            let _ = store.update_provider_connection(conn_id, &Value::Object(patch));
        }
        return false;
    }
    // Current backoff: connection field (oracle), raised by any
    // table lock row that carries a higher level.
    let mut backoff_level = connection
        .get("backoffLevel")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if let Ok(rows) = store.account_locks_for(conn_id) {
        for row in rows {
            backoff_level = backoff_level.max(row.backoff_level as f64);
        }
    }
    let decision = openproxy_usage::account::check_fallback_error(
        status as f64,
        error_text,
        backoff_level,
        Some(provider),
    );
    if !decision.should_fallback {
        return false;
    }
    let cooldown_ms = decision.cooldown_ms.max(0.0) as i64;
    let new_backoff_level = decision.new_backoff_level.unwrap_or(backoff_level) as i64;
    let reason: String = if error_text.is_empty() {
        format!("Upstream error: {status}")
    } else {
        error_text.chars().take(200).collect()
    };
    let _ = openproxy_gateway::account_selection::mark_account_failure(
        store,
        conn_id,
        provider,
        model,
        cooldown_ms,
        new_backoff_level,
        Some(&reason),
        now_ms,
    );
    // Legacy mirror (oracle `markAccountUnavailable` update) so
    // readers that still scan connection JSON see the same lock.
    let lock_key = format!(
        "modelLock_{}",
        model.filter(|m| !m.is_empty()).unwrap_or("__all")
    );
    let patch = json!({
        lock_key: iso_now_ms(now_ms + cooldown_ms),
        "testStatus": "unavailable",
        "lastError": reason,
        "errorCode": status,
        "lastErrorAt": iso_now_ms(now_ms),
        "backoffLevel": new_backoff_level,
    });
    let _ = store.update_provider_connection(conn_id, &patch);
    true
}

/// [`record_account_outcome_for`] for a resolved chat target;
/// returns the `shouldFallback` verdict for account rotation.
pub(crate) fn record_account_outcome(
    store: &openproxy_db::sqlite_store::SqliteStore,
    target: &ResolvedChatTarget,
    status: u16,
    error_text: &str,
) -> bool {
    record_account_outcome_for(
        store,
        &target.provider,
        Some(&target.model),
        target.connection.as_ref(),
        status,
        error_text,
    )
}

fn settings_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    h
}

fn safe_settings(full: &Value) -> Value {
    let mut obj = match full.as_object() {
        Some(o) => o.clone(),
        None => serde_json::Map::new(),
    };
    let password = obj.remove("password");
    // Session epoch is server-managed (password rotation); never
    // expose it to the dashboard settings payload.
    obj.remove("tokenEpoch");
    let oidc_secret = obj.remove("oidcClientSecret");
    let truthy_str = |v: Option<&Value>| v.and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let oidc_configured = truthy_str(obj.get("oidcIssuerUrl"))
        && truthy_str(obj.get("oidcClientId"))
        && truthy_str(oidc_secret.as_ref());
    obj.insert("oidcConfigured".into(), Value::Bool(oidc_configured));
    obj.insert(
        "hasPassword".into(),
        Value::Bool(
            password
                .as_ref()
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty()),
        ),
    );
    Value::Object(obj)
}

/// `safe_settings` plus the concrete on-disk location the profile
/// page displays. Without these fields the UI fell back to a
/// hardcoded `~/.openproxy/openproxy.sqlite`, which is wrong for
/// any `--data-dir` deployment (and names a file that never
/// exists; the real DB is `openproxy.db`).
fn safe_settings_with_paths(state: &AppState, full: &Value) -> Value {
    let mut value = safe_settings(full);
    if let Some(obj) = value.as_object_mut() {
        let data_dir = state.data_dir_or_default();
        obj.insert(
            "dataDir".into(),
            Value::String(data_dir.display().to_string()),
        );
        obj.insert(
            "databasePath".into(),
            Value::String(data_dir.join("openproxy.db").display().to_string()),
        );
    }
    value
}

async fn settings_get(axum::extract::State(state): axum::extract::State<AppState>) -> Response {
    match state.store.get_settings() {
        Ok(full) => {
            let mut resp = Json(safe_settings_with_paths(&state, &full)).into_response();
            resp.headers_mut().extend(settings_headers());
            resp
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
}

async fn settings_patch(
    axum::extract::State(state): axum::extract::State<AppState>,
    Json(mut body): Json<Value>,
) -> Response {
    let Some(obj) = body.as_object_mut() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "JSON object body required"})),
        )
            .into_response();
    };
    // Password rotation (`newPassword`): mirrors the JS settings route —
    // verify current password against the stored bcrypt hash (or the
    // default-123456 allowance on first set), then hash cost 10.
    if obj
        .get("newPassword")
        .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
    {
        let new_password = obj
            .get("newPassword")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let current = state.store.get_settings().unwrap_or(Value::Null);
        let current_hash = current
            .get("password")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !current_hash.is_empty() {
            let Some(cur) = obj
                .get("currentPassword")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "Current password required"})),
                )
                    .into_response();
            };
            if !openproxy_auth::password::verify_password(cur, &current_hash) {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": "Invalid current password"})),
                )
                    .into_response();
            }
        } else if let Some(cur) = obj.get("currentPassword").and_then(Value::as_str) {
            if !cur.is_empty() && cur != "123456" {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"error": "Invalid current password"})),
                )
                    .into_response();
            }
        }
        match openproxy_auth::password::hash_password(&new_password) {
            Ok(hash) => {
                obj.insert("password".into(), Value::String(hash));
                // Rotating an already-set password invalidates every
                // previously minted dashboard session (epoch bump in
                // the same settings update as the new hash). First
                // set does not bump: epoch 0 keeps pre-epoch tokens
                // valid until a real rotation.
                if !current_hash.is_empty() {
                    obj.insert(
                        "tokenEpoch".into(),
                        json!(auth_extra_routes::current_token_epoch(&current) + 1),
                    );
                } else {
                    obj.remove("tokenEpoch");
                }
            }
            Err(e) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e})))
                    .into_response();
            }
        }
        obj.remove("newPassword");
        obj.remove("currentPassword");
    } else {
        // Direct `password` writes are mass-assignment (CWE-915): the JS
        // route deletes protected keys before handling, and only the
        // `newPassword` flow above may set the hash.
        obj.remove("password");
        obj.remove("newPassword");
        obj.remove("currentPassword");
        // `tokenEpoch` is server-managed: a client-supplied value
        // must never roll the epoch back and resurrect old sessions.
        obj.remove("tokenEpoch");
    }
    obj.remove("mitmSudoEncrypted");
    // Server-derived display fields (see safe_settings_with_paths);
    // never persist a client-supplied copy.
    obj.remove("databasePath");
    obj.remove("dataDir");
    if obj
        .get("oidcClientSecret")
        .is_some_and(|v| v.is_null() || v.as_str() == Some(""))
    {
        obj.remove("oidcClientSecret");
    }
    match state.store.update_settings(&body) {
        Ok(full) => {
            let mut resp = Json(safe_settings_with_paths(&state, &full)).into_response();
            resp.headers_mut().extend(settings_headers());
            resp
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
}

/// GET /api/init — mirrors `js/9router/src/app/api/init/route.js`:
/// plain-text `Initialized`.
async fn init_get() -> Response {
    "Initialized".into_response()
}

/// GET /api/settings/require-login — public (pre-login) route, so the
/// payload is deliberately trimmed vs the oracle
/// `js/9router/src/app/api/settings/require-login/route.js`: only
/// `requireLogin` + `tunnelDashboardAccess`, never the tunnel /
/// tailscale URLs (public-routes audit R1; no web client consumed
/// them from this route, and the authenticated `/api/tunnel/status`
/// still exposes them to the dashboard). On store error the JS catch
/// returns `{requireLogin:true}` with 200.
async fn settings_require_login_get(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> Response {
    match state.store.get_settings() {
        Ok(settings) => Json(json!({
            "requireLogin": settings.get("requireLogin") != Some(&Value::Bool(false)),
            "tunnelDashboardAccess": settings.get("tunnelDashboardAccess") != Some(&Value::Bool(false)),
        }))
        .into_response(),
        Err(_) => Json(json!({"requireLogin": true})).into_response(),
    }
}
// POST /api/locale — mirrors js/9router/src/app/api/locale/route.js:
// validate against the supported-locale table, normalize, and set the
// `locale` cookie the dashboard i18n runtime reads via document.cookie
// (so it must NOT be HttpOnly).
async fn locale_post(Json(body): Json<Value>) -> Response {
    let locale = body.get("locale").and_then(Value::as_str).unwrap_or("");
    if !openproxy_http_api::i18n::is_supported_locale(locale) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Invalid locale"})),
        )
            .into_response();
    }
    let normalized = openproxy_http_api::i18n::normalize_locale(locale).to_string();
    let mut resp = Json(json!({"success": true, "locale": normalized})).into_response();
    if let Ok(value) = HeaderValue::from_str(&format!(
        "locale={normalized}; Path=/; Max-Age=31536000; SameSite=Lax"
    )) {
        resp.headers_mut()
            .insert(axum::http::header::SET_COOKIE, value);
    }
    resp
}

// GET/POST /api/keys, GET/PUT/DELETE /api/keys/{id} — SQLite-backed.
// Mirrors js/9router/src/app/api/keys/route.js and keys/[id]/route.js:
// name validation via the http-api pure core, machineId always
// server-side, validateKeyAccessInput for PUT access.
async fn keys_get(axum::extract::State(state): axum::extract::State<AppState>) -> Response {
    match state.store.get_api_keys() {
        Ok(list) => Json(json!({"keys": list})).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to fetch keys"})),
        )
            .into_response(),
    }
}

async fn keys_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let checked = keys::validate_create_key_name(&body);
    if let Some(err) = checked.get("error") {
        return (StatusCode::BAD_REQUEST, Json(err.clone())).into_response();
    }
    let name = checked.get("name").cloned().unwrap_or(Value::Null);
    let machine_id = openproxy_db::sqlite_store::consistent_machine_id();
    let key = openproxy_db::sqlite_store::generate_api_key_with_machine(&machine_id);
    let id = openproxy_db::sqlite_store::new_uuid_v4();
    let now = openproxy_db::sqlite_store::now_iso_ms();
    match state
        .store
        .create_api_key(&name, &machine_id, &key, &id, &now, 0, "[]")
    {
        Ok(created) => {
            (StatusCode::CREATED, Json(keys::shape_created_key(&created))).into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to create key"})),
        )
            .into_response(),
    }
}

async fn key_get(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    match state.store.get_api_key_by_id(&id) {
        Ok(Some(key)) => Json(json!({"key": key})).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Key not found"})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to fetch key"})),
        )
            .into_response(),
    }
}

async fn key_put(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let existing = match state.store.get_api_key_by_id(&id) {
        Ok(Some(k)) => k,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "Key not found"})),
            )
                .into_response();
        }
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "Failed to update key"})),
            )
                .into_response();
        }
    };
    let _ = &existing;
    let mut is_active: Option<i64> = None;
    let mut restricted: Option<i64> = None;
    let mut allow: Option<String> = None;
    if let Some(v) = body.get("isActive") {
        if !v.is_null() {
            // Stored verbatim by the JS repo; read back as `=== 1`.
            is_active = Some(if v.as_bool() == Some(true) || v.as_i64() == Some(1) {
                1
            } else {
                0
            });
        }
    }
    if let Some(access) = body.get("access") {
        if !access.is_null() {
            let checked =
                match openproxy_core::shared_utils::validate_key_access_input(access.clone()) {
                    Ok(c) => c,
                    Err(_) => {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"error": "Failed to update key"})),
                        )
                            .into_response();
                    }
                };
            if checked.get("ok") != Some(&Value::Bool(true)) {
                let err = checked
                    .get("error")
                    .cloned()
                    .unwrap_or_else(|| json!("Invalid key access"));
                return (StatusCode::BAD_REQUEST, Json(json!({"error": err}))).into_response();
            }
            let value = checked.get("value").cloned().unwrap_or(Value::Null);
            let cols = match openproxy_core::shared_utils::key_access_to_columns(value) {
                Ok(c) => c,
                Err(_) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": "Failed to update key"})),
                    )
                        .into_response();
                }
            };
            restricted = cols.get("accessRestricted").and_then(Value::as_i64);
            allow = cols
                .get("accessAllow")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
    }
    match state
        .store
        .update_api_key(&id, is_active, restricted, allow)
    {
        Ok(Some(key)) => Json(json!({"key": key})).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Key not found"})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to update key"})),
        )
            .into_response(),
    }
}

async fn key_delete(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    match state.store.delete_api_key(&id) {
        Ok(true) => Json(json!({"message": "Key deleted successfully"})).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Key not found"})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to delete key"})),
        )
            .into_response(),
    }
}

// GET/POST /api/combos, GET/PUT/DELETE /api/combos/{id} — SQLite-backed.
// Mirrors js/9router/src/app/api/combos/route.js and combos/[id]/route.js
// (create returns the combo object, 201; PUT/DELETE 404 "Combo not found";
// DELETE success `{"success":true}`). Rotation reset on PUT/DELETE
// is wired below via `openproxy_http_api::search_combo::
// reset_combo_rotation_names`.
async fn combos_get(axum::extract::State(state): axum::extract::State<AppState>) -> Response {
    match state.store.get_combos() {
        Ok(list) => Json(json!({"combos": list})).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to fetch combos"})),
        )
            .into_response(),
    }
}

async fn combos_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    if let Some(err) = combos::validate_combo_name(&body) {
        return (StatusCode::BAD_REQUEST, Json(err)).into_response();
    }
    let shaped = combos::shape_create_combo(&body);
    let name = shaped
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    match state.store.get_combo_by_name(&name) {
        Ok(Some(_)) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "Combo name already exists"})),
            )
                .into_response();
        }
        Ok(None) => {}
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "Failed to create combo"})),
            )
                .into_response();
        }
    }
    let models = shaped.get("models").cloned().unwrap_or_else(|| json!([]));
    let kind = shaped
        .get("kind")
        .and_then(Value::as_str)
        .map(str::to_string);
    let id = openproxy_db::sqlite_store::new_uuid_v4();
    let now = openproxy_db::sqlite_store::now_iso_ms();
    match state
        .store
        .create_combo(&id, &name, kind.as_deref(), &models, &now)
    {
        Ok(created) => (StatusCode::CREATED, Json(created)).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to create combo"})),
        )
            .into_response(),
    }
}

async fn combo_get(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    match state.store.get_combo_by_id(&id) {
        Ok(Some(combo)) => Json(combo).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Combo not found"})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to fetch combo"})),
        )
            .into_response(),
    }
}

async fn combo_put(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Some(err) = combos::validate_update_name(&body) {
        return (StatusCode::BAD_REQUEST, Json(err)).into_response();
    }
    let current = match state.store.get_combo_by_id(&id) {
        Ok(cur) => cur,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "Failed to update combo"})),
            )
                .into_response();
        }
    };
    let name_is_new = body
        .get("name")
        .is_some_and(|n| n.as_str().is_some_and(|s| !s.is_empty()));
    if name_is_new {
        let name = body["name"].as_str().unwrap_or("");
        match state.store.get_combo_by_name(name) {
            Ok(Some(other)) => {
                if other.get("id").and_then(Value::as_str) != Some(id.as_str()) {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": "Combo name already exists"})),
                    )
                        .into_response();
                }
            }
            Ok(None) => {}
            Err(_) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": "Failed to update combo"})),
                )
                    .into_response();
            }
        }
    }
    let name = match body.get("name").and_then(Value::as_str) {
        Some(s) => s.to_string(),
        None => current
            .as_ref()
            .and_then(|c| c.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    };
    let kind = match body.get("kind") {
        Some(v) if !v.is_null() => v.as_str().map(str::to_string),
        Some(_) => None,
        None => current
            .as_ref()
            .and_then(|c| c.get("kind"))
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    let models = match body.get("models") {
        Some(v) => v.clone(),
        None => current
            .as_ref()
            .and_then(|c| c.get("models"))
            .cloned()
            .unwrap_or_else(|| json!([])),
    };
    if current.is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Combo not found"})),
        )
            .into_response();
    }
    let now = openproxy_db::sqlite_store::now_iso_ms();
    match state
        .store
        .update_combo(&id, &name, kind.as_deref(), &models, &now)
    {
        Ok(Some(combo)) => {
            // Oracle combos/[id]/route.js:53-54: reset round-robin
            // rotation for the previous name and, on rename, the new
            // name so stale rotation state is not inherited.
            let names = combos::rotation_reset_names(current.as_ref(), &combo);
            openproxy_http_api::search_combo::reset_combo_rotation_names(
                names.iter().filter_map(Value::as_str),
            );
            Json(combo).into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Combo not found"})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to update combo"})),
        )
            .into_response(),
    }
}

async fn combo_delete(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    // Previous row first: oracle route.js:74 resets rotation for
    // the deleted combo's name, which is gone after the delete.
    let prev = state.store.get_combo_by_id(&id).ok().flatten();
    match state.store.delete_combo(&id) {
        Ok(true) => {
            if let Some(name) = combos::delete_reset_name(prev.as_ref()) {
                if let Some(name) = name.as_str() {
                    openproxy_http_api::search_combo::reset_combo_rotation_names([name]);
                }
            }
            Json(json!({"success": true})).into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Combo not found"})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to delete combo"})),
        )
            .into_response(),
    }
}

pub(crate) fn iso_now_ms(ms: i64) -> String {
    let (days, rem) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    let (_, mo, d) = usage_routes::civil_from_days_pub(days);
    let y = {
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        if mo <= 2 {
            y + 1
        } else {
            y
        }
    };
    let h = rem / 3_600_000;
    let mi = (rem % 3_600_000) / 60_000;
    let sec = (rem % 60_000) / 1000;
    let ms_part = rem % 1000;
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{sec:02}.{ms_part:03}Z")
}

fn record_v1_usage(
    store: &openproxy_db::sqlite_store::SqliteStore,
    target: &ResolvedChatTarget,
    payload: &Value,
    status: StatusCode,
    endpoint: &str,
) {
    let usage = payload.get("usage");
    let num = |u: Option<&Value>, keys: &[&str]| -> f64 {
        keys.iter()
            .find_map(|k| u.and_then(|x| x.get(*k)).and_then(Value::as_f64))
            .unwrap_or(0.0)
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let detail = json!({
        "timestamp": iso_now_ms(now_ms),
        "timestampMs": now_ms,
        "provider": target.provider,
        "model": target.model,
        "connectionId": "",
        "endpoint": endpoint,
        "status": if status.is_success() { "ok" } else { "error" },
        "promptTokens": num(usage, &["prompt_tokens", "input_tokens"]),
        "completionTokens": num(usage, &["completion_tokens", "output_tokens"]),
        "cachedTokens": num(usage, &["cached_tokens", "cache_read_input_tokens"]),
        "cost": 0,
    });
    let _ = usage_routes::record_request_detail(store, &detail);
}

/// Oracle `errorResponse` envelope:
/// `{error:{message,type,code}}` via `buildErrorBody`, plus the
/// route family's CORS headers (incl. `Access-Control-Allow-Origin:
/// *`). Used by every `errorResponse()` handler family — chat /
/// messages / embeddings / images / audio / search / fetch /
/// systemone (this fn), responses, and video. `/v1/messages`
/// passes non-2xx chat responses through unreshaped, matching the
/// oracle where messages is `handleChat` (no Anthropic error
/// reshaping on this path).
pub(crate) fn v1_chat_error(status: StatusCode, message: &str) -> Response {
    let body = openproxy_core::errors::build_error_body(
        &json!(status.as_u16()),
        &json!(openproxy_core::redact::redact_secrets(message)),
    )
    .to_value();
    let mut resp = (status, Json(body)).into_response();
    if let Some(map) = v1::cors_headers_chat().as_object() {
        resp.headers_mut().extend(cors_headers(map));
    }
    resp
}

fn v1_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn v1_video_error(status: StatusCode, message: &str) -> Response {
    let body = openproxy_core::errors::build_error_body(
        &json!(status.as_u16()),
        &json!(openproxy_core::redact::redact_secrets(message)),
    )
    .to_value();
    let mut resp = (status, Json(body)).into_response();
    if let Some(map) = v1::cors_headers_videos_edits().as_object() {
        resp.headers_mut().extend(cors_headers(map));
    }
    resp
}

/// Precise 501 for a video provider whose connection/registry
/// yields no base URL (create + poll, vertex + generic arms).
fn video_missing_base_error(provider: &str) -> Response {
    v1_video_error(
        StatusCode::NOT_IMPLEMENTED,
        &format!("/v1/videos not wired for provider \"{provider}\" (missing video base URL)"),
    )
}

/// Bare CORS preflight answer for `/v1` routes whose oracle
/// handler has no OPTIONS export (embeddings, audio, images,
/// systemone, models): same header shape as the routes that do
/// (`*` origin, explicit methods, `*` allow-headers — widened
/// with `Authorization` at the edge, see
/// `observability::security_headers_middleware`). Without it a
/// cross-origin browser client got a 405 preflight and could
/// never call these routes at all.
pub(crate) async fn v1_cors_options(methods: &'static str) -> Response {
    let mut resp = StatusCode::OK.into_response();
    resp.headers_mut().extend(v1_video_cors_methods(methods));
    resp
}

fn v1_video_cors_methods(methods: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    if let Ok(v) = HeaderValue::from_str(methods) {
        headers.insert(axum::http::header::ACCESS_CONTROL_ALLOW_METHODS, v);
    }
    headers.insert(
        axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("*"),
    );
    headers
}

fn v1_video_response(
    body: axum::body::Bytes,
    status: StatusCode,
    content_type: Option<&str>,
    connection_id: Option<&str>,
    methods: &str,
) -> Response {
    let mut resp = (status, axum::body::Body::from(body)).into_response();
    if let Some(ct) = content_type {
        if let Ok(v) = HeaderValue::from_str(ct) {
            resp.headers_mut()
                .insert(axum::http::header::CONTENT_TYPE, v);
        }
    }
    if let Some(id) = connection_id.filter(|s| !s.is_empty()) {
        if let Ok(v) = HeaderValue::from_str(id) {
            resp.headers_mut().insert(
                axum::http::header::HeaderName::from_static("x-9router-connection-id"),
                v,
            );
        }
    }
    resp.headers_mut().extend(v1_video_cors_methods(methods));
    resp
}

fn urlencoding_like_video(s: &str) -> String {
    // minimal encodeURIComponent-equivalent for path segment
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn resolve_video_model_for_create(
    store: &openproxy_db::sqlite_store::SqliteStore,
    requested_model: Option<&str>,
) -> Result<(String, Option<String>), (StatusCode, String)> {
    // oracle: if no model => default xai, model null
    let Some(raw_model) = requested_model.filter(|s| !s.trim().is_empty()) else {
        return Ok(("xai".to_string(), None));
    };
    let model_str = raw_model.trim().to_string();

    // Reject combo names explicitly (oracle: modelInfo.provider falsy => "Combos are not supported...")
    // Also do alias resolution before parse like other v1 routes.
    let mut effective = model_str.clone();
    if let Ok(aliases) = store.get_model_aliases() {
        if let Ok(Some(resolved)) =
            openproxy_core::models_util::resolve_model_alias_from_map(&json!(effective), &aliases)
        {
            let p = resolved.provider.as_str().unwrap_or_default().to_string();
            let m = resolved.model.as_str().unwrap_or_default().to_string();
            if !p.is_empty() && !m.is_empty() {
                effective = format!("{p}/{m}");
            }
        }
    }
    // combo detection (no expansion for video)
    let is_combo = store.get_combo_by_name(&effective).ok().flatten().is_some() || {
        match store.get_combos() {
            Ok(combos) => openproxy_core::combo::get_combo_models_from_data_value(
                json!(effective.clone()),
                json!(combos),
            )
            .ok()
            .map(|v| !v.is_null())
            .unwrap_or(false),
            Err(_) => false,
        }
    };
    if is_combo {
        return Err((
            StatusCode::BAD_REQUEST,
            "Combos are not supported for video generation".to_string(),
        ));
    }

    let parsed = openproxy_core::models_util::parse_model(&json!(effective))
        .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
    let provider = parsed
        .provider
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    let model = parsed.model.as_str().unwrap_or_default().trim().to_string();
    if provider.is_empty() {
        // Bare model id: default to xai (oracle)
        if openproxy_media::video::video_config("xai").is_none() {
            return Err((
                StatusCode::NOT_IMPLEMENTED,
                "Provider 'xai' does not support video generation".to_string(),
            ));
        }
        return Ok(("xai".to_string(), Some(model_str)));
    }
    if openproxy_media::video::video_config(&provider).is_none() {
        // Bare model ids (no explicit provider/ prefix) fall back to default video provider.
        // If modelStr contained '/', this is explicit provider selection => error.
        if !model_str.contains('/') {
            return Ok(("xai".to_string(), Some(model_str)));
        }
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Provider '{provider}' does not support video generation"),
        ));
    }
    if model.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Model must be in provider/model format: {model_str}"),
        ));
    }
    Ok((provider, Some(model)))
}

fn resolve_video_connection(
    store: &openproxy_db::sqlite_store::SqliteStore,
    provider: &str,
    model: Option<&str>,
    preferred_connection_id: Option<&str>,
) -> Result<Value, (StatusCode, String)> {
    if let Some(id) = preferred_connection_id.filter(|s| !s.trim().is_empty()) {
        if let Ok(Some(conn)) = store.get_provider_connection_by_id(id.trim()) {
            let conn_provider = conn
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or_default();
            // Oracle pins to the preferred connection only when it is
            // available (auth.js:155-161): a locked preferred account
            // falls through to the next unlocked one.
            let locks = store.list_account_locks(Some(provider)).unwrap_or_default();
            let unlocked = !openproxy_gateway::account_selection::filter_available_connections(
                std::slice::from_ref(&conn),
                &locks,
                model,
                now_epoch_ms(),
                None,
            )
            .is_empty();
            if conn_provider == provider
                && conn
                    .get("isActive")
                    .and_then(Value::as_bool)
                    .unwrap_or(true)
                && unlocked
            {
                return Ok(conn);
            }
        }
        // fall through to provider lookup like oracle getProviderCredentials(preferredConnectionId) behavior
    }
    select_active_connection(store, provider, model).map_err(|e| match e {
        TargetError::Plain(StatusCode::BAD_REQUEST, _) => (
            StatusCode::BAD_REQUEST,
            format!("No credentials for provider: {provider}"),
        ),
        other => other.into_tuple(),
    })
}

// ---------------------------------------------------------------------------
// Generic provider dispatch (audit §4/§9 item 1-3).
//
// The provider catalog already carries everything the oracle
// `DefaultExecutor` needs (`js/9router/open-sse/executors/default.js`:
// registry `baseUrl`/`headers`/`auth`/`quirks`/`urlSuffix`/`forceStream`)
// in `crates/providers/providers.json` (129 transport providers) plus
// `service-providers.json` (41 media/search providers, exposed through
// `openproxy_providers::service_registry`). The resolver below wires
// dispatch generically from that data instead of the old 10-id
// allowlist: format `openai` proxies chat-completions, `claude` goes
// through the Anthropic translation path, `openai-responses` through
// the Responses translation path, `ollama`/`gemini`/`gemini-cli`/
// `antigravity`/`vertex`/`commandcode`/`kiro` through their request
// translators, and bespoke executors (azure, bedrock SigV4,
// cloudflare-ai account substitution, github Copilot, iflow HMAC,
// opencode session headers, mimo-free bootstrap JWT, xiaomi-tokenplan
// regions) get their executor shaping. Providers whose oracle executor
// needs a browser cookie session, IDE protobuf/ACP protocol or COSY
// signing that has no Rust transport yet return a precise 501 naming
// the blocker instead of the old blanket "not wired". (Round 7:
// gemini-web/muse-web DOM chat and cursor AgentService are wired
// through `precise_dispatch`, so no catalog chat provider remains
// precise-501.)
//
// Per-connection base-URL override seam: `providerSpecificData.baseUrl`
// on any catalog connection replaces the catalog endpoint host/base,
// with the format path derived exactly like the existing
// openai-compatible / anthropic-compatible node rules (`/v1` base ->
// `/v1/chat/completions`, `/v1/messages`, `/v1/responses`,
// `/api/chat`, `/v1beta/models/{model}:generateContent`,
// `/v1internal:generateContent`, …). This is the loopback-mock seam
// the integration tests use, and a supported custom-gateway knob.
// ---------------------------------------------------------------------------

/// Embedded transport catalog (`crates/providers/providers.json`).
fn transport_catalog() -> &'static Value {
    static CATALOG: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../../providers/providers.json"))
            .expect("providers.json is valid JSON")
    })
}

fn catalog_entry(provider: &str) -> Option<Value> {
    transport_catalog().get(provider).cloned()
}

/// How a resolved target authenticates upstream, from the catalog
/// `auth` descriptor (oracle `default.js` `applyAuth`): `combined`
/// always sends `apiKey || accessToken` under one header/scheme;
/// split descriptors send the api-key branch when an api key is
/// stored, else the OAuth branch. Schemes: `bearer` -> `Bearer {t}`,
/// `raw` -> `{t}`, anything else -> `{scheme} {t}` (e.g. `Token`,
/// `Cloud-IDE-JWT`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum V1Auth {
    None,
    Combined {
        header: String,
        scheme: String,
    },
    Split {
        api_key: (String, String),
        oauth: (String, String),
    },
    /// AWS SigV4 signed per request (bedrock / bedrock-xai / Polly).
    AwsSigV4,
}

impl V1Auth {
    fn bearer() -> Self {
        V1Auth::Combined {
            header: "Authorization".to_string(),
            scheme: "bearer".to_string(),
        }
    }

    fn apply_scheme(scheme: &str, token: &str) -> String {
        match scheme {
            "bearer" | "Bearer" => format!("Bearer {token}"),
            "raw" => token.to_string(),
            other => format!("{other} {token}"),
        }
    }

    /// Auth headers for the stored credentials. Empty tokens emit no
    /// header (oracle combined descriptors emit `Bearer undefined`;
    /// that is a JS bug, not parity worth keeping).
    fn headers(&self, api_key: &str, access_token: &str) -> Vec<(String, String)> {
        match self {
            V1Auth::None | V1Auth::AwsSigV4 => Vec::new(),
            V1Auth::Combined { header, scheme } => {
                let token = if !api_key.is_empty() {
                    api_key
                } else {
                    access_token
                };
                if token.is_empty() {
                    Vec::new()
                } else {
                    vec![(header.clone(), Self::apply_scheme(scheme, token))]
                }
            }
            V1Auth::Split { api_key: ak, oauth } => {
                if !api_key.is_empty() {
                    vec![(ak.0.clone(), Self::apply_scheme(&ak.1, api_key))]
                } else if !access_token.is_empty() {
                    vec![(oauth.0.clone(), Self::apply_scheme(&oauth.1, access_token))]
                } else {
                    Vec::new()
                }
            }
        }
    }
}

/// Parse a catalog `auth` descriptor value into [`V1Auth`], also
/// returning whether `anthropic-version` must be present.
fn parse_auth_descriptor(auth: Option<&Value>) -> Option<(V1Auth, bool)> {
    let auth = auth?;
    let anthropic_version = auth
        .get("anthropicVersion")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if auth.get("combined").and_then(Value::as_bool) == Some(true) {
        let header = auth.get("header").and_then(Value::as_str)?.to_string();
        let scheme = auth
            .get("scheme")
            .and_then(Value::as_str)
            .unwrap_or("bearer")
            .to_string();
        if header == "aws-sigv4" {
            return Some((V1Auth::AwsSigV4, anthropic_version));
        }
        return Some((V1Auth::Combined { header, scheme }, anthropic_version));
    }
    if let Some(header) = auth.get("header").and_then(Value::as_str) {
        // Bare {header, scheme} (bedrock aws-sigv4).
        let scheme = auth
            .get("scheme")
            .and_then(Value::as_str)
            .unwrap_or("raw")
            .to_string();
        if header == "aws-sigv4" {
            return Some((V1Auth::AwsSigV4, anthropic_version));
        }
        return Some((
            V1Auth::Combined {
                header: header.to_string(),
                scheme,
            },
            anthropic_version,
        ));
    }
    let branch = |key: &str| -> Option<(String, String)> {
        let b = auth.get(key)?;
        Some((
            b.get("header").and_then(Value::as_str)?.to_string(),
            b.get("scheme")
                .and_then(Value::as_str)
                .unwrap_or("bearer")
                .to_string(),
        ))
    };
    match (branch("apiKey"), branch("oauth")) {
        (Some(api_key), Some(oauth)) => Some((V1Auth::Split { api_key, oauth }, anthropic_version)),
        _ => None,
    }
}

/// Catalog `headers` object -> ordered header pairs.
fn catalog_headers(entry: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(headers) = entry.get("headers").and_then(Value::as_object) {
        for (name, value) in headers {
            if let Some(value) = value.as_str() {
                out.push((name.clone(), value.to_string()));
            }
        }
    }
    out
}

fn psd_str<'a>(psd: &'a Value, key: &str) -> Option<&'a str> {
    psd.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Derive an endpoint URL from a per-connection base-URL override:
/// a base already ending in `suffix` is kept, a `/v1` base gets the
/// suffix's tail appended, anything else gets the full suffix. This
/// mirrors the existing openai-compatible node derivation.
fn derive_override_url(base: &str, suffix: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.ends_with(suffix) {
        return base.to_string();
    }
    if let Some(root) = base.strip_suffix("/v1") {
        if let Some(tail) = suffix.strip_prefix("/v1") {
            return format!("{root}/v1{tail}");
        }
    }
    format!("{base}{suffix}")
}

/// Percent-encode one URL path segment (encodeURIComponent-ish,
/// keeping the unreserved set; `:` in Bedrock model ids encodes).
fn escape_path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Resolve `"provider/model"` (or a combo/alias) to a real call —
/// shared by the non-streaming and streaming paths so both behave
/// identically apart from transport.
#[derive(Clone, Debug)]
pub(crate) struct ResolvedChatTarget {
    pub provider: String,
    pub model: String,
    pub url: String,
    /// Stored api key, or the OAuth access token when no api key is
    /// stored (legacy field; split-auth providers use both fields).
    pub api_key: String,
    pub access_token: String,
    pub api_type: String,
    /// Wire format of the upstream endpoint: `openai`, `anthropic`,
    /// `openai-responses`, `ollama`, `gemini`, `vertex`,
    /// `gemini-cli`, `antigravity`, `commandcode`, `kiro`,
    /// `bedrock-claude`, `bedrock-openai`, `mimo-free`, or a media
    /// format (`embeddings-*`, `speech-*`, `stt-*`, `image-*`).
    native_format: String,
    /// Catalog/hook headers sent with every upstream request
    /// (auth + content-type are added at send time).
    pub headers: Vec<(String, String)>,
    pub auth: V1Auth,
    /// Catalog `forceStream`: upstream only streams; a non-streaming
    /// client request collects the SSE and synthesizes the JSON
    /// completion (oracle chatCore SSE-to-JSON handling).
    pub force_stream: bool,
    /// `providerSpecificData.baseUrl` override was used for `url`.
    pub base_override: bool,
    /// Source connection (for 401/403 refresh-retry, oracle chatCore).
    pub connection: Option<Value>,
    /// Deployment-configured provider (B3: completions/enally/modal/
    /// nlpcloud/predibase) — chat goes through
    /// `openproxy_providers::executors_deployment` plan/translate.
    pub deployment: bool,
    /// Combo entry string this target was resolved through, when
    /// the requested model is a combo (oracle `handleComboChat`
    /// member identity; request-scoped failures advance past this
    /// member without rotating its other accounts).
    pub combo_member: Option<String>,
}

impl ResolvedChatTarget {
    /// Stored api key only (empty when the connection is OAuth-only).
    fn stored_api_key(&self) -> &str {
        self.connection
            .as_ref()
            .and_then(|c| c.get("apiKey"))
            .and_then(Value::as_str)
            .unwrap_or("")
    }

    /// All headers for one upstream send: catalog headers, dynamic
    /// per-provider hook headers (fresh session/signature values),
    /// auth headers, content type. `stream` adds the SSE Accept
    /// header like oracle `buildHeaders`.
    fn send_headers(&self, stream: bool) -> Vec<(String, String)> {
        let mut headers = self.headers.clone();
        headers.extend(dynamic_hook_headers(self));
        headers.extend(self.auth.headers(self.stored_api_key(), &self.access_token));
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        {
            headers.push(("Content-Type".to_string(), "application/json".to_string()));
        }
        if stream
            && !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("accept"))
        {
            headers.push(("Accept".to_string(), "text/event-stream".to_string()));
        }
        headers
    }
}

/// Per-request hook headers that must be fresh at send time (oracle
/// `HEADER_HOOKS` in `executors/default.js` + specialized executor
/// `buildHeaders`): codebuddy channel-verification UUIDs, iflow
/// HMAC signature, opencode session ids, kiro invocation id,
/// commandcode session id, codex session/account binding.
fn dynamic_hook_headers(target: &ResolvedChatTarget) -> Vec<(String, String)> {
    let uuid = || openproxy_db::sqlite_store::new_uuid_v4();
    match target.provider.as_str() {
        "codebuddy-cn" | "codebuddy-intl" => {
            let request_id = uuid();
            vec![
                ("X-Request-ID".to_string(), request_id.clone()),
                ("X-Conversation-ID".to_string(), uuid()),
                ("X-Conversation-Request-ID".to_string(), request_id.clone()),
                ("X-Conversation-Message-ID".to_string(), request_id),
            ]
        }
        "iflow" => {
            let session_id = format!("session-{}", uuid());
            let timestamp = now_epoch_ms().to_string();
            let user_agent = target
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
                .map(|(_, value)| value.clone())
                .unwrap_or_else(|| "iFlow-Cli".to_string());
            let api_key = if !target.stored_api_key().is_empty() {
                target.stored_api_key().to_string()
            } else {
                target.access_token.clone()
            };
            let signature = openproxy_providers::executors_iflow::create_iflow_signature(
                &openproxy_providers::executors_iflow::SignatureInput::new(
                    user_agent,
                    session_id.clone(),
                    timestamp.clone(),
                    api_key,
                ),
            );
            vec![
                ("session-id".to_string(), session_id),
                ("x-iflow-timestamp".to_string(), timestamp),
                ("x-iflow-signature".to_string(), signature),
            ]
        }
        "opencode" | "opencode-zen" | "opencode-go" => {
            let session = opencode_session_id();
            let mut headers = vec![
                ("x-opencode-session".to_string(), session.clone()),
                ("x-opencode-session-id".to_string(), session.clone()),
                ("x-session-affinity".to_string(), session.clone()),
                ("x-session-id".to_string(), session),
            ];
            if target.provider == "opencode" {
                headers.push(("x-opencode-client".to_string(), "cli".to_string()));
                headers.push(("x-opencode-project".to_string(), "global".to_string()));
            } else {
                headers.push(("x-opencode-client".to_string(), "desktop".to_string()));
                headers.push(("x-opencode-project".to_string(), "global".to_string()));
            }
            headers
        }
        "kiro" => vec![
            (
                "Amz-Sdk-Request".to_string(),
                "attempt=1; max=3".to_string(),
            ),
            ("Amz-Sdk-Invocation-Id".to_string(), uuid()),
        ],
        "commandcode" => vec![("x-session-id".to_string(), uuid())],
        "codex" => {
            let mut headers = vec![(
                "session_id".to_string(),
                target
                    .connection
                    .as_ref()
                    .and_then(|c| c.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("default")
                    .to_string(),
            )];
            let psd = target
                .connection
                .as_ref()
                .and_then(|c| c.get("providerSpecificData"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            if let Some(account) = psd_str(&psd, "workspaceId")
                .or_else(|| psd_str(&psd, "chatgptAccountId"))
                .or_else(|| psd_str(&psd, "accountId"))
            {
                headers.push(("ChatGPT-Account-ID".to_string(), account.to_string()));
            }
            headers
        }
        _ => Vec::new(),
    }
}

/// OpenCode session id shape `ses_` + 12 hex + 14 base62
/// (`OPENCODE_SESSION_RE` in `executors/opencode.js`).
fn opencode_session_id() -> String {
    let uuid = openproxy_db::sqlite_store::new_uuid_v4().replace('-', "");
    let hex: String = uuid.chars().take(12).collect();
    let tail: String = uuid
        .chars()
        .skip(12)
        .take(14)
        .map(|c| {
            if c.is_ascii_digit() || ('a'..='f').contains(&c) {
                c
            } else {
                'x'
            }
        })
        .collect();
    format!("ses_{hex}{tail}")
}

pub(crate) fn resolve_chat_target(
    store: &openproxy_db::sqlite_store::SqliteStore,
    requested: &str,
) -> Result<ResolvedChatTarget, (StatusCode, String)> {
    resolve_v1_target(store, requested, V1TargetKind::Chat)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum V1TargetKind {
    Chat,
    Embeddings,
    Speech,
    Transcriptions,
    Images,
}

fn resolve_v1_target(
    store: &openproxy_db::sqlite_store::SqliteStore,
    requested: &str,
    kind: V1TargetKind,
) -> Result<ResolvedChatTarget, (StatusCode, String)> {
    resolve_v1_target_detailed_excluding(store, requested, kind, &[])
        .map_err(TargetError::into_tuple)
}

fn resolve_v1_target_detailed_excluding(
    store: &openproxy_db::sqlite_store::SqliteStore,
    requested: &str,
    kind: V1TargetKind,
    exclude_ids: &[String],
) -> Result<ResolvedChatTarget, TargetError> {
    resolve_v1_target_excluding_members(store, requested, kind, exclude_ids, &[])
}

/// [`resolve_v1_target_detailed_excluding`] additionally skipping
/// combo members already tried in this request (oracle combo.js
/// request-scoped advance: the member is done for this request,
/// its other accounts are not retried).
fn resolve_v1_target_excluding_members(
    store: &openproxy_db::sqlite_store::SqliteStore,
    requested: &str,
    kind: V1TargetKind,
    exclude_ids: &[String],
    exclude_members: &[String],
) -> Result<ResolvedChatTarget, TargetError> {
    // alias map, then combo expansion, then provider/model split.
    let mut effective = requested.to_string();
    if let Ok(aliases) = store.get_model_aliases() {
        if let Ok(Some(resolved)) =
            openproxy_core::models_util::resolve_model_alias_from_map(&json!(effective), &aliases)
        {
            let p = resolved.provider.as_str().unwrap_or_default().to_string();
            let m = resolved.model.as_str().unwrap_or_default().to_string();
            if !p.is_empty() && !m.is_empty() {
                effective = format!("{p}/{m}");
            }
        }
    }
    let combo_models = if let Ok(Some(combo)) = store.get_combo_by_name(&effective) {
        combo.get("models").cloned()
    } else {
        match store.get_combos() {
            Ok(combos) => {
                openproxy_core::combo::get_combo_models_from_data(&json!(effective), &json!(combos))
                    .unwrap_or_default()
            }
            Err(_) => None,
        }
    };
    if let Some(Value::Array(models)) = &combo_models {
        let entries: Vec<String> = models
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if entries.is_empty() {
            return Err(TargetError::Plain(
                StatusCode::BAD_REQUEST,
                format!("Combo \"{requested}\" has no models"),
            ));
        }
        // Combo member choice: try members in order, skipping ones
        // whose accounts are all locked (or otherwise unresolvable)
        // — the selection-time half of oracle combo rotation
        // (chat.js handleComboChat advances on member failure).
        // If every member is locked, surface the earliest unlock.
        let mut first_plain: Option<TargetError> = None;
        let mut earliest_locked: Option<AllAccountsLocked> = None;
        for entry in &entries {
            if exclude_members.iter().any(|m| m == entry) {
                continue;
            }
            match resolve_single_v1_target(store, entry, requested, kind, exclude_ids) {
                Ok(mut target) => {
                    target.combo_member = Some(entry.clone());
                    return Ok(target);
                }
                Err(TargetError::AllLocked(locked)) => {
                    if earliest_locked
                        .as_ref()
                        .is_none_or(|e| locked.retry_after_ms < e.retry_after_ms)
                    {
                        earliest_locked = Some(locked);
                    }
                }
                Err(plain) => {
                    if first_plain.is_none() {
                        first_plain = Some(plain);
                    }
                }
            }
        }
        if let Some(locked) = earliest_locked {
            return Err(TargetError::AllLocked(locked));
        }
        return Err(first_plain.unwrap_or_else(|| {
            TargetError::Plain(
                StatusCode::SERVICE_UNAVAILABLE,
                "All combo models unavailable".to_string(),
            )
        }));
    }
    resolve_single_v1_target(store, &effective, requested, kind, exclude_ids)
}

/// Media capability gate for one provider/kind: wired adapter or
/// no declared capability at all.
enum MediaGate {
    Wired,
    None,
}

/// Which providers serve one media kind. Sources: oracle adapter
/// registries (`handlers/{embeddingProviders,ttsProviders,
/// imageProviders}/index.js`, `handlers/sttCore.js` format switch)
/// plus registry `*Config` declarations
/// for tokenrouter/venice embeddings+images. Service-only providers
/// resolve through `service_registry` configs.
fn media_gate(provider: &str, kind: V1TargetKind) -> MediaGate {
    use MediaGate::*;
    match kind {
        V1TargetKind::Chat => None,
        V1TargetKind::Embeddings => match provider {
            // embeddingProviders/index.js OPENAI_COMPAT_PROVIDERS +
            // gemini/github/selfhosted-embedding/ollama-local, plus
            // deepseek/groq (already wired pre-round-6) and
            // tokenrouter/venice (registry embeddingConfig).
            "openai"
            | "openrouter"
            | "mistral"
            | "voyage-ai"
            | "fireworks"
            | "together"
            | "nebius"
            | "nvidia"
            | "jina-ai"
            | "vercel-ai-gateway"
            | "gemini"
            | "github"
            | "selfhosted-embedding"
            | "ollama-local"
            | "deepseek"
            | "groq"
            | "tokenrouter"
            | "venice" => Wired,
            _ => None,
        },
        V1TargetKind::Speech => match provider {
            "openai" | "openrouter" | "elevenlabs" | "gemini" | "minimax" | "minimax-cn"
            | "xiaomi-mimo" | "nvidia" | "ollama-local" | "selfhosted-tts" | "cartesia"
            | "fish-audio" | "coqui" | "tortoise" | "inworld" | "playht" | "aws-polly"
            // Precise transports (precise_media).
            | "edge-tts" | "google-tts" | "local-device" => Wired,
            _ => None,
        },
        V1TargetKind::Transcriptions => match provider {
            "openai" | "groq" | "elevenlabs" | "huggingface" | "selfhosted-stt" | "deepgram"
            | "assemblyai" | "gemini" | "codex" => Wired,
            _ => None,
        },
        V1TargetKind::Images => match provider {
            "openai" | "minimax" | "openrouter" | "recraft" | "vercel-ai-gateway" | "xai"
            | "sensenova" | "sensenova-intl" | "tokenrouter" | "venice" | "gemini"
            | "antigravity" | "codex" | "sdwebui" | "fal-ai" | "stability-ai"
            | "black-forest-labs" | "runwayml" | "huggingface" | "cloudflare-ai" | "nanobanana" => {
                Wired
            }
            // Precise transports (precise_chat /
            // precise_media): comfyui workflow protocol, grok/uc
            // cookie-session media, veoaifree WP AJAX. Round 7
            // (dom_web): chatgpt-web picture_v2 HTTP, gemini-web /
            // muse-web DOM media on a pooled browser lease.
            "comfyui" | "grok-web" | "uc-web" | "veoaifree-web" | "chatgpt-web" | "gemini-web"
            | "muse-web" => Wired,
            _ => None,
        },
    }
}

fn kind_label(kind: V1TargetKind) -> &'static str {
    match kind {
        V1TargetKind::Chat => "/v1 chat pipeline",
        V1TargetKind::Embeddings => "/v1 embeddings pipeline",
        V1TargetKind::Speech => "/v1/audio/speech",
        V1TargetKind::Transcriptions => "/v1/audio/transcriptions",
        V1TargetKind::Images => "/v1/images/generations",
    }
}

/// Static per-provider hook headers (oracle `HEADER_HOOKS` +
/// specialized `buildHeaders` static parts). Fresh-value hooks live
/// in [`dynamic_hook_headers`].
fn static_hook_headers(
    provider: &str,
    psd: &Value,
    stored_api_key: &str,
    access_token: &str,
) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    match provider {
        "kimi" => {
            let device_id = psd_str(psd, "deviceId")
                .map(str::to_string)
                .unwrap_or_else(|| format!("kimi-{}", now_epoch_ms()));
            headers.push(("X-Msh-Platform".to_string(), "9router".to_string()));
            headers.push((
                "X-Msh-Version".to_string(),
                env!("CARGO_PKG_VERSION").to_string(),
            ));
            headers.push(("X-Msh-Device-Name".to_string(), "unknown".to_string()));
            headers.push((
                "X-Msh-Device-Model".to_string(),
                format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            ));
            headers.push(("X-Msh-Device-Id".to_string(), device_id));
        }
        "minimax-code" | "minimax-code-global" => {
            headers.push(("x-api-key".to_string(), "sk-xxx".to_string()));
            headers.push((
                "X-Mavis-Session-Id".to_string(),
                openproxy_db::sqlite_store::new_uuid_v4(),
            ));
        }
        "muse" => {
            if !access_token.is_empty() && stored_api_key.is_empty() {
                headers.push(("x-api-version".to_string(), "1.0.0".to_string()));
            }
        }
        "cline" | "clinepass" => {
            headers.push(("HTTP-Referer".to_string(), "https://cline.bot".to_string()));
            headers.push(("X-Title".to_string(), "Cline".to_string()));
            headers.push((
                "User-Agent".to_string(),
                format!("9Router/{}", env!("CARGO_PKG_VERSION")),
            ));
            headers.push(("X-CLIENT-TYPE".to_string(), "9router".to_string()));
            headers.push((
                "X-CLIENT-VERSION".to_string(),
                env!("CARGO_PKG_VERSION").to_string(),
            ));
            headers.push(("X-IS-MULTIROOT".to_string(), "false".to_string()));
        }
        "kilocode" => {
            if let Some(org) = psd_str(psd, "orgId") {
                headers.push(("X-Kilocode-OrganizationID".to_string(), org.to_string()));
            }
        }
        "github" => {
            headers.push((
                "x-request-id".to_string(),
                openproxy_db::sqlite_store::new_uuid_v4(),
            ));
        }
        "opencode" => {
            headers.push((
                "User-Agent".to_string(),
                "opencode/latest/2.0.26/cli".to_string(),
            ));
        }
        "opencode-zen" | "opencode-go" => {
            headers.push(("User-Agent".to_string(), "opencode/1.18.31".to_string()));
        }
        "commandcode" => {
            let cwd = std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let slug = cwd
                .to_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .split('-')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("-");
            headers.push(("x-project-slug".to_string(), slug));
        }
        "kiro" => {
            headers.push(("x-amzn-kiro-agent-mode".to_string(), "spec".to_string()));
            headers.push((
                "x-amzn-codewhisperer-machine-id".to_string(),
                "kiro-desktop".to_string(),
            ));
            if let Some(arn) = psd_str(psd, "profileArn") {
                headers.push((
                    "x-amzn-codewhisperer-profile-arn".to_string(),
                    arn.to_string(),
                ));
            }
        }
        _ => {}
    }
    headers
}

/// One resolved upstream plan: URL + wire format + headers + auth.
struct TargetPlan {
    url: String,
    native_format: String,
    headers: Vec<(String, String)>,
    auth: V1Auth,
    force_stream: bool,
    base_override: bool,
    deployment: bool,
}

impl TargetPlan {
    fn new(url: String, native_format: &str) -> Self {
        Self {
            url,
            native_format: native_format.to_string(),
            headers: Vec::new(),
            auth: V1Auth::bearer(),
            force_stream: false,
            base_override: false,
            deployment: false,
        }
    }
}

fn plan_error(status: StatusCode, message: String) -> TargetError {
    TargetError::Plain(status, message)
}

/// Build the upstream plan for one concrete provider/model/kind from
/// catalog data + the chosen connection. Config errors that oracle
/// executors throw on (missing accountId/project/baseUrl) surface as
/// precise 400s here instead of a generic 501.
#[allow(clippy::too_many_arguments)]
fn build_target_plan(
    provider: &str,
    model: &str,
    kind: V1TargetKind,
    entry: Option<&Value>,
    connection: &Value,
    psd: &Value,
    api_type: &str,
    stored_api_key: &str,
    access_token: &str,
) -> Result<TargetPlan, TargetError> {
    let override_base = psd_str(psd, "baseUrl").map(|base| {
        // Oracle default.js substitutes {accountId} in the endpoint
        // template; apply the same to an override carrying it.
        match psd_str(psd, "accountId") {
            Some(account) => base.replace("{accountId}", account),
            None => base.to_string(),
        }
    });
    let is_openai_node = openproxy_core::constants::is_openai_compatible_provider(provider);
    let is_anthropic_node = openproxy_core::constants::is_anthropic_compatible_provider(provider);
    let is_embedding_node = openproxy_core::constants::is_custom_embedding_provider(provider);

    // ---- user provider nodes (existing behavior) ----
    if is_embedding_node {
        let base = override_base.ok_or_else(|| {
            plan_error(
                StatusCode::BAD_REQUEST,
                "No base URL configured for custom embedding provider".to_string(),
            )
        })?;
        let mut plan = TargetPlan::new(
            derive_override_url(&base, "/v1/embeddings"),
            "embeddings-openai",
        );
        plan.base_override = true;
        return Ok(plan);
    }
    if is_openai_node {
        let base = override_base.ok_or_else(|| {
            plan_error(
                StatusCode::BAD_REQUEST,
                "No base URL configured for OpenAI compatible provider".to_string(),
            )
        })?;
        let (suffix, native) = match kind {
            V1TargetKind::Embeddings => ("/v1/embeddings", "embeddings-openai"),
            V1TargetKind::Speech => ("/v1/audio/speech", "speech-openai"),
            V1TargetKind::Transcriptions => ("/v1/audio/transcriptions", "stt-openai"),
            V1TargetKind::Images => ("/v1/images/generations", "image-openai"),
            V1TargetKind::Chat => {
                if api_type == "responses" {
                    ("/v1/responses", "openai-responses")
                } else {
                    ("/v1/chat/completions", "openai")
                }
            }
        };
        let mut plan = TargetPlan::new(derive_override_url(&base, suffix), native);
        plan.base_override = true;
        return Ok(plan);
    }
    if is_anthropic_node {
        let base = override_base.unwrap_or_else(|| "https://api.anthropic.com/v1".to_string());
        let mut plan = TargetPlan::new(derive_override_url(&base, "/v1/messages"), "anthropic");
        plan.base_override = psd_str(psd, "baseUrl").is_some();
        plan.auth = V1Auth::Split {
            api_key: ("x-api-key".to_string(), "raw".to_string()),
            oauth: ("Authorization".to_string(), "bearer".to_string()),
        };
        plan.headers
            .push(("anthropic-version".to_string(), "2023-06-01".to_string()));
        return Ok(plan);
    }

    // ---- deployment-provider audio (nlpcloud speech/ASR) ----
    // The attempt fns in v1_extra_routes build the vendor request
    // from provider/model/credentials (incl. the baseUrl override),
    // so the plan only needs to flag `deployment` for the attempt
    // dispatch in lib.rs; `url` is the vendor host for reference.
    if matches!(kind, V1TargetKind::Speech | V1TargetKind::Transcriptions)
        && openproxy_providers::executors_deployment::supports_audio(provider)
    {
        let native = if kind == V1TargetKind::Speech {
            "speech-deployment"
        } else {
            "stt-deployment"
        };
        let mut plan = TargetPlan::new(
            override_base
                .clone()
                .unwrap_or_else(|| "https://api.nlpcloud.io".to_string()),
            native,
        );
        plan.deployment = true;
        plan.base_override = override_base.is_some();
        return Ok(plan);
    }

    // ---- deployment providers (existing B3 behavior, chat only) ----
    if kind == V1TargetKind::Chat
        && openproxy_providers::executors_deployment::DEPLOYMENT_PROVIDERS.contains(&provider)
    {
        let credentials = json!({
            "apiKey": connection.get("apiKey").cloned().unwrap_or(Value::Null),
            "accessToken": connection.get("accessToken").cloned().unwrap_or(Value::Null),
            "providerSpecificData": psd.clone(),
        });
        let probe_body = json!({"messages": [{"role": "user", "content": "ping"}]});
        let url = openproxy_providers::executors_deployment::build_chat_request(
            provider,
            model,
            &probe_body,
            &credentials,
        )
        .map_err(|e| plan_error(StatusCode::BAD_REQUEST, e))?
        .url;
        let mut plan = TargetPlan::new(url, "openai");
        plan.deployment = true;
        plan.base_override = override_base.is_some();
        return Ok(plan);
    }

    // ---- media kinds ----
    if kind != V1TargetKind::Chat {
        return build_media_plan(
            provider,
            model,
            kind,
            entry,
            psd,
            override_base.as_deref(),
            stored_api_key,
            access_token,
        );
    }

    // ---- precise chat transports ----
    // Bespoke cookie-session / IDE / COSY / ACP protocols wired in
    // `precise_dispatch`; the plan only flags the format and carries
    // the baseUrl override seam (transport root/endpoint, passed
    // through verbatim) plus catalog headers.
    if matches!(
        provider,
        "chatgpt-web"
            | "deepseek-web"
            | "grok-web"
            | "perplexity-web"
            | "cursor"
            | "windsurf"
            | "devin-cli"
            | "qoder"
            | "qoder-cn"
            | "trae"
            | "zed"
            | "uc-web"
            | "gemini-web"
            | "muse-web"
    ) {
        let url = override_base
            .clone()
            .or_else(|| {
                entry
                    .and_then(|e| e.get("baseUrl"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let mut plan = TargetPlan::new(url, "precise-chat");
        plan.auth = V1Auth::None;
        plan.base_override = override_base.is_some();
        if let Some(entry) = entry {
            plan.headers = catalog_headers(entry);
        }
        return Ok(plan);
    }

    // ---- catalog chat dispatch ----
    let entry = entry.ok_or_else(|| {
        plan_error(
            StatusCode::NOT_IMPLEMENTED,
            format!(
                "/v1 chat pipeline not wired for provider \"{provider}\" (no transport catalog entry)"
            ),
        )
    })?;
    let format = entry
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("openai")
        .to_string();
    let catalog_base = entry
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            entry
                .get("baseUrls")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    let url_suffix = entry
        .get("urlSuffix")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut headers = catalog_headers(entry);
    headers.extend(static_hook_headers(
        provider,
        psd,
        stored_api_key,
        access_token,
    ));
    let (auth, anthropic_version) = match parse_auth_descriptor(entry.get("auth")) {
        Some(parsed) => parsed,
        None => {
            if format == "claude" {
                (
                    V1Auth::Combined {
                        header: "x-api-key".to_string(),
                        scheme: "raw".to_string(),
                    },
                    true,
                )
            } else {
                (V1Auth::bearer(), false)
            }
        }
    };
    if anthropic_version
        && !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("anthropic-version"))
    {
        headers.push(("anthropic-version".to_string(), "2023-06-01".to_string()));
    }
    let force_stream = entry
        .get("forceStream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let finish = |mut plan: TargetPlan| -> TargetPlan {
        plan.headers = headers.clone();
        plan.auth = auth.clone();
        plan.force_stream = force_stream;
        plan.base_override = override_base.is_some();
        plan
    };

    // Bespoke executor URL/auth shaping first.
    match provider {
        "azure" => {
            // executors/azure.js: endpoint/deployment/api-version from
            // providerSpecificData (env fallbacks), `api-key` header.
            let endpoint = psd_str(psd, "azureEndpoint")
                .map(str::to_string)
                .or_else(|| override_base.clone())
                .or_else(|| std::env::var("AZURE_ENDPOINT").ok())
                .unwrap_or_else(|| "https://api.openai.com".to_string());
            let api_version = psd_str(psd, "apiVersion")
                .map(str::to_string)
                .or_else(|| std::env::var("AZURE_API_VERSION").ok())
                .unwrap_or_else(|| "2024-10-01-preview".to_string());
            let deployment = psd_str(psd, "deployment")
                .map(str::to_string)
                .unwrap_or_else(|| model.to_string());
            let url = format!(
                "{}/openai/deployments/{}/chat/completions?api-version={}",
                endpoint.trim_end_matches('/'),
                escape_path_segment(&deployment),
                api_version
            );
            let mut plan = finish(TargetPlan::new(url, "openai"));
            plan.auth = V1Auth::Combined {
                header: "api-key".to_string(),
                scheme: "raw".to_string(),
            };
            if let Some(org) = psd_str(psd, "organization") {
                plan.headers
                    .push(("OpenAI-Organization".to_string(), org.to_string()));
            }
            return Ok(plan);
        }
        "bedrock" | "bedrock-xai" => {
            // executors/bedrock.js: SigV4 POST
            // bedrock-runtime.{region}.amazonaws.com/model/{id}/invoke
            // (streaming uses invoke-with-response-stream, chosen at
            // send time). Model-family gate mirrors the oracle.
            let claude_wire = provider == "bedrock";
            let family_ok = if claude_wire {
                model.contains("anthropic") || model.contains("claude")
            } else {
                model.contains("xai") || model.contains("grok")
            };
            if !family_ok && override_base.is_none() {
                return Err(plan_error(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "Bedrock model {model:?} is not supported by the {provider} provider, which expects {} models. Model families on Bedrock use different request and response shapes, so each gets its own provider entry.",
                        if claude_wire {
                            "Anthropic Claude"
                        } else {
                            "xAI Grok"
                        }
                    ),
                ));
            }
            let host = match &override_base {
                Some(base) => base.trim_end_matches('/').to_string(),
                None => {
                    let creds = json!({
                        "apiKey": stored_api_key,
                        "providerSpecificData": psd.clone(),
                    });
                    let region = openproxy_core::aws_credentials::resolve_region(&creds, None)
                        .map_err(|e| plan_error(StatusCode::BAD_REQUEST, e))?;
                    format!("https://bedrock-runtime.{region}.amazonaws.com")
                }
            };
            let url = format!("{host}/model/{}/invoke", escape_path_segment(model));
            let mut plan = finish(TargetPlan::new(
                url,
                if claude_wire {
                    "bedrock-claude"
                } else {
                    "bedrock-openai"
                },
            ));
            plan.auth = V1Auth::AwsSigV4;
            return Ok(plan);
        }
        "cloudflare-ai" => {
            // default.js buildUrl: {accountId} substitution, hard
            // error when the connection carries no accountId.
            let url = match &override_base {
                Some(base) => derive_override_url(base, "/v1/chat/completions"),
                None => {
                    let account = psd_str(psd, "accountId").ok_or_else(|| {
                        plan_error(
                            StatusCode::BAD_REQUEST,
                            "cloudflare-ai requires accountId in providerSpecificData".to_string(),
                        )
                    })?;
                    catalog_base
                        .clone()
                        .unwrap_or_default()
                        .replace("{accountId}", account)
                }
            };
            return Ok(finish(TargetPlan::new(url, "openai")));
        }
        "vertex" | "vertex-partner" => {
            return build_vertex_plan(
                provider,
                model,
                psd,
                override_base.as_deref(),
                stored_api_key,
                access_token,
                headers,
            );
        }
        "antigravity" | "gemini-cli" => {
            // Cloud Code Assist: POST {host}/v1internal:generateContent
            // (stream variant at send time), Bearer OAuth token.
            let url = match &override_base {
                Some(base) => {
                    let base = base.trim_end_matches('/');
                    if base.ends_with("/v1internal") {
                        format!("{base}:generateContent")
                    } else {
                        format!("{base}/v1internal:generateContent")
                    }
                }
                None => {
                    let base = catalog_base.clone().unwrap_or_default();
                    let base = base.trim_end_matches('/');
                    if base.ends_with("/v1internal") {
                        format!("{base}:generateContent")
                    } else {
                        format!("{base}/v1internal:generateContent")
                    }
                }
            };
            let mut plan = finish(TargetPlan::new(url, &format));
            plan.auth = V1Auth::bearer();
            if provider == "gemini-cli"
                && !plan
                    .headers
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case("x-goog-api-client"))
            {
                plan.headers.push((
                    "X-Goog-Api-Client".to_string(),
                    "google-genai-sdk/1.41.0 gl-node/v22.19.0".to_string(),
                ));
            }
            return Ok(plan);
        }
        "gemini" => {
            let url = gemini_model_url(
                override_base.as_deref(),
                catalog_base.as_deref(),
                model,
                "generateContent",
            );
            return Ok(finish(TargetPlan::new(url, "gemini")));
        }
        "commandcode" => {
            let url = match &override_base {
                Some(base) => derive_override_url(base, "/alpha/generate"),
                None => catalog_base.clone().unwrap_or_default(),
            };
            let mut plan = finish(TargetPlan::new(url, "commandcode"));
            plan.force_stream = true;
            return Ok(plan);
        }
        "kiro" => {
            // executors/kiro.js endpoint ordering by auth method.
            let auth_method = psd_str(psd, "authMethod").unwrap_or("");
            let url = match &override_base {
                Some(base) => derive_override_url(base, "/generateAssistantResponse"),
                None => match auth_method {
                    "api_key" => {
                        "https://q.us-east-1.amazonaws.com/generateAssistantResponse".to_string()
                    }
                    "external_idp" | "idc" => {
                        "https://codewhisperer.us-east-1.amazonaws.com/generateAssistantResponse"
                            .to_string()
                    }
                    _ => catalog_base.clone().unwrap_or_default(),
                },
            };
            let is_codewhisperer = url.contains("://codewhisperer.");
            let mut plan = finish(TargetPlan::new(url, "kiro"));
            // Kiro auth headers are built at send time (TokenType /
            // x-amz-sso-bearer variants); see kiro attempt.
            plan.auth = V1Auth::None;
            if is_codewhisperer {
                plan.headers.push((
                    "X-Amz-Target".to_string(),
                    "AmazonCodeWhispererStreamingService.GenerateAssistantResponse".to_string(),
                ));
            }
            return Ok(plan);
        }
        "opencode" => {
            // executors/opencode.js: free lane moved to /inference/v1,
            // muse-spark models speak Responses, union-alpha Messages.
            let host = override_base
                .clone()
                .unwrap_or_else(|| catalog_base.clone().unwrap_or_default());
            let host = host.trim_end_matches('/');
            let base_model = model.split('(').next().unwrap_or(model);
            let (path, native) = if matches!(
                base_model,
                "muse-spark-1.2-contributor-free" | "muse-spark-1.3-contributor-free"
            ) || base_model.starts_with("muse-spark")
            {
                ("/inference/v1/responses", "openai-responses")
            } else if base_model == "union-alpha" {
                ("/inference/v1/messages", "anthropic")
            } else {
                ("/inference/v1/chat/completions", "openai")
            };
            let mut plan = finish(TargetPlan::new(format!("{host}{path}"), native));
            if native == "anthropic" {
                plan.headers
                    .push(("anthropic-version".to_string(), "2023-06-01".to_string()));
            }
            return Ok(plan);
        }
        "github" => {
            // executors/github.js: Claude models route to Copilot's
            // Anthropic-native /v1/messages shim; the rest stay on
            // /chat/completions. Copilot token exchange happens in
            // the attempt pre-step.
            if model.to_lowercase().contains("claude") {
                let url = match &override_base {
                    Some(base) => derive_override_url(base, "/v1/messages"),
                    None => entry
                        .get("messagesUrl")
                        .and_then(Value::as_str)
                        .unwrap_or("https://api.githubcopilot.com/v1/messages")
                        .to_string(),
                };
                let mut plan = finish(TargetPlan::new(url, "anthropic"));
                plan.auth = V1Auth::bearer();
                plan.headers
                    .push(("anthropic-version".to_string(), "2023-06-01".to_string()));
                return Ok(plan);
            }
            let url = match &override_base {
                Some(base) => derive_override_url(base, "/v1/chat/completions"),
                None => catalog_base.clone().unwrap_or_default(),
            };
            let mut plan = finish(TargetPlan::new(url, "openai"));
            plan.auth = V1Auth::bearer();
            return Ok(plan);
        }
        "mimo-free" | "mmf" => {
            // executors/mimo-free.js: bootstrap JWT + system marker,
            // handled in the mimo-free attempt.
            let url = match &override_base {
                Some(base) => derive_override_url(base, "/v1/chat/completions"),
                None => catalog_base.clone().unwrap_or_default(),
            };
            let mut plan = finish(TargetPlan::new(url, "mimo-free"));
            plan.auth = V1Auth::None;
            return Ok(plan);
        }
        "xiaomi-tokenplan" => {
            // Region-specific token-plan hosts (registry regions).
            let url = match &override_base {
                Some(base) => derive_override_url(base, "/v1/chat/completions"),
                None => {
                    let region = psd_str(psd, "region").unwrap_or("sgp");
                    let host = entry
                        .get("regions")
                        .and_then(|r| r.get(region))
                        .and_then(Value::as_str)
                        .unwrap_or("https://token-plan-sgp.xiaomimimo.com/v1");
                    format!("{}/chat/completions", host.trim_end_matches('/'))
                }
            };
            return Ok(finish(TargetPlan::new(url, "openai")));
        }
        "ollama" | "ollama-local" => {
            let url = match &override_base {
                Some(base) => {
                    let base = base.trim_end_matches('/');
                    if base.ends_with("/api/chat") {
                        base.to_string()
                    } else if let Some(root) = base.strip_suffix("/v1") {
                        format!("{root}/api/chat")
                    } else {
                        format!("{base}/api/chat")
                    }
                }
                None => catalog_base.clone().unwrap_or_default(),
            };
            return Ok(finish(TargetPlan::new(url, "ollama")));
        }
        _ => {}
    }

    // Generic format dispatch (oracle DefaultExecutor).
    let plan = match format.as_str() {
        "claude" => {
            let url = match &override_base {
                Some(base) => derive_override_url(base, "/v1/messages"),
                None => format!("{}{}", catalog_base.clone().unwrap_or_default(), url_suffix),
            };
            TargetPlan::new(url, "anthropic")
        }
        "openai-responses" => {
            let url = match &override_base {
                Some(base) => derive_override_url(base, "/v1/responses"),
                None => format!("{}{}", catalog_base.clone().unwrap_or_default(), url_suffix),
            };
            TargetPlan::new(url, "openai-responses")
        }
        "ollama" => {
            let url = match &override_base {
                Some(base) => format!("{}/api/chat", base.trim_end_matches('/')),
                None => catalog_base.clone().unwrap_or_default(),
            };
            TargetPlan::new(url, "ollama")
        }
        // "openai" and any future openai-shaped format: the catalog
        // baseUrl already is the full chat-completions endpoint.
        _ => {
            let url = match &override_base {
                Some(base) => derive_override_url(base, "/v1/chat/completions"),
                None => {
                    let base = catalog_base.clone().unwrap_or_default();
                    if base.is_empty() {
                        return Err(plan_error(
                            StatusCode::BAD_REQUEST,
                            format!(
                                "Provider \"{provider}\" has no catalog baseUrl; set providerSpecificData.baseUrl on the connection"
                            ),
                        ));
                    }
                    format!("{base}{url_suffix}")
                }
            };
            // A connection explicitly configured for the Responses
            // API type speaks Responses on the derived endpoint.
            if api_type == "responses" && override_base.is_some() {
                let base = override_base.clone().unwrap_or_default();
                TargetPlan::new(
                    derive_override_url(&base, "/v1/responses"),
                    "openai-responses",
                )
            } else {
                TargetPlan::new(url, "openai")
            }
        }
    };
    Ok(finish(plan))
}

/// Gemini `models/{model}:{action}` URL from catalog base
/// (`.../v1beta/models`) or a base-URL override.
fn gemini_model_url(
    override_base: Option<&str>,
    catalog_base: Option<&str>,
    model: &str,
    action: &str,
) -> String {
    let model = model.strip_prefix("models/").unwrap_or(model);
    match override_base {
        Some(base) => {
            let base = base.trim_end_matches('/');
            if base.ends_with("/models") {
                format!("{base}/{model}:{action}")
            } else {
                format!("{base}/v1beta/models/{model}:{action}")
            }
        }
        None => {
            let base = catalog_base
                .unwrap_or("https://generativelanguage.googleapis.com/v1beta/models")
                .trim_end_matches('/');
            format!("{base}/{model}:{action}")
        }
    }
}

/// Vertex / vertex-partner plan (executors/vertex.js): partner
/// models use the global OpenAI-compatible endpoint, Gemini models
/// the publishers/google generateContent path. Raw API keys ride
/// `?key=`; SA-JSON/ADC/access-token auth is Bearer (token minting
/// in the attempt pre-step).
#[allow(clippy::too_many_arguments)]
fn build_vertex_plan(
    provider: &str,
    model: &str,
    psd: &Value,
    override_base: Option<&str>,
    stored_api_key: &str,
    access_token: &str,
    headers: Vec<(String, String)>,
) -> Result<TargetPlan, TargetError> {
    let host = override_base
        .map(|b| b.trim_end_matches('/').to_string())
        .unwrap_or_else(|| "https://aiplatform.googleapis.com".to_string());
    let sa = openproxy_auth::token_refresh::parse_vertex_sa_json(&json!(stored_api_key));
    let adc_project = serde_json::from_str::<Value>(stored_api_key)
        .ok()
        .filter(|v| v.get("type").and_then(Value::as_str) == Some("authorized_user"))
        .and_then(|v| {
            v.get("quota_project_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    let project = sa
        .as_ref()
        .and_then(|v| v.get("project_id"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or(adc_project)
        .or_else(|| psd_str(psd, "projectId").map(str::to_string));
    let uses_oauth = sa.is_some()
        || !access_token.is_empty()
        || project.is_some() && stored_api_key.trim_start().starts_with('{');
    let raw_key = if uses_oauth || stored_api_key.is_empty() {
        None
    } else {
        Some(stored_api_key.to_string())
    };

    if provider == "vertex-partner" {
        let project = project.ok_or_else(|| {
            plan_error(
                StatusCode::BAD_REQUEST,
                "Vertex partner models require a project_id. Add it in providerSpecificData or use Service Account JSON.".to_string(),
            )
        })?;
        let mut url = format!(
            "{host}/v1/projects/{project}/locations/global/endpoints/openapi/chat/completions"
        );
        if let Some(key) = &raw_key {
            url = format!("{url}?key={key}");
        }
        let mut plan = TargetPlan::new(url, "openai");
        plan.headers = headers;
        plan.auth = if raw_key.is_some() {
            V1Auth::None
        } else {
            V1Auth::bearer()
        };
        plan.base_override = override_base.is_some();
        return Ok(plan);
    }

    let location = psd_str(psd, "location")
        .map(str::to_string)
        .unwrap_or_else(|| {
            if project.is_some() {
                "us-central1".to_string()
            } else {
                "global".to_string()
            }
        });
    let mut url = match &project {
        Some(project) => format!(
            "{host}/v1/projects/{project}/locations/{location}/publishers/google/models/{model}:generateContent"
        ),
        None => format!("{host}/v1/publishers/google/models/{model}:generateContent"),
    };
    if let Some(key) = &raw_key {
        url = format!("{url}?key={key}");
    }
    let mut plan = TargetPlan::new(url, "vertex");
    plan.headers = headers;
    plan.auth = if raw_key.is_some() {
        V1Auth::None
    } else {
        V1Auth::bearer()
    };
    plan.base_override = override_base.is_some();
    Ok(plan)
}

/// Media-kind plan: URL + media format + auth from the service
/// registry config / oracle media adapter tables. The attempt
/// functions shape bodies per `native_format`.
#[allow(clippy::too_many_arguments)]
fn build_media_plan(
    provider: &str,
    model: &str,
    kind: V1TargetKind,
    entry: Option<&Value>,
    psd: &Value,
    override_base: Option<&str>,
    stored_api_key: &str,
    access_token: &str,
) -> Result<TargetPlan, TargetError> {
    let _ = (stored_api_key, access_token);
    let service_kind = match kind {
        V1TargetKind::Embeddings => "embedding",
        V1TargetKind::Speech => "tts",
        V1TargetKind::Transcriptions => "stt",
        V1TargetKind::Images => "image",
        V1TargetKind::Chat => unreachable!(),
    };
    let service_cfg = openproxy_providers::service_registry::service_config(provider, service_kind);
    let catalog_base = entry
        .and_then(|e| e.get("baseUrl"))
        .and_then(Value::as_str)
        .map(str::to_string);
    // Derive a media endpoint from the chat baseUrl by swapping the
    // chat path tail (registry media configs use the same hosts).
    let derive_from_chat = |suffix: &str| -> Option<String> {
        let base = catalog_base.clone()?;
        for tail in ["/chat/completions", "/v1/messages", "/messages"] {
            if let Some(root) = base.strip_suffix(tail) {
                return Some(format!("{root}{suffix}"));
            }
        }
        Some(format!("{}{}", base.trim_end_matches('/'), suffix))
    };
    let override_url = |suffix: &str| -> Option<String> {
        override_base.map(|base| derive_override_url(base, suffix))
    };

    let (url, native, auth) = match (kind, provider) {
        // ---- precise media transports ----
        // URL is the baseUrl override seam (or the transport
        // default); `precise_dispatch` owns the protocol.
        (V1TargetKind::Speech, "google-tts") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://translate.google.com".to_string()),
            "speech-google-tts",
            V1Auth::None,
        ),
        (V1TargetKind::Speech, "edge-tts") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://www.bing.com".to_string()),
            "speech-edge-tts",
            V1Auth::None,
        ),
        (V1TargetKind::Speech, "local-device") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "local-device".to_string()),
            "speech-local-device",
            V1Auth::None,
        ),
        (V1TargetKind::Images, "comfyui") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "http://localhost:8188".to_string()),
            "image-comfyui",
            V1Auth::None,
        ),
        (V1TargetKind::Images, "grok-web") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| {
                    "https://grok.com/rest/app-chat/conversations/new".to_string()
                }),
            "image-grok-web",
            V1Auth::None,
        ),
        (V1TargetKind::Images, "uc-web") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://uncensored.com".to_string()),
            "image-uc-web",
            V1Auth::None,
        ),
        (V1TargetKind::Images, "veoaifree-web") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://veoaifree.com".to_string()),
            "image-veoaifree-web",
            V1Auth::None,
        ),
        // Dom_web image transports. URL is the baseUrl
        // override seam (chatgpt image API base / muse session-API
        // base) or the transport default; the DOM page URL is the
        // separate `psd.pageUrl` knob, never this base.
        (V1TargetKind::Images, "chatgpt-web") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://chatgpt.com".to_string()),
            "image-chatgpt-web",
            V1Auth::None,
        ),
        (V1TargetKind::Images, "gemini-web") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://gemini.google.com/app".to_string()),
            "image-gemini-web",
            V1Auth::None,
        ),
        (V1TargetKind::Images, "muse-web") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://muse.ai".to_string()),
            "image-muse-web",
            V1Auth::None,
        ),
        // ---- embeddings ----
        (V1TargetKind::Embeddings, "gemini") => (
            override_url("/v1beta/models")
                .map(|base| format!("{base}/{model}:embedContent"))
                .unwrap_or_else(|| {
                    format!(
                        "https://generativelanguage.googleapis.com/v1beta/models/{model}:embedContent"
                    )
                }),
            "embeddings-gemini",
            V1Auth::Combined {
                header: "x-goog-api-key".to_string(),
                scheme: "raw".to_string(),
            },
        ),
        (V1TargetKind::Embeddings, "ollama-local") => (
            override_url("/v1/embeddings")
                .unwrap_or_else(|| "http://localhost:11434/v1/embeddings".to_string()),
            "embeddings-openai",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Embeddings, "selfhosted-embedding") => {
            // Oracle selfhostedEmbedding refuses without a baseUrl
            // rather than falling back to api.openai.com.
            let base = override_base.ok_or_else(|| {
                plan_error(
                    StatusCode::BAD_REQUEST,
                    "Self-hosted Embedding needs an endpoint: set this connection's baseUrl to the OpenAI base URL of your server, e.g. http://host:8080/v1. Refusing to fall back to api.openai.com, which would send your input and API key to OpenAI.".to_string(),
                )
            })?;
            (
                derive_override_url(base, "/v1/embeddings"),
                "embeddings-openai",
                V1Auth::bearer(),
            )
        }
        (V1TargetKind::Embeddings, "github") => (
            override_url("/v1/embeddings")
                .unwrap_or_else(|| "https://api.githubcopilot.com/embeddings".to_string()),
            "embeddings-openai",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Embeddings, "nebius") => (
            override_url("/v1/embeddings").unwrap_or_else(|| {
                "https://api.tokenfactory.nebius.com/v1/embeddings".to_string()
            }),
            "embeddings-openai",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Embeddings, _) => {
            let url = override_url("/v1/embeddings")
                .or_else(|| {
                    service_cfg
                        .as_ref()
                        .and_then(|c| c.get("baseUrl"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .or_else(|| derive_from_chat("/embeddings"))
                .ok_or_else(|| {
                    plan_error(
                        StatusCode::BAD_REQUEST,
                        format!("No embeddings endpoint known for provider \"{provider}\""),
                    )
                })?;
            (url, "embeddings-openai", V1Auth::bearer())
        }
        // ---- speech ----
        (V1TargetKind::Speech, "openrouter") => (
            override_url("/v1/chat/completions")
                .unwrap_or_else(|| "https://openrouter.ai/api/v1/chat/completions".to_string()),
            "speech-openrouter",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Speech, "xiaomi-mimo") => (
            override_url("/v1/chat/completions")
                .unwrap_or_else(|| "https://api.xiaomimimo.com/v1/chat/completions".to_string()),
            "speech-xiaomi-mimo",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Speech, "gemini") => (
            override_url("/v1beta/models")
                .map(|base| format!("{base}/{model}:generateContent"))
                .unwrap_or_else(|| {
                    format!(
                        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
                    )
                }),
            "speech-gemini",
            V1Auth::Combined {
                header: "x-goog-api-key".to_string(),
                scheme: "raw".to_string(),
            },
        ),
        (V1TargetKind::Speech, "minimax") => (
            override_url("/v1/t2a_v2")
                .unwrap_or_else(|| "https://api.minimax.io/v1/t2a_v2".to_string()),
            "speech-minimax",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Speech, "minimax-cn") => (
            override_url("/v1/t2a_v2")
                .unwrap_or_else(|| "https://api.minimaxi.com/v1/t2a_v2".to_string()),
            "speech-minimax",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Speech, "elevenlabs") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://api.elevenlabs.io/v1/text-to-speech".to_string()),
            "speech-elevenlabs",
            V1Auth::Combined {
                header: "xi-api-key".to_string(),
                scheme: "raw".to_string(),
            },
        ),
        (V1TargetKind::Speech, "aws-polly") => {
            let region = psd_str(psd, "region").unwrap_or("us-east-1");
            (
                override_base
                    .map(|b| b.trim_end_matches('/').to_string())
                    .unwrap_or_else(|| format!("https://polly.{region}.amazonaws.com/v1/speech")),
                "speech-aws-polly",
                V1Auth::AwsSigV4,
            )
        }
        (V1TargetKind::Speech, _) => {
            // Service-registry TTS configs (cartesia/fish-audio/
            // coqui/tortoise/inworld/playht) + openai-shape
            // (openai/nvidia/ollama-local/selfhosted-tts).
            let cfg = service_cfg.clone();
            let format = cfg
                .as_ref()
                .and_then(|c| c.get("format"))
                .and_then(Value::as_str)
                .unwrap_or("openai")
                .to_string();
            let url = override_base
                .map(|b| {
                    if format == "openai" || format == "openai-speech" {
                        derive_override_url(b, "/v1/audio/speech")
                    } else {
                        b.trim_end_matches('/').to_string()
                    }
                })
                .or_else(|| {
                    cfg.as_ref()
                        .and_then(|c| c.get("baseUrl"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .or_else(|| derive_from_chat("/audio/speech"))
                .ok_or_else(|| {
                    plan_error(
                        StatusCode::BAD_REQUEST,
                        format!("No TTS endpoint known for provider \"{provider}\""),
                    )
                })?;
            let auth = match cfg
                .as_ref()
                .and_then(|c| c.get("authHeader"))
                .and_then(Value::as_str)
            {
                Some("none") => V1Auth::None,
                Some("bearer") | None => V1Auth::bearer(),
                Some("basic") => V1Auth::Combined {
                    header: "Authorization".to_string(),
                    scheme: "Basic".to_string(),
                },
                Some(header) => V1Auth::Combined {
                    header: header.to_string(),
                    scheme: "raw".to_string(),
                },
            };
            // Leak the format string into a &'static str via match
            // on known values; unknown formats use generic shaping.
            let native = match format.as_str() {
                "cartesia" => "speech-cartesia",
                "fish-audio" => "speech-fish-audio",
                "coqui" => "speech-coqui",
                "tortoise" => "speech-tortoise",
                "inworld" => "speech-inworld",
                "playht" => "speech-playht",
                _ => "speech-openai",
            };
            (url, native, auth)
        }
        // ---- transcriptions ----
        (V1TargetKind::Transcriptions, "elevenlabs") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://api.elevenlabs.io/v1/speech-to-text".to_string()),
            "stt-elevenlabs",
            V1Auth::Combined {
                header: "xi-api-key".to_string(),
                scheme: "raw".to_string(),
            },
        ),
        (V1TargetKind::Transcriptions, "huggingface") => (
            override_base
                .map(|b| format!("{}/{}", b.trim_end_matches('/'), model))
                .unwrap_or_else(|| {
                    format!("https://router.huggingface.co/hf-inference/models/{model}")
                }),
            "stt-huggingface",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Transcriptions, "deepgram") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://api.deepgram.com/v1/listen".to_string()),
            "stt-deepgram",
            V1Auth::Combined {
                header: "Authorization".to_string(),
                scheme: "Token".to_string(),
            },
        ),
        (V1TargetKind::Transcriptions, "assemblyai") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://api.assemblyai.com".to_string()),
            "stt-assemblyai",
            V1Auth::Combined {
                header: "authorization".to_string(),
                scheme: "raw".to_string(),
            },
        ),
        (V1TargetKind::Transcriptions, "gemini") => (
            override_url("/v1beta/models")
                .map(|base| format!("{base}/{model}:generateContent"))
                .unwrap_or_else(|| {
                    format!(
                        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
                    )
                }),
            "stt-gemini",
            V1Auth::Combined {
                header: "x-goog-api-key".to_string(),
                scheme: "raw".to_string(),
            },
        ),
        (V1TargetKind::Transcriptions, "codex") => (
            override_base
                .map(|b| derive_override_url(b, "/backend-api/transcribe"))
                .unwrap_or_else(|| "https://chatgpt.com/backend-api/transcribe".to_string()),
            "stt-codex",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Transcriptions, _) => {
            let url = override_url("/v1/audio/transcriptions")
                .or_else(|| {
                    service_cfg
                        .as_ref()
                        .and_then(|c| c.get("baseUrl"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .or_else(|| derive_from_chat("/audio/transcriptions"))
                .ok_or_else(|| {
                    plan_error(
                        StatusCode::BAD_REQUEST,
                        format!("No STT endpoint known for provider \"{provider}\""),
                    )
                })?;
            (url, "stt-openai", V1Auth::bearer())
        }
        // ---- images ----
        (V1TargetKind::Images, "gemini") => (
            override_url("/v1beta/models")
                .map(|base| format!("{base}/{model}:generateContent"))
                .unwrap_or_else(|| {
                    format!(
                        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
                    )
                }),
            "image-gemini",
            V1Auth::Combined {
                header: "x-goog-api-key".to_string(),
                scheme: "raw".to_string(),
            },
        ),
        (V1TargetKind::Images, "antigravity") => (
            override_base
                .map(|b| format!("{}/v1internal:generateContent", b.trim_end_matches('/')))
                .unwrap_or_else(|| {
                    "https://daily-cloudcode-pa.googleapis.com/v1internal:generateContent"
                        .to_string()
                }),
            "image-antigravity",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Images, "sdwebui") => (
            override_base
                .map(|b| derive_override_url(b, "/sdapi/v1/txt2img"))
                .unwrap_or_else(|| "http://localhost:7860/sdapi/v1/txt2img".to_string()),
            "image-sdwebui",
            V1Auth::None,
        ),
        (V1TargetKind::Images, "huggingface") => (
            override_base
                .map(|b| format!("{}/{}", b.trim_end_matches('/'), model))
                .unwrap_or_else(|| {
                    format!("https://router.huggingface.co/hf-inference/models/{model}")
                }),
            "image-huggingface",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Images, "cloudflare-ai") => {
            let url = match override_base {
                Some(base) => format!("{}/{}", base.trim_end_matches('/'), model),
                None => {
                    let account = psd_str(psd, "accountId").ok_or_else(|| {
                        plan_error(
                            StatusCode::BAD_REQUEST,
                            "cloudflare-ai requires accountId in providerSpecificData"
                                .to_string(),
                        )
                    })?;
                    format!(
                        "https://api.cloudflare.com/client/v4/accounts/{account}/ai/run/{model}"
                    )
                }
            };
            (url, "image-cloudflare", V1Auth::bearer())
        }
        (V1TargetKind::Images, "fal-ai") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://queue.fal.run".to_string()),
            "image-fal",
            V1Auth::Combined {
                header: "Authorization".to_string(),
                scheme: "Key".to_string(),
            },
        ),
        (V1TargetKind::Images, "black-forest-labs") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://api.bfl.ai/v1".to_string()),
            "image-bfl",
            V1Auth::Combined {
                header: "x-key".to_string(),
                scheme: "raw".to_string(),
            },
        ),
        (V1TargetKind::Images, "stability-ai") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| {
                    "https://api.stability.ai/v2beta/stable-image/generate".to_string()
                }),
            "image-stability",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Images, "runwayml") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://api.dev.runwayml.com/v1".to_string()),
            "image-runway",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Images, "nanobanana") => (
            override_base
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://api.nanobananaapi.ai/api/v1/nanobanana".to_string()),
            "image-nanobanana",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Images, "codex") => (
            override_url("/v1/images/generations").unwrap_or_else(|| {
                "https://chatgpt.com/backend-api/codex/images/generations".to_string()
            }),
            "image-openai",
            V1Auth::bearer(),
        ),
        (V1TargetKind::Images, _) => {
            // OpenAI-shape image adapters (imageProviders/openai.js).
            let url = override_url("/v1/images/generations")
                .or_else(|| {
                    service_cfg
                        .as_ref()
                        .and_then(|c| c.get("baseUrl"))
                        .and_then(Value::as_str)
                        .map(|base| {
                            if base.ends_with("/images/generations") {
                                base.to_string()
                            } else {
                                format!("{}/images/generations", base.trim_end_matches('/'))
                            }
                        })
                })
                .or_else(|| derive_from_chat("/images/generations"))
                .ok_or_else(|| {
                    plan_error(
                        StatusCode::BAD_REQUEST,
                        format!("No image endpoint known for provider \"{provider}\""),
                    )
                })?;
            (url, "image-openai", V1Auth::bearer())
        }
        (V1TargetKind::Chat, _) => unreachable!(),
    };

    let mut plan = TargetPlan::new(url, native);
    plan.auth = auth;
    plan.base_override = override_base.is_some();
    if let Some(entry) = entry {
        plan.headers = catalog_headers(entry);
    }
    plan.headers.extend(static_hook_headers(
        provider,
        psd,
        stored_api_key,
        access_token,
    ));
    Ok(plan)
}

/// Resolve one concrete `provider/model` string (no alias/combo
/// expansion) to a target, choosing an unlocked active connection.
fn resolve_single_v1_target(
    store: &openproxy_db::sqlite_store::SqliteStore,
    effective: &str,
    requested: &str,
    kind: V1TargetKind,
    exclude_ids: &[String],
) -> Result<ResolvedChatTarget, TargetError> {
    let parsed = openproxy_core::models_util::parse_model(&json!(effective))
        .map_err(|e| TargetError::Plain(StatusCode::BAD_REQUEST, e))?;
    let mut provider = parsed
        .provider
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    let model = parsed.model.as_str().unwrap_or_default().trim().to_string();
    if provider.is_empty() || model.is_empty() {
        return Err(TargetError::Plain(
            StatusCode::BAD_REQUEST,
            format!("Model must be in provider/model format: {requested}"),
        ));
    }

    // Provider-node prefix resolution (oracle sse/services/model.js
    // getModelInfo:42-58): the UI emits `{nodePrefix}/{modelId}`;
    // resolve prefix -> node id, model = remainder. User prefixes
    // must not override built-in provider ids/aliases
    // (RESERVED_PROVIDER_PREFIXES) or the local xmtp/xiaomi-tokenplan
    // aliases.
    let provider_alias = parsed
        .provider_alias
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    let resolved_prefix =
        openproxy_core::models_util::resolve_provider_node_prefix(store, &provider_alias);
    if resolved_prefix != provider_alias {
        provider = resolved_prefix;
    }

    let is_node = openproxy_core::constants::is_openai_compatible_provider(&provider)
        || openproxy_core::constants::is_anthropic_compatible_provider(&provider)
        || openproxy_core::constants::is_custom_embedding_provider(&provider);
    let is_deployment = kind == V1TargetKind::Chat
        && openproxy_providers::executors_deployment::DEPLOYMENT_PROVIDERS
            .contains(&provider.as_str());
    // Deployment providers with a vendor audio API (nlpcloud) serve
    // speech/transcriptions through the deployment attempt fns in
    // v1_extra_routes; the other deployment providers stay chat-only.
    let is_deployment_audio = matches!(kind, V1TargetKind::Speech | V1TargetKind::Transcriptions)
        && openproxy_providers::executors_deployment::supports_audio(&provider);
    let entry = catalog_entry(&provider);

    // Decide wiring before connection lookup so an unwired provider
    // always surfaces its explicit precise 501 (even with no
    // connection), matching the pre-round-6 contract.
    match kind {
        V1TargetKind::Chat => {
            if openproxy_core::constants::is_custom_embedding_provider(&provider) {
                return Err(plan_error(
                    StatusCode::NOT_IMPLEMENTED,
                    format!(
                        "/v1 chat pipeline not wired for provider \"{provider}\" (custom-embedding nodes serve /v1/embeddings only)"
                    ),
                ));
            }
            if !is_node && !is_deployment && entry.is_none() {
                let service_kinds = openproxy_providers::service_registry::service_kinds(&provider);
                if !service_kinds.is_empty() {
                    return Err(plan_error(
                        StatusCode::NOT_IMPLEMENTED,
                        format!(
                            "/v1 chat pipeline not wired for provider \"{provider}\" (no chat transport declared; catalog serviceKinds={service_kinds:?} — use its media/search endpoint)"
                        ),
                    ));
                }
                return Err(plan_error(
                    StatusCode::NOT_IMPLEMENTED,
                    format!(
                        "/v1 chat pipeline not wired for provider \"{provider}\" (unknown provider: no transport catalog entry)"
                    ),
                ));
            }
        }
        _ => {
            if !is_deployment_audio
                && (is_deployment
                    || (kind != V1TargetKind::Chat
                        && openproxy_providers::executors_deployment::DEPLOYMENT_PROVIDERS
                            .contains(&provider.as_str())))
            {
                return Err(plan_error(
                    StatusCode::NOT_IMPLEMENTED,
                    format!(
                        "{} not wired for provider \"{provider}\" (deployment provider is chat-only; no media service declared)",
                        kind_label(kind)
                    ),
                ));
            }
            if !is_node && !is_deployment_audio {
                match media_gate(&provider, kind) {
                    MediaGate::Wired => {}
                    MediaGate::None => {
                        return Err(plan_error(
                            StatusCode::NOT_IMPLEMENTED,
                            format!(
                                "{} not wired for provider \"{provider}\" (no {} adapter declared in the provider catalog)",
                                kind_label(kind),
                                match kind {
                                    V1TargetKind::Embeddings => "embeddings",
                                    V1TargetKind::Speech => "TTS",
                                    V1TargetKind::Transcriptions => "STT",
                                    V1TargetKind::Images => "image",
                                    V1TargetKind::Chat => "chat",
                                }
                            ),
                        ));
                    }
                }
            }
        }
    }

    // Account choice: first active connection not locked for this
    // model (accountLocks table + legacy modelLock_* fields).
    // noAuth catalog providers (mimo-free/mmf/opencode/uncloseai +
    // no-auth service providers) fall back to the oracle virtual
    // "noauth" connection (auth.js:47-70) when the user stored no
    // connection; a stored connection still wins so its baseUrl
    // override / proxy settings apply.
    let no_auth = entry
        .as_ref()
        .and_then(|e| e.get("noAuth"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || openproxy_providers::service_registry::service_provider(&provider)
            .and_then(|r| r.get("noAuth").and_then(Value::as_bool))
            .unwrap_or(false)
        // veoaifree-web is an authType "none" service provider
        // (anonymous WP AJAX session); oracle needs no connection.
        || provider == "veoaifree-web";
    let connection =
        match select_active_connection_excluding(store, &provider, Some(&model), exclude_ids) {
            Ok(conn) => conn,
            Err(TargetError::Plain(StatusCode::BAD_REQUEST, _)) if no_auth => json!({
                "id": "noauth",
                "provider": provider,
                "authType": "none",
                "name": "Public",
                "isActive": true,
                "accessToken": "public",
                "providerSpecificData": {},
            }),
            Err(e) => return Err(e),
        };

    let psd = connection
        .get("providerSpecificData")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let stored_api_key = connection
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let access_token = connection
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let api_key = if !stored_api_key.is_empty() {
        stored_api_key.clone()
    } else {
        access_token.clone()
    };
    let api_type = psd
        .get("apiType")
        .and_then(Value::as_str)
        .unwrap_or("chat")
        .to_string();

    let plan = build_target_plan(
        &provider,
        &model,
        kind,
        entry.as_ref(),
        &connection,
        &psd,
        &api_type,
        &stored_api_key,
        &access_token,
    )?;

    Ok(ResolvedChatTarget {
        provider,
        model,
        url: plan.url,
        api_key,
        access_token,
        api_type,
        native_format: plan.native_format,
        headers: plan.headers,
        auth: plan.auth,
        force_stream: plan.force_stream,
        base_override: plan.base_override,
        connection: Some(connection),
        deployment: plan.deployment,
        combo_member: None,
    })
}

/// Apply resolved headers to a reqwest builder (invalid header
/// names/values from catalog data are skipped, never panicked on).
fn apply_headers(
    mut request: reqwest::RequestBuilder,
    headers: &[(String, String)],
) -> reqwest::RequestBuilder {
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            axum::http::HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            request = request.header(name, value);
        }
    }
    request
}

async fn send_openai_compat_chat(
    client: &reqwest::Client,
    target: &ResolvedChatTarget,
    body: &Value,
) -> Result<reqwest::Response, reqwest::Error> {
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let mut headers = target.send_headers(stream);
    if target.provider == "openrouter"
        && !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("http-referer"))
    {
        headers.push((
            "HTTP-Referer".to_string(),
            "https://openproxy.local".to_string(),
        ));
        headers.push(("X-Title".to_string(), "OpenProxy".to_string()));
    }
    apply_headers(client.post(&target.url).json(body), &headers)
        .send()
        .await
}

fn v1_target_auth_expired(status: u16) -> bool {
    status == 401 || status == 403
}

async fn send_anthropic_native_chat(
    client: &reqwest::Client,
    target: &ResolvedChatTarget,
    claude_body: &Value,
) -> Result<reqwest::Response, reqwest::Error> {
    let stream = claude_body
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // Legacy anthropic / anthropic-compatible behavior: send both
    // x-api-key and Bearer (third-party gateways read either). Catalog
    // claude-format providers follow their auth descriptor exactly.
    let legacy_both = target.provider == "anthropic"
        || openproxy_core::constants::is_anthropic_compatible_provider(&target.provider);
    let headers = if legacy_both {
        let mut headers = target.headers.clone();
        headers.push(("x-api-key".to_string(), target.api_key.clone()));
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("anthropic-version"))
        {
            headers.push(("anthropic-version".to_string(), "2023-06-01".to_string()));
        }
        headers.push(("Content-Type".to_string(), "application/json".to_string()));
        if !target.api_key.is_empty() {
            headers.push((
                "Authorization".to_string(),
                format!("Bearer {}", target.api_key),
            ));
        }
        if stream {
            headers.push(("Accept".to_string(), "text/event-stream".to_string()));
        }
        headers
    } else {
        target.send_headers(stream)
    };
    apply_headers(client.post(&target.url).json(claude_body), &headers)
        .send()
        .await
}

/// Oracle `DefaultExecutor.transformRequest` quirks for openai-format
/// upstreams: drop `client_metadata` where the catalog declares
/// `quirks.dropClientMetadata`, strip `stream_options` on
/// non-streaming requests, iFlow usage injection, GitHub Copilot
/// token-field rename. Reasoning-content injection and
/// param-support stripping stay with the translator layer.
fn transform_openai_body(target: &ResolvedChatTarget, body: &Value, stream: bool) -> Value {
    let mut out = body.clone();
    let Some(obj) = out.as_object_mut() else {
        return out;
    };
    let drop_metadata = catalog_entry(&target.provider)
        .and_then(|e| e.get("quirks").cloned())
        .and_then(|q| q.get("dropClientMetadata").and_then(Value::as_bool))
        .unwrap_or(false);
    if drop_metadata {
        obj.remove("client_metadata");
    }
    if !stream {
        obj.remove("stream_options");
    }
    if target.provider == "iflow" && stream && !obj.contains_key("stream_options") {
        obj.insert("stream_options".to_string(), json!({"include_usage": true}));
    }
    if target.provider == "github" {
        let model = target.model.to_lowercase();
        if (model.contains("gpt-5")
            || model.starts_with("o1")
            || model.starts_with("o3")
            || model.starts_with("o4"))
            && obj.contains_key("max_tokens")
        {
            if let Some(max) = obj.remove("max_tokens") {
                obj.insert("max_completion_tokens".to_string(), max);
            }
        }
        if obj.get("reasoning_effort").and_then(Value::as_str) == Some("none") {
            obj.remove("reasoning_effort");
        }
    }
    out
}

/// Unwrap the Cline `{success, data:{...completion}}` envelope where
/// the catalog declares `quirks.clineEnvelope` (oracle
/// `unwrapClineEnvelope`); no-op otherwise.
fn unwrap_cline_envelope(target: &ResolvedChatTarget, payload: Value) -> Value {
    if matches!(target.provider.as_str(), "cline" | "clinepass") {
        if let Some(data) = payload.get("data") {
            if data.get("choices").is_some() {
                return data.clone();
            }
        }
    }
    payload
}

/// Aggregate OpenAI `chat.completion.chunk` values into one
/// `chat.completion` (force-stream collection, translated-stream
/// collection for non-streaming clients).
fn aggregate_chat_chunks(chunks: &[Value], model: &str) -> Value {
    let mut id = "chatcmpl-collected".to_string();
    let mut created = 0i64;
    let mut out_model = model.to_string();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut finish: Option<String> = None;
    let mut usage: Option<Value> = None;
    // tool_calls merged by index: (id, name, arguments)
    let mut tools: Vec<(String, String, String)> = Vec::new();
    for chunk in chunks {
        if let Some(v) = chunk.get("id").and_then(Value::as_str) {
            if !v.is_empty() {
                id = v.to_string();
            }
        }
        if let Some(v) = chunk.get("created").and_then(Value::as_i64) {
            created = v;
        }
        if let Some(v) = chunk.get("model").and_then(Value::as_str) {
            if !v.is_empty() {
                out_model = v.to_string();
            }
        }
        if let Some(u) = chunk.get("usage") {
            if !u.is_null() {
                usage = Some(u.clone());
            }
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        else {
            continue;
        };
        if let Some(f) = choice.get("finish_reason").and_then(Value::as_str) {
            finish = Some(f.to_string());
        }
        let delta = choice
            .get("delta")
            .or_else(|| choice.get("message"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            content.push_str(text);
        }
        if let Some(text) = delta.get("reasoning_content").and_then(Value::as_str) {
            reasoning.push_str(text);
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                while tools.len() <= index {
                    tools.push((String::new(), String::new(), String::new()));
                }
                if let Some(v) = call.get("id").and_then(Value::as_str) {
                    if !v.is_empty() {
                        tools[index].0 = v.to_string();
                    }
                }
                if let Some(function) = call.get("function") {
                    if let Some(v) = function.get("name").and_then(Value::as_str) {
                        if !v.is_empty() {
                            tools[index].1 = v.to_string();
                        }
                    }
                    if let Some(v) = function.get("arguments").and_then(Value::as_str) {
                        tools[index].2.push_str(v);
                    }
                }
            }
        }
    }
    let mut message = json!({"role": "assistant", "content": content});
    if !reasoning.is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    if !tools.is_empty() {
        message["tool_calls"] = Value::Array(
            tools
                .iter()
                .enumerate()
                .map(|(index, (id, name, arguments))| {
                    json!({
                        "index": index,
                        "id": if id.is_empty() { format!("call_{index}") } else { id.clone() },
                        "type": "function",
                        "function": {"name": name, "arguments": arguments},
                    })
                })
                .collect(),
        );
        if finish.is_none() {
            finish = Some("tool_calls".to_string());
        }
    }
    json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": out_model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": finish.unwrap_or_else(|| "stop".to_string()),
        }],
        "usage": usage.unwrap_or_else(|| json!({
            "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0
        })),
    })
}

/// Parse an SSE body (`data:` lines) into JSON chunk values.
fn parse_sse_chunks(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let Some(payload) = line.strip_prefix("data:") else {
            continue;
        };
        let payload = payload.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        if let Ok(value) = openproxy_core::json_depth::parse_guarded_json_str(payload) {
            out.push(value);
        }
    }
    out
}

/// Boxed behind a single non-inlined boundary (round 38 binary
/// trim, same pattern as `precise_dispatch::precise_chat_attempt`):
/// as a plain `async fn` awaited from handlers in several
/// codegen units, LLVM cloned its ~47 KB `poll` state machine
/// 7 times in the release binary (`nm -S` on
/// `libopenproxy_server.rlib`: 286,431 B total). The wrapper
/// leaves one copy reached through the vtable; callers hold
/// only the box. Behavior is unchanged (same future, driven
/// and dropped by the caller) at the cost of one heap
/// allocation per call, on a path that already does upstream
/// HTTP / DB work.
#[inline(never)]
fn refresh_v1_target_connection<'a>(
    state: &'a AppState,
    target: &'a mut ResolvedChatTarget,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, String>> + Send + 'a>> {
    Box::pin(refresh_v1_target_connection_inner(state, target))
}

async fn refresh_v1_target_connection_inner(
    state: &AppState,
    target: &mut ResolvedChatTarget,
) -> Result<bool, String> {
    let Some(conn) = target.connection.clone() else {
        return Ok(false);
    };
    let provider = target.provider.as_str();
    let auth_type = conn.get("authType").and_then(Value::as_str).unwrap_or("");
    let is_oauth = auth_type == "oauth";
    let refreshable = is_oauth
        || matches!(
            provider,
            "claude"
                | "codex"
                | "github"
                | "gemini-cli"
                | "antigravity"
                | "grok-cli"
                | "iflow"
                | "minimax-code"
                | "minimax-code-global"
                | "kiro"
        );
    if !refreshable || conn.get("refreshToken").and_then(Value::as_str).is_none() {
        return Ok(false);
    }
    let updated = match provider {
        "claude" => crate::usage_routes::refresh_claude_oauth_connection(state, &conn).await?,
        "codex" => crate::usage_routes::refresh_codex_oauth_connection(state, &conn).await?,
        "github" => crate::usage_routes::refresh_github_oauth_connection(state, &conn).await?,
        "gemini-cli" => {
            crate::usage_routes::refresh_google_oauth_connection(
                state,
                &conn,
                "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com",
                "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",
            )
            .await?
        }
        "antigravity" => {
            crate::usage_routes::refresh_google_oauth_connection(
                state,
                &conn,
                "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com",
                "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",
            )
            .await?
        }
        "grok-cli" => crate::usage_routes::refresh_xai_oauth_connection(state, &conn).await?,
        "iflow" => crate::usage_routes::refresh_iflow_oauth_connection(state, &conn).await?,
        "minimax-code" | "minimax-code-global" => {
            crate::usage_routes::refresh_minimax_code_oauth_connection(state, &conn, provider)
                .await?
        }
        "kiro" => crate::usage_routes::refresh_kiro_oauth_connection(state, &conn).await?,
        _ => return Ok(false),
    };
    if let Some(tok) = updated
        .get("accessToken")
        .and_then(Value::as_str)
        .or_else(|| updated.get("apiKey").and_then(Value::as_str))
    {
        if !tok.trim().is_empty() {
            target.api_key = tok.trim().to_string();
        }
    }
    target.connection = Some(updated);
    Ok(true)
}

/// POST /v1/chat/completions — real subset: OpenAI-compatible
/// upstreams (plus openai/deepseek/groq/openrouter) resolved from the
/// request `model` (`provider/model`, combo name, or model alias),
/// using the first active connection for that provider. Non-streaming
/// requests are proxied as JSON; `stream:true` requests are proxied
/// as SSE passthrough. All other providers keep an explicit 501 —
/// no fake success, no JS fallback.
pub async fn v1_post_chat(
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(body): Json<Value>,
) -> Response {
    let requested = match v1_str(&body, "model") {
        Some(m) => m.to_string(),
        None => return v1_chat_error(StatusCode::BAD_REQUEST, "Missing model"),
    };
    // Oracle handleChat (chat.js:58-59,90-100): strip the Claude Code
    // `[1m]` context marker, then per-key access enforcement on the
    // requested target before bypass/combo expansion/credentials.
    let requested = openproxy_core::models_markers::strip_model_context_marker(&requested).model;
    if let Some(denied) = key_access::enforce_key_access(
        &state.store,
        &headers,
        key_access::query_key_owned(&uri).as_deref(),
        &requested,
    ) {
        return denied;
    }
    let messages = body.get("messages").cloned().unwrap_or(Value::Null);
    let is_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    if !is_stream && !messages.is_array() {
        return v1_chat_error(StatusCode::BAD_REQUEST, "messages is required");
    }
    if is_stream && !messages.is_array() {
        return v1_chat_error(StatusCode::BAD_REQUEST, "messages is required");
    }
    // Simulation (mock) mode: after key-access/messages checks,
    // before credential resolution (mock works with no credentials).
    if let Some(resp) = mock_routes::simulated_chat_response(&state, &requested, &body) {
        return resp;
    }

    // In-request next-account rotation via the shared driver
    // (oracle chat.js:268-390 + combo.js member advance). Key
    // access was enforced once above on the requested target.
    let state = state.clone();
    let body = std::sync::Arc::new(body);
    run_v1_rotation(
        state.store.clone(),
        &requested,
        V1TargetKind::Chat,
        v1_chat_error,
        v1::cors_headers_chat(),
        RotationExhausted::Chat503,
        move |target| {
            let state = state.clone();
            let body = body.clone();
            async move {
                let mut attempt_body = (*body).clone();
                if let Some(obj) = attempt_body.as_object_mut() {
                    obj.insert("model".to_string(), Value::String(target.model.clone()));
                }
                v1_chat_attempt(&state, target, attempt_body, is_stream).await
            }
        },
    )
    .await
}

/// One attempt's outcome for the rotation driver.
/// `AccountFallback`: fallback-eligible upstream failure
/// (`checkFallbackError.shouldFallback`), account already marked
/// unavailable — try the next account (then next combo member).
/// `MemberFallback`: request-scoped/local failure that must not
/// lock or rotate accounts, but a combo advances to its next
/// member (oracle combo.js: requestScoped / no-fallback branch).
/// `response` is the materialized error to return if nothing
/// further is available; `error` its upstream text (`lastError`).
/// A streamed success is always `Done` — rotation never happens
/// after the first byte/status is committed to the client;
/// streamed error statuses are materialized before deciding.
enum ChatAttempt {
    Done(Response),
    AccountFallback { response: Response, error: String },
    MemberFallback { response: Response, error: String },
}

impl ChatAttempt {
    /// Wrap a finished response. `should_fallback` (from
    /// `record_account_outcome`) rotates accounts; otherwise a
    /// 4xx request-scoped status (checkFallbackError
    /// `requestScoped`: 400-499 minus 401/402/403/429) or a local
    /// 5xx (translation/config/501) advances only the combo
    /// member. Success and other statuses are `Done`.
    /// Local (non-upstream) error: never locks/rotates the
    /// account; combo members may still advance.
    fn local_error(status: StatusCode, message: &str) -> Self {
        ChatAttempt::from_response(v1_chat_error(status, message), false, message.to_string())
    }

    fn from_response(response: Response, should_fallback: bool, error: String) -> Self {
        if should_fallback {
            return ChatAttempt::AccountFallback { response, error };
        }
        let status = response.status().as_u16();
        let request_scoped =
            (400..500).contains(&status) && !matches!(status, 401 | 402 | 403 | 429);
        if request_scoped || status >= 500 {
            ChatAttempt::MemberFallback { response, error }
        } else {
            ChatAttempt::Done(response)
        }
    }
}

/// Exhausted-rotation status policy per oracle handler family.
#[derive(Clone, Copy)]
enum RotationExhausted {
    /// handleChat (chat/messages/responses): always 503
    /// (chat.js:286).
    Chat503,
    /// embeddings/images/audio/systemone: `lastStatus ||
    /// lastErrorCode || 503` (embeddings.js:109, tts.js:98,
    /// stt.js:94, imageGeneration.js:126, systemone.js:101).
    LastStatus,
}

/// Shared in-request rotation driver (oracle `while (true)` +
/// `excludeConnectionIds` in every `src/sse/handlers/*.js`, wrapped
/// by `handleComboChat` for combos): resolve a target excluding
/// tried accounts/members, run one attempt, and on
/// account-fallback exclude that connection and re-resolve (same
/// combo member's next account first, then the next member — the
/// resolver's member order gives this), on member-fallback
/// exclude the combo member (non-combo: return as-is). Bounded:
/// every iteration excludes one more account or member (cap 128).
/// Exhaustion returns the oracle all-locked `unavailableResponse`
/// (retry-after + last upstream error), except a request-scoped
/// member failure is handed back verbatim when no member remains
/// (combo.js `requestScopedResult`), and a plain resolution error
/// after attempts returns the last upstream response.
#[allow(clippy::too_many_arguments)]
async fn run_v1_rotation<F, Fut>(
    store: std::sync::Arc<openproxy_db::sqlite_store::SqliteStore>,
    requested: &str,
    kind: V1TargetKind,
    plain_error: fn(StatusCode, &str) -> Response,
    cors: Value,
    exhausted: RotationExhausted,
    mut attempt: F,
) -> Response
where
    F: FnMut(ResolvedChatTarget) -> Fut,
    Fut: std::future::Future<Output = ChatAttempt>,
{
    let mut exclude_ids: Vec<String> = Vec::new();
    let mut exclude_members: Vec<String> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;
    let mut last_response: Option<Response> = None;
    let mut request_scoped_response: Option<Response> = None;
    loop {
        let target = match resolve_v1_target_excluding_members(
            &store,
            requested,
            kind,
            &exclude_ids,
            &exclude_members,
        ) {
            Ok(t) => t,
            Err(e) => {
                let tried = !exclude_ids.is_empty() || !exclude_members.is_empty();
                return match e {
                    TargetError::AllLocked(mut locked) => {
                        if let Some(error) = last_error.filter(|e| !e.is_empty()) {
                            locked.last_error = Some(error);
                        }
                        let status = match exhausted {
                            RotationExhausted::Chat503 => StatusCode::SERVICE_UNAVAILABLE,
                            RotationExhausted::LastStatus => last_status
                                .or(locked.last_error_code)
                                .and_then(|n| StatusCode::from_u16(n).ok())
                                .unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                        };
                        locked.into_response_with_status(status, cors)
                    }
                    TargetError::Plain(status, message) => {
                        if !tried {
                            plain_error(status, &message)
                        } else if let Some(resp) = request_scoped_response {
                            resp
                        } else {
                            last_response.unwrap_or_else(|| plain_error(status, &message))
                        }
                    }
                };
            }
        };
        let conn_id = target
            .connection
            .as_ref()
            .and_then(|c| c.get("id"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let combo_member = target.combo_member.clone();
        match attempt(target).await {
            ChatAttempt::Done(resp) => return resp,
            ChatAttempt::AccountFallback { response, error } => match conn_id {
                Some(id)
                    if !exclude_ids.contains(&id)
                        && exclude_ids.len() + exclude_members.len() < 128 =>
                {
                    last_status = Some(response.status().as_u16());
                    exclude_ids.push(id);
                    last_error = Some(error);
                    last_response = Some(response);
                }
                _ => return response,
            },
            ChatAttempt::MemberFallback { response, error } => match combo_member {
                Some(member)
                    if !exclude_members.contains(&member)
                        && exclude_ids.len() + exclude_members.len() < 128 =>
                {
                    let status = response.status().as_u16();
                    if last_status.is_none() {
                        last_status = Some(status);
                    }
                    if (400..500).contains(&status)
                        && !matches!(status, 401 | 402 | 403 | 429)
                        && request_scoped_response.is_none()
                    {
                        request_scoped_response = Some(response);
                    } else {
                        last_response = Some(response);
                    }
                    exclude_members.push(member);
                    last_error = Some(error);
                }
                _ => return response,
            },
        }
    }
}

/// OpenAI-compatible chat attempt (openai/deepseek/groq/openrouter
/// and openai-compatible nodes): JSON proxy, or SSE passthrough
/// for `stream:true` successes. Streamed error statuses are
/// materialized (body read before any byte is committed) so the
/// rotation loop can decide on the real error text.
async fn v1_post_chat_openai_compat(
    state: &AppState,
    target: ResolvedChatTarget,
    body: &Value,
    is_stream: bool,
) -> ChatAttempt {
    let client = match shared_http_client(120) {
        Ok(c) => c,
        Err(e) => {
            return ChatAttempt::local_error(StatusCode::INTERNAL_SERVER_ERROR, &e);
        }
    };
    let mut target = target;
    // Catalog forceStream providers only stream upstream; collect
    // the SSE into a JSON completion for non-streaming clients.
    let upstream_stream = is_stream || target.force_stream;
    let mut upstream_body = transform_openai_body(&target, body, upstream_stream);
    if let Some(obj) = upstream_body.as_object_mut() {
        obj.insert("stream".to_string(), Value::Bool(upstream_stream));
    }
    let body = &upstream_body;
    let mut upstream = match send_openai_compat_chat(&client, &target, body).await {
        Ok(r) => r,
        Err(e) => {
            // Oracle chatCore: transport failure is a 502 result,
            // which markAccountUnavailable locks (transient cooldown).
            let error = e.to_string();
            let should_fallback = record_account_outcome(&state.store, &target, 502, &error);
            return ChatAttempt::from_response(
                v1_chat_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("Upstream request failed: {e}"),
                ),
                should_fallback,
                error,
            );
        }
    };
    if v1_target_auth_expired(upstream.status().as_u16()) {
        if let Ok(true) = refresh_v1_target_connection(state, &mut target).await {
            if let Ok(retry) = send_openai_compat_chat(&client, &target, body).await {
                if retry.status().is_success() {
                    upstream = retry;
                }
            }
        }
    }

    let status_code = upstream.status().as_u16();
    let status = StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY);
    if is_stream && (200..300).contains(&status_code) {
        // Status is known before the body streams: mark/clear now.
        record_account_outcome(&state.store, &target, status_code, "");
        let body = axum::body::Body::from_stream(upstream.bytes_stream());
        let mut resp = (status, body).into_response();
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        if let Some(map) = v1::cors_headers_chat().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        return ChatAttempt::Done(resp);
    }

    // Non-streaming, or a streamed error status (materialized so
    // rotation can run on the error text before committing).
    let text = match read_text_capped(upstream, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(t) => t,
        Err(e) => {
            // Body read failed before any byte was committed:
            // transport fault, rotate like a 502 result.
            let error = e.to_string();
            let should_fallback = record_account_outcome(&state.store, &target, 502, &error);
            return ChatAttempt::from_response(
                v1_chat_error(StatusCode::BAD_GATEWAY, &error),
                should_fallback,
                error,
            );
        }
    };
    let payload: Value = match openproxy_core::json_depth::parse_guarded_json_str(&text) {
        Ok(v) => unwrap_cline_envelope(&target, v),
        Err(_) => {
            if (200..300).contains(&status_code) {
                // Force-stream upstream answered SSE to a
                // non-streaming client: collect into a completion.
                let chunks = parse_sse_chunks(&text);
                if chunks.is_empty() {
                    return ChatAttempt::local_error(
                        StatusCode::BAD_GATEWAY,
                        "Upstream returned a non-JSON response",
                    );
                }
                aggregate_chat_chunks(&chunks, &target.model)
            } else {
                json!({"error": text.clone()})
            }
        }
    };
    let should_fallback = record_account_outcome(&state.store, &target, status_code, &text);
    let mut resp = (status, Json(payload.clone())).into_response();
    if let Some(map) = v1::cors_headers_chat().as_object() {
        resp.headers_mut().extend(cors_headers(map));
    }
    record_v1_usage(
        &state.store,
        &target,
        &payload,
        status,
        "/v1/chat/completions",
    );
    ChatAttempt::from_response(resp, should_fallback, text)
}

/// Deployment-provider chat (B3): build the upstream plan via
/// `executors_deployment::build_chat_request` (precise 400 on
/// missing per-connection config), POST it, translate the reply via
/// `translate_chat_response`. OpenAI-compatible deployment
/// providers (completions/modal/predibase) stream SSE passthrough;
/// force_non_stream providers (nlpcloud/enally) get a synthesized
/// OpenAI SSE stream from the single completion when the client
/// asked for `stream:true`.
async fn v1_post_chat_deployment(
    state: &AppState,
    target: &ResolvedChatTarget,
    body: Value,
    is_stream: bool,
) -> ChatAttempt {
    let connection = target.connection.clone().unwrap_or_else(|| json!({}));
    let credentials = json!({
        "apiKey": connection.get("apiKey").cloned().unwrap_or(Value::Null),
        "accessToken": connection.get("accessToken").cloned().unwrap_or(Value::Null),
        "providerSpecificData": connection
            .get("providerSpecificData")
            .cloned()
            .unwrap_or_else(|| json!({})),
    });
    let plan = match openproxy_providers::executors_deployment::build_chat_request(
        &target.provider,
        &target.model,
        &body,
        &credentials,
    ) {
        Ok(plan) => plan,
        Err(e) => return ChatAttempt::local_error(StatusCode::BAD_REQUEST, &e),
    };
    let client = match shared_http_client(120) {
        Ok(c) => c,
        Err(e) => {
            return ChatAttempt::local_error(StatusCode::INTERNAL_SERVER_ERROR, &e);
        }
    };
    let mut request = client.post(&plan.url).json(&plan.body);
    for (name, value) in &plan.headers {
        request = request.header(name, value);
    }
    let upstream = match request.send().await {
        Ok(r) => r,
        Err(e) => {
            let error = e.to_string();
            let should_fallback = record_account_outcome(&state.store, target, 502, &error);
            return ChatAttempt::from_response(
                v1_chat_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("Upstream request failed: {e}"),
                ),
                should_fallback,
                error,
            );
        }
    };
    let status_code = upstream.status().as_u16();
    let status = StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY);

    // Streaming passthrough for OpenAI-compatible deployment upstreams.
    if is_stream && !plan.force_non_stream && (200..300).contains(&status_code) {
        record_account_outcome(&state.store, target, status_code, "");
        let mut resp = (
            status,
            axum::body::Body::from_stream(upstream.bytes_stream()),
        )
            .into_response();
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        if let Some(map) = v1::cors_headers_chat().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        return ChatAttempt::Done(resp);
    }

    let text = match read_text_capped(upstream, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(t) => t,
        Err(e) => {
            // Body read failed before any byte was committed:
            // transport fault, rotate like a 502 result.
            let error = e.to_string();
            let should_fallback = record_account_outcome(&state.store, target, 502, &error);
            return ChatAttempt::from_response(
                v1_chat_error(StatusCode::BAD_GATEWAY, &error),
                should_fallback,
                error,
            );
        }
    };
    let payload: Value = match openproxy_core::json_depth::parse_guarded_json_str(&text) {
        Ok(v) => v,
        Err(_) => {
            if (200..300).contains(&status_code) {
                return ChatAttempt::local_error(
                    StatusCode::BAD_GATEWAY,
                    "Upstream returned a non-JSON response",
                );
            }
            json!({"error": text.clone()})
        }
    };
    let should_fallback = record_account_outcome(&state.store, target, status_code, &text);
    if !(200..300).contains(&status_code) {
        let mut resp = (status, Json(payload)).into_response();
        if let Some(map) = v1::cors_headers_chat().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        return ChatAttempt::from_response(resp, should_fallback, text);
    }
    let translated = match openproxy_providers::executors_deployment::translate_chat_response(
        &target.provider,
        &target.model,
        &payload,
    ) {
        Ok(v) => v,
        Err(e) => return ChatAttempt::local_error(StatusCode::BAD_GATEWAY, &e),
    };
    record_v1_usage(
        &state.store,
        target,
        &translated,
        status,
        "/v1/chat/completions",
    );
    if is_stream {
        // force_non_stream: synthesize OpenAI SSE from the completion.
        let sse = synthesize_chat_sse(&translated, &target.model);
        let mut resp = (StatusCode::OK, sse).into_response();
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        if let Some(map) = v1::cors_headers_chat().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        return ChatAttempt::Done(resp);
    }
    let mut resp = (status, Json(translated)).into_response();
    if let Some(map) = v1::cors_headers_chat().as_object() {
        resp.headers_mut().extend(cors_headers(map));
    }
    ChatAttempt::Done(resp)
}

/// Synthesize an OpenAI `chat.completion.chunk` SSE stream from a
/// non-streaming completion (role chunk, content/tool_calls chunk,
/// finish chunk, `[DONE]`).
fn synthesize_chat_sse(completion: &Value, model: &str) -> String {
    let id = completion
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("chatcmpl-deployment");
    let created = completion
        .get("created")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let choice = completion
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let message = choice.get("message").cloned().unwrap_or_else(|| json!({}));
    let finish = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("stop");
    let chunk = |delta: Value, finish_reason: Value| {
        json!({
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": completion.get("model").and_then(Value::as_str).unwrap_or(model),
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
        })
    };
    let mut out = String::new();
    let mut push = |v: &Value| {
        out.push_str(&format!(
            "data: {}\n\n",
            serde_json::to_string(v).unwrap_or_default()
        ));
    };
    push(&chunk(
        json!({"role": "assistant", "content": ""}),
        Value::Null,
    ));
    let content = match message.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    };
    let mut delta = json!({});
    if !content.is_empty() {
        delta["content"] = json!(content);
    }
    if let Some(tool_calls) = message.get("tool_calls") {
        delta["tool_calls"] = tool_calls.clone();
    }
    if delta.as_object().is_some_and(|o| !o.is_empty()) {
        push(&chunk(delta, Value::Null));
    }
    push(&chunk(json!({}), json!(finish)));
    out.push_str("data: [DONE]\n\n");
    out
}

/// Anthropic-native chat: translate the incoming OpenAI request to
/// Claude Messages format, POST to `target.url` with
/// `x-api-key`/`anthropic-version`, then translate the Claude response
/// back to OpenAI shape. Non-streaming uses `translate_claude_non_streaming`;
/// streaming uses the staged `claude_to_open_ai_response` chunk converter
/// over the upstream SSE. Upstream errors pass through as JSON when
/// parseable, else wrapped.
async fn v1_post_chat_anthropic_native(
    state: &AppState,
    target: &mut ResolvedChatTarget,
    body: Value,
    is_stream: bool,
) -> ChatAttempt {
    let claude_body =
        match openproxy_translate::openai::openai_to_claude_request::openai_to_claude_request(
            &json!(target.model),
            &body,
            &Value::Bool(is_stream),
            &json!({}),
        ) {
            Ok(v) => v,
            Err(e) => {
                return ChatAttempt::local_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("OpenAI→Claude request translation failed: {e}"),
                );
            }
        };

    let client = match shared_http_client(120) {
        Ok(c) => c,
        Err(e) => {
            return ChatAttempt::local_error(StatusCode::INTERNAL_SERVER_ERROR, &e);
        }
    };
    let mut upstream = match send_anthropic_native_chat(&client, target, &claude_body).await {
        Ok(r) => r,
        Err(e) => {
            let error = e.to_string();
            let should_fallback = record_account_outcome(&state.store, target, 502, &error);
            return ChatAttempt::from_response(
                v1_chat_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("Upstream request failed: {e}"),
                ),
                should_fallback,
                error,
            );
        }
    };
    if v1_target_auth_expired(upstream.status().as_u16()) {
        if let Ok(true) = refresh_v1_target_connection(state, target).await {
            if let Ok(retry) = send_anthropic_native_chat(&client, target, &claude_body).await {
                if retry.status().is_success() {
                    upstream = retry;
                }
            }
        }
    }

    let status_code = upstream.status().as_u16();
    let status = StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY);

    if is_stream && (200..300).contains(&status_code) {
        record_account_outcome(&state.store, target, status_code, "");
        // Streaming: translate Claude SSE (`event:`/`data:` lines) to
        // OpenAI chat.completion.chunk SSE using the staged
        // `claude_to_open_ai_response` converter (same staged contract as
        // the 9Router oracle `translator/response/claude-to-openai.js`:
        // `(chunk, state, {now}) -> {response, state}`).
        let out = anthropic_stream_to_openai_sse(
            upstream.bytes_stream(),
            target.clone(),
            state.store.clone(),
        );
        let mut resp = (StatusCode::OK, axum::body::Body::from_stream(out)).into_response();
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        if let Some(map) = v1::cors_headers_chat().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        return ChatAttempt::Done(resp);
    }

    let text = match read_text_capped(upstream, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(t) => t,
        Err(e) => {
            // Body read failed before any byte was committed:
            // transport fault, rotate like a 502 result.
            let error = e.to_string();
            let should_fallback = record_account_outcome(&state.store, target, 502, &error);
            return ChatAttempt::from_response(
                v1_chat_error(StatusCode::BAD_GATEWAY, &error),
                should_fallback,
                error,
            );
        }
    };
    let payload: Value = match openproxy_core::json_depth::parse_guarded_json_str(&text) {
        Ok(v) => v,
        Err(_) => {
            if (200..300).contains(&status_code) {
                return ChatAttempt::local_error(
                    StatusCode::BAD_GATEWAY,
                    "Upstream returned a non-JSON response",
                );
            }
            json!({"error": text.clone()})
        }
    };
    let should_fallback = record_account_outcome(&state.store, target, status_code, &text);

    let final_payload = if (200..300).contains(&status_code) {
        // `translateNonStreamingResponse(body, targetFormat, sourceFormat)`
        // in the 9Router oracle
        // (`open-sse/handlers/chatCore/nonStreamingHandler.js:18,79`):
        // `targetFormat` = the upstream/provider format this body arrived in
        // (here `claude`), `sourceFormat` = the client-facing format
        // (/v1/chat/completions speaks OpenAI). With `(target="claude",
        // source="openai")` the gateway dispatcher runs
        // `translate_claude_non_streaming`, which converts a Claude
        // Messages body (content blocks, stop_reason, input/output_tokens
        // usage) into an OpenAI chat.completion
        // (`crates/gateway/src/chat_core.rs:2586`). The reverse argument
        // order would instead hit `openai_completion_to_claude_message`
        // (`crates/translate/src/shared/concerns_engine.rs:3019`), which
        // no-ops on bodies without `choices[0]` — i.e. a no-op for genuine
        // Claude bodies.
        match openproxy_gateway::chat_core::translate_non_streaming_response(
            &payload,
            &json!("claude"),
            &json!("openai"),
            None,
        ) {
            Ok(v) => v,
            Err(e) => {
                return ChatAttempt::local_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("Claude→OpenAI response translation failed: {e}"),
                );
            }
        }
    } else {
        payload
    };

    let mut resp = (status, Json(final_payload.clone())).into_response();
    if let Some(map) = v1::cors_headers_chat().as_object() {
        resp.headers_mut().extend(cors_headers(map));
    }
    record_v1_usage(
        &state.store,
        target,
        &final_payload,
        status,
        "/v1/chat/completions",
    );
    ChatAttempt::from_response(resp, should_fallback, text)
}

/// Build the `entropy` argument for the staged Claude→OpenAI chunk
/// converter. The port reads `entropy.now` eagerly (mirroring the oracle
/// wrapper's `Date.now()` capture); we pass the current wall-clock.
fn anthropic_now_entropy() -> Value {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    json!({ "now": now_ms })
}

/// Translate a Claude Messages SSE stream to OpenAI
/// `chat.completion.chunk` SSE, feeding each `data:` JSON event through
/// the staged `claude_to_open_ai_response` converter (same contract as the
/// 9Router oracle `translator/response/claude-to-openai.js`). Each
/// converter output chunk is emitted as `data: {json}\n\n`; the stream is
/// terminated with the OpenAI sentinel. Usage is recorded from the final
/// chunk's `usage` when present. A line over
/// [`openproxy_core::upstream_body::MAX_SSE_LINE_BYTES`] ends the
/// body with an error after any frames completed before it,
/// instead of accumulating without bound.
fn anthropic_stream_to_openai_sse(
    upstream: impl Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send + 'static,
    target: ResolvedChatTarget,
    store: std::sync::Arc<openproxy_db::sqlite_store::SqliteStore>,
) -> impl Stream<Item = Result<axum::body::Bytes, std::io::Error>> {
    use futures_util::stream::StreamExt as _;
    struct State {
        src: futures_util::stream::BoxStream<'static, Result<bytes::Bytes, reqwest::Error>>,
        buffer: SseLineBuffer,
        conv_state: Value,
        usage: Option<Value>,
        pending_out: String,
        pending_error: Option<String>,
        done: bool,
        target: ResolvedChatTarget,
        store: std::sync::Arc<openproxy_db::sqlite_store::SqliteStore>,
    }
    /// One SSE line; returns true on the `[DONE]` sentinel.
    fn process_line(
        line: &str,
        conv_state: &mut Value,
        usage: &mut Option<Value>,
        out: &mut String,
        target: &ResolvedChatTarget,
        store: &openproxy_db::sqlite_store::SqliteStore,
    ) -> bool {
        let line = line.trim();
        if !line.starts_with("data:") {
            return false;
        }
        let payload_str = line[5..].trim();
        if payload_str.is_empty() {
            return false;
        }
        if payload_str == "[DONE]" {
            out.push_str("data: [DONE]\n\n");
            if let Some(u) = usage.as_ref() {
                record_v1_usage_synth(store, target, u, StatusCode::OK, "/v1/chat/completions");
            }
            return true;
        }
        let chunk: Value = match openproxy_core::json_depth::parse_guarded_json_str(payload_str) {
            Ok(v) => v,
            Err(_) => return false,
        };
        let translated =
            match openproxy_translate::claude::claude_to_openai_response::claude_to_open_ai_response(
                &chunk,
                conv_state,
                &anthropic_now_entropy(),
            ) {
                Ok(v) => v,
                Err(_) => return false,
            };
        *conv_state = translated.get("state").cloned().unwrap_or(Value::Null);
        let response = translated.get("response").cloned().unwrap_or(Value::Null);
        let items: Vec<Value> = match response {
            Value::Array(a) => a,
            Value::Null => Vec::new(),
            other => vec![other],
        };
        for item in items {
            if let Some(u) = item.get("usage") {
                if !u.is_null() {
                    *usage = Some(u.clone());
                }
            }
            if let Ok(s) = serde_json::to_string(&item) {
                out.push_str(&format!("data: {s}\n\n"));
            }
        }
        false
    }
    let state = State {
        src: upstream.boxed(),
        buffer: SseLineBuffer::new(),
        conv_state: json!({}),
        usage: None,
        pending_out: String::new(),
        pending_error: None,
        done: false,
        target,
        store,
    };
    futures_util::stream::unfold(state, |mut st| async move {
        loop {
            if !st.pending_out.is_empty() {
                let out = std::mem::take(&mut st.pending_out);
                return Some((Ok(axum::body::Bytes::from(out)), st));
            }
            if let Some(error) = st.pending_error.take() {
                st.done = true;
                return Some((
                    Err(std::io::Error::new(std::io::ErrorKind::InvalidData, error)),
                    st,
                ));
            }
            if st.done {
                return None;
            }
            match st.src.next().await {
                Some(Ok(bytes)) => {
                    let push = st.buffer.push(&String::from_utf8_lossy(&bytes));
                    let mut sentinel = false;
                    for line in &push.lines {
                        if process_line(
                            line,
                            &mut st.conv_state,
                            &mut st.usage,
                            &mut st.pending_out,
                            &st.target,
                            &st.store,
                        ) {
                            sentinel = true;
                            break;
                        }
                    }
                    if sentinel {
                        // Clean end: anything after [DONE] (even an
                        // oversize line) is not part of the stream.
                        st.done = true;
                    } else if let Some(error) = push.error {
                        st.pending_error = Some(error.to_string());
                    }
                }
                _ => {
                    st.done = true;
                    let mut sentinel = false;
                    match st.buffer.finish() {
                        Ok(Some(rest)) => {
                            sentinel = process_line(
                                &rest,
                                &mut st.conv_state,
                                &mut st.usage,
                                &mut st.pending_out,
                                &st.target,
                                &st.store,
                            );
                        }
                        Ok(None) => {}
                        Err(error) => st.pending_error = Some(error.to_string()),
                    }
                    if !sentinel && st.pending_error.is_none() {
                        st.pending_out.push_str("data: [DONE]\n\n");
                        if let Some(u) = st.usage.as_ref() {
                            record_v1_usage_synth(
                                &st.store,
                                &st.target,
                                u,
                                StatusCode::OK,
                                "/v1/chat/completions",
                            );
                        }
                    }
                }
            }
        }
    })
}

/// Usage recorder for the streaming path (final chunk usage only).
fn record_v1_usage_synth(
    store: &openproxy_db::sqlite_store::SqliteStore,
    target: &ResolvedChatTarget,
    usage: &Value,
    status: StatusCode,
    endpoint: &str,
) {
    let num = |keys: &[&str]| -> f64 {
        keys.iter()
            .find_map(|k| usage.get(*k).and_then(Value::as_f64))
            .unwrap_or(0.0)
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let detail = json!({
        "timestamp": iso_now_ms(now_ms),
        "timestampMs": now_ms,
        "provider": target.provider,
        "model": target.model,
        "connectionId": "",
        "endpoint": endpoint,
        "status": if status.is_success() { "ok" } else { "error" },
        "promptTokens": num(&["prompt_tokens", "input_tokens"]),
        "completionTokens": num(&["completion_tokens", "output_tokens"]),
        "cachedTokens": num(&["cached_tokens", "cache_read_input_tokens"]),
        "cost": 0,
    });
    let _ = usage_routes::record_request_detail(store, &detail);
}

// ---------------------------------------------------------------------------
// Translated-format chat attempts. One generic executor
// (`execute_translated_chat`) sends the translated upstream body and
// converts the reply (JSON, SSE, NDJSON or AWS EventStream) back to
// OpenAI chat shape, preserving the rotation contract: streamed
// error statuses are materialized before deciding, streamed 2xx is
// committed, account outcomes are recorded exactly once per attempt.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum TranslatedKind {
    Responses,
    Ollama,
    Gemini,
    CloudCode,
    CommandCode,
    Kiro,
    BedrockClaude,
    BedrockOpenAi,
}

/// Credential pre-steps that must happen before the upstream send:
/// GitHub Copilot token exchange (executors/github.js
/// `refreshCopilotToken`) and Vertex service-account / ADC token
/// minting (executors/vertex.js `execute`). Failures are precise
/// local errors, never a silent unauthenticated send.
/// Boxed non-inlined boundary (round 38 binary trim): the plain
/// `async fn` poll was cloned into 7 codegen units
/// (98,272 B total in the release rlib). See
/// `refresh_v1_target_connection` for the pattern; behavior is
/// unchanged apart from one allocation per call.
#[inline(never)]
fn prepare_target_credentials<'a>(
    state: &'a AppState,
    target: &'a mut ResolvedChatTarget,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
    Box::pin(prepare_target_credentials_inner(state, target))
}

async fn prepare_target_credentials_inner(
    state: &AppState,
    target: &mut ResolvedChatTarget,
) -> Result<(), String> {
    let _ = state;
    let psd = target
        .connection
        .as_ref()
        .and_then(|c| c.get("providerSpecificData"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    if target.provider == "github" {
        if let Some(copilot) = psd_str(&psd, "copilotToken") {
            target.access_token = copilot.to_string();
            target.api_key = copilot.to_string();
            return Ok(());
        }
        // A stored apiKey is already a Copilot token; only OAuth
        // access tokens need the exchange.
        if !target.stored_api_key().is_empty() {
            return Ok(());
        }
        if target.access_token.is_empty() {
            return Ok(());
        }
        let url = psd_str(&psd, "copilotTokenUrl")
            .map(str::to_string)
            .unwrap_or_else(|| "https://api.github.com/copilot_internal/v2/token".to_string());
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| e.to_string())?;
        let resp = client
            .get(&url)
            .header("Authorization", format!("token {}", target.access_token))
            .header("User-Agent", "GitHubCopilotChat/0.38.0")
            .header("Editor-Version", "vscode/1.110.0")
            .header("Editor-Plugin-Version", "copilot-chat/0.38.0")
            .header("Accept", "application/json")
            .header("x-github-api-version", "2025-04-01")
            .send()
            .await
            .map_err(|e| format!("Copilot token exchange failed: {e}"))?;
        let status = resp.status();
        let payload: Value = read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or_else(|_| json!({}));
        let token = payload
            .get("token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| {
                format!(
                    "Copilot token exchange failed: HTTP {} {}",
                    status.as_u16(),
                    payload.get("message").and_then(Value::as_str).unwrap_or("")
                )
            })?;
        target.access_token = token.to_string();
        target.api_key = token.to_string();
        return Ok(());
    }
    if matches!(target.provider.as_str(), "vertex" | "vertex-partner") {
        let stored = target.stored_api_key().to_string();
        if let Some(sa) =
            openproxy_auth::token_refresh::parse_vertex_sa_json(&json!(stored.clone()))
        {
            let token = mint_vertex_sa_token(&sa, psd_str(&psd, "tokenUrl")).await?;
            target.access_token = token;
            return Ok(());
        }
        if let Ok(adc) = serde_json::from_str::<Value>(&stored) {
            if adc.get("type").and_then(Value::as_str) == Some("authorized_user") {
                let token = refresh_google_adc_token(&adc, psd_str(&psd, "tokenUrl")).await?;
                target.access_token = token;
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Mint a Google OAuth access token from a Vertex service-account
/// JSON (RS256 JWT assertion -> oauth2 token endpoint), oracle
/// `refreshVertexToken` in `services/tokenRefresh.js`.
async fn mint_vertex_sa_token(sa: &Value, token_url: Option<&str>) -> Result<String, String> {
    use base64::Engine as _;
    let client_email = sa
        .get("client_email")
        .and_then(Value::as_str)
        .ok_or("Vertex service account JSON missing client_email")?;
    let private_key = sa
        .get("private_key")
        .and_then(Value::as_str)
        .ok_or("Vertex service account JSON missing private_key")?;
    let token_uri = token_url
        .map(str::to_string)
        .or_else(|| {
            sa.get("token_uri")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "https://oauth2.googleapis.com/token".to_string());
    let now = now_epoch_ms() / 1000;
    let header = json!({"alg": "RS256", "typ": "JWT"});
    let claims = json!({
        "iss": client_email,
        "scope": "https://www.googleapis.com/auth/cloud-platform",
        "aud": token_uri,
        "iat": now,
        "exp": now + 3600,
    });
    let b64 = |v: &Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(v).unwrap_or_default())
    };
    let signing_input = format!("{}.{}", b64(&header), b64(&claims));
    let key = openproxy_auth::rsa_keys::parse_private_key_pem(private_key)
        .map_err(|e| format!("Vertex service account private_key parse failed: {e}"))?;
    let signature = openproxy_auth::rsa_keys::sign_sha256(&key, signing_input.as_bytes())
        .map_err(|e| format!("Vertex JWT signing failed: {e}"))?;
    let jwt = format!(
        "{signing_input}.{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signature)
    );
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(&token_uri)
        .form(&[
            ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
            ("assertion", jwt.as_str()),
        ])
        .send()
        .await
        .map_err(|e| format!("Vertex token mint failed: {e}"))?;
    let status = resp.status();
    let payload: Value = read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_else(|_| json!({}));
    payload
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            format!(
                "Vertex: failed to mint access token from Service Account JSON (HTTP {})",
                status.as_u16()
            )
        })
}

/// Refresh a Google ADC (`authorized_user`) credential, oracle
/// `refreshGoogleToken`.
async fn refresh_google_adc_token(adc: &Value, token_url: Option<&str>) -> Result<String, String> {
    let token_uri = token_url.unwrap_or("https://oauth2.googleapis.com/token");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(token_uri)
        .form(&[
            ("grant_type", "refresh_token"),
            (
                "refresh_token",
                adc.get("refresh_token")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            ),
            (
                "client_id",
                adc.get("client_id").and_then(Value::as_str).unwrap_or(""),
            ),
            (
                "client_secret",
                adc.get("client_secret")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            ),
        ])
        .send()
        .await
        .map_err(|e| format!("Vertex ADC token refresh failed: {e}"))?;
    let status = resp.status();
    let payload: Value = read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_else(|_| json!({}));
    payload
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            format!(
                "Vertex: failed to refresh access token from ADC JSON (HTTP {})",
                status.as_u16()
            )
        })
}

/// Central chat attempt dispatch by resolved wire format. Used by
/// `/v1/chat/completions` (and everything routed through it:
/// messages, api/chat, dashboard chat, translator send) and by the
/// chat-translation leg of `/v1/responses`.
/// Boxed non-inlined boundary (round 38 binary trim): the plain
/// `async fn` poll was cloned into 7 codegen units
/// (263,613 B total in the release rlib). See
/// `refresh_v1_target_connection` for the pattern; behavior is
/// unchanged apart from one allocation per chat attempt.
#[inline(never)]
fn v1_chat_attempt<'a>(
    state: &'a AppState,
    target: ResolvedChatTarget,
    body: Value,
    is_stream: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ChatAttempt> + Send + 'a>> {
    Box::pin(v1_chat_attempt_inner(state, target, body, is_stream))
}

async fn v1_chat_attempt_inner(
    state: &AppState,
    target: ResolvedChatTarget,
    body: Value,
    is_stream: bool,
) -> ChatAttempt {
    let mut target = target;
    if let Err(e) = prepare_target_credentials(state, &mut target).await {
        return ChatAttempt::local_error(StatusCode::BAD_GATEWAY, &e);
    }
    if target.deployment {
        return v1_post_chat_deployment(state, &target, body, is_stream).await;
    }
    match target.native_format.as_str() {
        "anthropic" => v1_post_chat_anthropic_native(state, &mut target, body, is_stream).await,
        "openai-responses" => {
            v1_post_chat_translated(state, target, body, is_stream, TranslatedKind::Responses).await
        }
        "ollama" => {
            v1_post_chat_translated(state, target, body, is_stream, TranslatedKind::Ollama).await
        }
        "gemini" | "vertex" => {
            v1_post_chat_translated(state, target, body, is_stream, TranslatedKind::Gemini).await
        }
        "gemini-cli" | "antigravity" => {
            v1_post_chat_translated(state, target, body, is_stream, TranslatedKind::CloudCode).await
        }
        "commandcode" => {
            v1_post_chat_translated(state, target, body, is_stream, TranslatedKind::CommandCode)
                .await
        }
        "kiro" => {
            v1_post_chat_translated(state, target, body, is_stream, TranslatedKind::Kiro).await
        }
        "bedrock-claude" => {
            v1_post_chat_translated(
                state,
                target,
                body,
                is_stream,
                TranslatedKind::BedrockClaude,
            )
            .await
        }
        "bedrock-openai" => {
            v1_post_chat_translated(
                state,
                target,
                body,
                is_stream,
                TranslatedKind::BedrockOpenAi,
            )
            .await
        }
        "mimo-free" => v1_post_chat_mimo_free(state, target, body, is_stream).await,
        "precise-chat" => {
            precise_dispatch::precise_chat_attempt(state, target, body, is_stream).await
        }
        _ => v1_post_chat_openai_compat(state, target, &body, is_stream).await,
    }
}

/// Streaming variant of a resolved URL (generateContent ->
/// streamGenerateContent?alt=sse, Bedrock invoke ->
/// invoke-with-response-stream).
fn stream_variant_url(url: &str, kind: TranslatedKind) -> String {
    match kind {
        TranslatedKind::Gemini | TranslatedKind::CloudCode => {
            if let Some(stripped) = url.strip_suffix(":generateContent") {
                format!("{stripped}:streamGenerateContent?alt=sse")
            } else if url.contains(":generateContent?") {
                url.replacen(":generateContent?", ":streamGenerateContent?alt=sse&", 1)
            } else {
                url.to_string()
            }
        }
        TranslatedKind::BedrockClaude | TranslatedKind::BedrockOpenAi => {
            if let Some(stripped) = url.strip_suffix("/invoke") {
                format!("{stripped}/invoke-with-response-stream")
            } else {
                url.to_string()
            }
        }
        _ => url.to_string(),
    }
}

/// Translate the OpenAI chat body into the upstream wire body.
fn translate_chat_request(
    target: &ResolvedChatTarget,
    body: &Value,
    is_stream: bool,
    kind: TranslatedKind,
) -> Result<Value, String> {
    let model_v = json!(target.model);
    let stream_v = json!(is_stream);
    let empty = json!({});
    // Staged translator contract: entropy {now, uuid, cwd, platform}
    // replaces new Date()/randomUUID()/process.cwd() in the oracle
    // translators (commandcode/kiro error "Invalid time value"
    // without it).
    let entropy = json!({
        "now": now_epoch_ms(),
        "uuid": openproxy_db::sqlite_store::new_uuid_v4(),
        "cwd": std::env::current_dir()
            .map(|dir| dir.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "/".to_string()),
        "platform": std::env::consts::OS,
    });
    match kind {
        TranslatedKind::Responses => {
            let mut translated =
                openproxy_translate::responses::openai_responses_request::openai_to_open_ai_responses_request(
                    &model_v, body, &stream_v, &empty, &entropy,
                )?;
            if let Some(obj) = translated.as_object_mut() {
                obj.insert("model".to_string(), json!(target.model));
                // Codex/grok-cli force streaming upstream.
                obj.insert(
                    "stream".to_string(),
                    Value::Bool(is_stream || target.force_stream),
                );
                obj.remove("_toolNameMap");
                if target.provider == "codex" {
                    // executors/codex.js transformRequest basics:
                    // system -> developer, strip stored item refs.
                    if let Ok(Some(converted)) =
                        openproxy_providers::executors_codex::convert_system_to_developer_role(
                            Some(&translated.clone()),
                        )
                    {
                        translated = converted;
                    }
                }
                if target.provider == "grok-cli" {
                    if let Ok(normalized) =
                        openproxy_providers::executors_grok_cli::normalize_grok_cli_input(
                            &translated.clone(),
                        )
                    {
                        translated = normalized;
                    }
                }
            }
            Ok(translated)
        }
        TranslatedKind::Ollama => {
            openproxy_translate::openai::openai_to_ollama::openai_to_ollama_request(
                &model_v, body, &stream_v,
            )
        }
        TranslatedKind::Gemini => {
            if target.provider == "vertex" {
                openproxy_translate::vertex::openai_to_vertex_request::openai_to_vertex_request(
                    &model_v, body, &stream_v, &empty, &entropy,
                )
            } else {
                openproxy_translate::gemini::openai_to_gemini_request::openai_to_gemini_request(
                    &model_v, body, &stream_v, &empty, &entropy,
                )
            }
        }
        TranslatedKind::CloudCode => {
            let translated = if target.provider == "antigravity" {
                openproxy_translate::gemini::openai_to_gemini_request::openai_to_antigravity_request(
                    &model_v, body, &stream_v, &empty, &entropy,
                )?
            } else {
                openproxy_translate::gemini::openai_to_gemini_request::openai_to_gemini_cli_request(
                    &model_v, body, &stream_v, &empty, &entropy,
                )?
            };
            // Ensure the Cloud Code Assist envelope
            // {project, model, request:{contents,...}}.
            if translated.get("request").is_some() && translated.get("model").is_some() {
                Ok(translated)
            } else {
                let psd = target
                    .connection
                    .as_ref()
                    .and_then(|c| c.get("providerSpecificData"))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let project = psd_str(&psd, "projectId").map(str::to_string).or_else(|| {
                    target
                        .connection
                        .as_ref()
                        .and_then(|c| c.get("projectId"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
                let mut envelope = json!({
                    "model": target.model,
                    "request": translated,
                });
                if let Some(project) = project {
                    envelope["project"] = json!(project);
                }
                if target.provider == "antigravity" {
                    envelope["userAgent"] = json!("antigravity");
                }
                Ok(envelope)
            }
        }
        TranslatedKind::CommandCode => {
            let mut translated =
                openproxy_translate::openai::openai_to_commandcode::openai_to_command_code_request(
                    &model_v, body, &stream_v, &empty, &entropy,
                )?;
            // executors/commandcode.js transformRequest: always stream.
            if let Some(obj) = translated.as_object_mut() {
                if let Some(params) = obj.get_mut("params").and_then(Value::as_object_mut) {
                    params.insert("stream".to_string(), Value::Bool(true));
                } else {
                    obj.insert("stream".to_string(), Value::Bool(true));
                }
                obj.remove("_toolNameMap");
            }
            Ok(translated)
        }
        TranslatedKind::Kiro => {
            openproxy_translate::kiro::openai_to_kiro_request::openai_to_kiro_request(
                &model_v, body, &stream_v, &empty, &entropy,
            )
        }
        TranslatedKind::BedrockClaude => {
            let claude_body =
                openproxy_translate::openai::openai_to_claude_request::openai_to_claude_request(
                    &model_v, body, &stream_v, &empty,
                )?;
            // executors/bedrock.js transformRequest: model/stream
            // live in the URL/endpoint; anthropic_version is pinned.
            let mut out = claude_body;
            if let Some(obj) = out.as_object_mut() {
                obj.remove("model");
                obj.remove("stream");
                obj.insert("anthropic_version".to_string(), json!("bedrock-2023-05-31"));
            }
            Ok(out)
        }
        TranslatedKind::BedrockOpenAi => {
            let mut out = transform_openai_body(target, body, is_stream);
            if let Some(obj) = out.as_object_mut() {
                obj.remove("model");
                obj.remove("stream");
            }
            Ok(out)
        }
    }
}

/// Headers for one translated send, including Kiro auth variants and
/// Bedrock SigV4 signing over the exact body bytes.
fn translated_send_headers(
    target: &ResolvedChatTarget,
    url: &str,
    body_bytes: &[u8],
    is_stream: bool,
    kind: TranslatedKind,
) -> Result<Vec<(String, String)>, String> {
    if kind == TranslatedKind::Kiro {
        let psd = target
            .connection
            .as_ref()
            .and_then(|c| c.get("providerSpecificData"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let auth_method = psd_str(&psd, "authMethod").unwrap_or("");
        let mut headers = target.headers.clone();
        headers.extend(dynamic_hook_headers(target));
        headers.push(("Content-Type".to_string(), "application/json".to_string()));
        headers.push((
            "Accept".to_string(),
            "application/vnd.amazon.eventstream".to_string(),
        ));
        let stored = target.stored_api_key();
        if auth_method == "api_key" {
            let key = if !stored.is_empty() {
                stored
            } else {
                target.access_token.as_str()
            };
            if !key.is_empty() {
                headers.push(("Authorization".to_string(), format!("Bearer {key}")));
                headers.push(("TokenType".to_string(), "API_KEY".to_string()));
            }
        } else if !target.access_token.is_empty() {
            headers.push((
                "Authorization".to_string(),
                format!("Bearer {}", target.access_token),
            ));
            if auth_method == "external_idp" {
                headers.push(("TokenType".to_string(), "EXTERNAL_IDP".to_string()));
            }
            headers.push(("x-amz-sso-bearer".to_string(), target.access_token.clone()));
        } else if !stored.is_empty() {
            headers.push(("Authorization".to_string(), format!("Bearer {stored}")));
        }
        return Ok(headers);
    }
    if matches!(
        kind,
        TranslatedKind::BedrockClaude | TranslatedKind::BedrockOpenAi
    ) {
        let headers = vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            (
                "Accept".to_string(),
                if is_stream {
                    "application/vnd.amazon.eventstream".to_string()
                } else {
                    "application/json".to_string()
                },
            ),
        ];
        // With a base-URL override (custom gateway / loopback mock)
        // and no resolvable AWS credentials, send unsigned; the
        // catalog endpoint always requires SigV4.
        let creds = json!({
            "apiKey": target.stored_api_key(),
            "providerSpecificData": target.connection.as_ref()
                .and_then(|c| c.get("providerSpecificData")).cloned().unwrap_or_else(|| json!({})),
        });
        match openproxy_core::aws_credentials::resolve_aws_credentials(&creds) {
            Ok(resolved) => {
                let signed = openproxy_core::aws_sigv4::sign_aws_request(
                    &openproxy_core::aws_sigv4::SignRequest {
                        method: "POST".to_string(),
                        url: url.to_string(),
                        headers: headers
                            .iter()
                            .map(|(k, v)| {
                                (
                                    k.clone(),
                                    openproxy_core::aws_sigv4::HeaderValue::Text(v.clone()),
                                )
                            })
                            .collect(),
                        body: openproxy_core::aws_sigv4::Body::Bytes(body_bytes.to_vec()),
                        region: resolved.region.clone(),
                        service: "bedrock".to_string(),
                        credentials: openproxy_core::aws_sigv4::Credentials {
                            access_key_id: resolved.access_key_id.clone(),
                            secret_access_key: resolved.secret_access_key.clone(),
                            session_token: resolved.session_token.clone(),
                        },
                        double_encode_path: true,
                        date: openproxy_core::aws_sigv4::SigningTime::Now,
                    },
                )
                .map_err(|e| e.message().to_string())?;
                let mut out: Vec<(String, String)> = Vec::new();
                for (name, value) in &signed.pairs {
                    if let openproxy_core::aws_sigv4::HeaderValue::Text(text) = value {
                        out.push((name.clone(), text.clone()));
                    }
                }
                return Ok(out);
            }
            Err(e) => {
                if target.base_override {
                    return Ok(headers);
                }
                return Err(e);
            }
        }
    }
    Ok(target.send_headers(is_stream))
}

/// One AWS EventStream frame: headers + JSON payload.
struct EventStreamFrame {
    headers: Vec<(String, String)>,
    payload: Value,
}

/// Parse AWS EventStream binary framing (prelude + headers +
/// payload + CRCs; CRCs are not verified, matching the tolerant
/// oracle decoder path for well-formed upstreams).
fn parse_eventstream_frames(bytes: &[u8]) -> Vec<EventStreamFrame> {
    let mut frames = Vec::new();
    let mut offset = 0usize;
    while offset + 12 <= bytes.len() {
        let total_len = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let headers_len = u32::from_be_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        if total_len < 16 || offset + total_len > bytes.len() {
            break;
        }
        let headers_start = offset + 12;
        let headers_end = headers_start + headers_len;
        let payload_end = offset + total_len - 4;
        if headers_end > payload_end {
            break;
        }
        let mut headers = Vec::new();
        let mut pos = headers_start;
        while pos < headers_end {
            let name_len = bytes[pos] as usize;
            pos += 1;
            if pos + name_len + 1 > headers_end {
                break;
            }
            let name = String::from_utf8_lossy(&bytes[pos..pos + name_len]).into_owned();
            pos += name_len;
            let value_type = bytes[pos];
            pos += 1;
            let value = match value_type {
                0 => "true".to_string(),
                1 => "false".to_string(),
                2 => {
                    let v = bytes.get(pos).copied().unwrap_or(0);
                    pos += 1;
                    v.to_string()
                }
                3 => {
                    let v = i16::from_be_bytes([
                        bytes.get(pos).copied().unwrap_or(0),
                        bytes.get(pos + 1).copied().unwrap_or(0),
                    ]);
                    pos += 2;
                    v.to_string()
                }
                4 => {
                    let v = i32::from_be_bytes([
                        bytes.get(pos).copied().unwrap_or(0),
                        bytes.get(pos + 1).copied().unwrap_or(0),
                        bytes.get(pos + 2).copied().unwrap_or(0),
                        bytes.get(pos + 3).copied().unwrap_or(0),
                    ]);
                    pos += 4;
                    v.to_string()
                }
                5 => {
                    pos += 8;
                    String::new()
                }
                6 | 7 => {
                    if pos + 2 > headers_end {
                        break;
                    }
                    let len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                    pos += 2;
                    let v = String::from_utf8_lossy(&bytes[pos..(pos + len).min(headers_end)])
                        .into_owned();
                    pos += len;
                    v
                }
                8 => {
                    pos += 8;
                    String::new()
                }
                9 => {
                    pos += 16;
                    String::new()
                }
                _ => break,
            };
            headers.push((name, value));
        }
        let payload_bytes = &bytes[headers_end..payload_end];
        let payload: Value = openproxy_core::json_depth::parse_guarded_json_slice(payload_bytes)
            .unwrap_or_else(
                |_| json!({"_raw": String::from_utf8_lossy(payload_bytes).into_owned()}),
            );
        frames.push(EventStreamFrame { headers, payload });
        offset += total_len;
    }
    frames
}

fn frame_header<'a>(frame: &'a EventStreamFrame, name: &str) -> Option<&'a str> {
    frame
        .headers
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

/// Convert one upstream streaming event into OpenAI chunks.
/// `state` is the staged translator state (claude/gemini/responses)
/// or a small JSON scratch object for manual converters.
fn convert_stream_event(
    kind: TranslatedKind,
    event: &Value,
    state: &mut Value,
    model: &str,
) -> Vec<Value> {
    match kind {
        TranslatedKind::Responses => {
            match openproxy_translate::responses::openai_responses_response::openai_responses_to_open_ai_response(
                event,
                state,
                &anthropic_now_entropy(),
            ) {
                Ok(translated) => {
                    *state = translated.get("state").cloned().unwrap_or_else(|| json!({}));
                    match translated.get("response").cloned().unwrap_or(Value::Null) {
                        Value::Array(items) => items,
                        Value::Null => Vec::new(),
                        other => vec![other],
                    }
                }
                Err(_) => Vec::new(),
            }
        }
        TranslatedKind::Gemini | TranslatedKind::CloudCode => {
            let chunk = if kind == TranslatedKind::CloudCode {
                event.get("response").cloned().unwrap_or_else(|| event.clone())
            } else {
                event.clone()
            };
            match openproxy_translate::gemini::gemini_to_openai_response::gemini_to_open_ai_response(
                &chunk,
                state,
                &anthropic_now_entropy(),
            ) {
                Ok(translated) => {
                    *state = translated.get("state").cloned().unwrap_or_else(|| json!({}));
                    match translated.get("response").cloned().unwrap_or(Value::Null) {
                        Value::Array(items) => items,
                        Value::Null => Vec::new(),
                        other => vec![other],
                    }
                }
                Err(_) => Vec::new(),
            }
        }
        TranslatedKind::Ollama => {
            let message = event.get("message").cloned().unwrap_or_else(|| json!({}));
            let content = message
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let done = event.get("done").and_then(Value::as_bool).unwrap_or(false);
            let mut delta = json!({});
            if state.get("started").and_then(Value::as_bool) != Some(true) {
                delta["role"] = json!("assistant");
                state["started"] = json!(true);
            }
            if !content.is_empty() {
                delta["content"] = json!(content);
            }
            if let Some(tool_calls) = message.get("tool_calls") {
                delta["tool_calls"] = tool_calls.clone();
            }
            let finish = if done {
                let reason = event
                    .get("done_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("stop");
                json!(match reason {
                    "stop" => "stop",
                    "length" => "length",
                    "tool_calls" => "tool_calls",
                    _ => "stop",
                })
            } else {
                Value::Null
            };
            let mut chunk = json!({
                "id": format!("chatcmpl-ollama-{}", now_epoch_ms()),
                "object": "chat.completion.chunk",
                "created": now_epoch_ms() / 1000,
                "model": event.get("model").and_then(Value::as_str).unwrap_or(model),
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            });
            if done {
                let prompt = event
                    .get("prompt_eval_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let completion = event
                    .get("eval_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                chunk["usage"] = json!({
                    "prompt_tokens": prompt,
                    "completion_tokens": completion,
                    "total_tokens": prompt + completion,
                });
            }
            vec![chunk]
        }
        TranslatedKind::CommandCode => {
            // AI SDK v5 NDJSON events (commandcode-to-openai).
            let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
            let make_chunk = |delta: Value, finish: Value| {
                json!({
                    "id": "chatcmpl-commandcode",
                    "object": "chat.completion.chunk",
                    "created": now_epoch_ms() / 1000,
                    "model": model,
                    "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
                })
            };
            match event_type {
                "text-delta" => {
                    let text = event
                        .get("text")
                        .or_else(|| event.get("delta"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if text.is_empty() {
                        Vec::new()
                    } else {
                        vec![make_chunk(json!({"content": text}), Value::Null)]
                    }
                }
                "reasoning-delta" => {
                    let text = event
                        .get("text")
                        .or_else(|| event.get("delta"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if text.is_empty() {
                        Vec::new()
                    } else {
                        vec![make_chunk(
                            json!({"reasoning_content": text}),
                            Value::Null,
                        )]
                    }
                }
                "tool-call" => {
                    let index = state
                        .get("tool_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    state["tool_index"] = json!(index + 1);
                    let arguments = event
                        .get("input")
                        .or_else(|| event.get("args"))
                        .map(|v| {
                            if let Some(s) = v.as_str() {
                                s.to_string()
                            } else {
                                v.to_string()
                            }
                        })
                        .unwrap_or_else(|| "{}".to_string());
                    vec![make_chunk(
                        json!({"tool_calls": [{
                            "index": index,
                            "id": event.get("toolCallId").and_then(Value::as_str).unwrap_or("call_0"),
                            "type": "function",
                            "function": {
                                "name": event.get("toolName").and_then(Value::as_str).unwrap_or(""),
                                "arguments": arguments,
                            },
                        }]}),
                        Value::Null,
                    )]
                }
                "finish" | "finish-step" => {
                    let reason = event
                        .get("finishReason")
                        .and_then(Value::as_str)
                        .unwrap_or("stop");
                    let finish = match reason {
                        "tool-calls" => "tool_calls",
                        "length" => "length",
                        _ => "stop",
                    };
                    let mut chunk = make_chunk(json!({}), json!(finish));
                    if let Some(usage) = event.get("usage").or_else(|| event.get("totalUsage")) {
                        let prompt = usage
                            .get("inputTokens")
                            .or_else(|| usage.get("promptTokens"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let completion = usage
                            .get("outputTokens")
                            .or_else(|| usage.get("completionTokens"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        chunk["usage"] = json!({
                            "prompt_tokens": prompt,
                            "completion_tokens": completion,
                            "total_tokens": prompt + completion,
                        });
                    }
                    vec![chunk]
                }
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// Kiro EventStream frames -> OpenAI chunks (assistantResponseEvent
/// content, reasoningContentEvent, toolUseEvent fragments,
/// messageStopEvent/metadata stop reason, metrics usage).
fn kiro_frames_to_chunks(frames: &[EventStreamFrame], model: &str) -> Vec<Value> {
    let mut chunks = Vec::new();
    let mut started = false;
    let mut tool_index = 0u64;
    let mut finish: Option<String> = None;
    let mut usage: Option<Value> = None;
    let make = |delta: Value, finish: Value, usage: Option<Value>| {
        let mut chunk = json!({
            "id": "chatcmpl-kiro",
            "object": "chat.completion.chunk",
            "created": now_epoch_ms() / 1000,
            "model": model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        });
        if let Some(usage) = usage {
            chunk["usage"] = usage;
        }
        chunk
    };
    for frame in frames {
        let event_type = frame_header(frame, ":event-type").unwrap_or("");
        let payload = &frame.payload;
        match event_type {
            "assistantResponseEvent" | "codeEvent" => {
                if let Some(content) = payload.get("content").and_then(Value::as_str) {
                    let mut delta = json!({"content": content});
                    if !started {
                        delta["role"] = json!("assistant");
                        started = true;
                    }
                    chunks.push(make(delta, Value::Null, None));
                }
            }
            "reasoningContentEvent" => {
                let value = payload
                    .get("reasoningContentEvent")
                    .cloned()
                    .unwrap_or_else(|| payload.clone());
                let content = value
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| {
                        value
                            .get("text")
                            .or_else(|| value.get("content"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or_default();
                if !content.is_empty() {
                    chunks.push(make(
                        json!({"reasoning_content": content}),
                        Value::Null,
                        None,
                    ));
                }
            }
            "toolUseEvent" => {
                let values: Vec<Value> = match payload {
                    Value::Array(items) => items.clone(),
                    other => vec![other.clone()],
                };
                for value in values {
                    let name = value.get("name").and_then(Value::as_str).unwrap_or("");
                    let id = value
                        .get("toolUseId")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("call_{tool_index}"));
                    let input = value.get("input").cloned().unwrap_or_else(|| json!({}));
                    let arguments = if let Some(s) = input.as_str() {
                        s.to_string()
                    } else {
                        input.to_string()
                    };
                    chunks.push(make(
                        json!({"tool_calls": [{
                            "index": tool_index,
                            "id": id,
                            "type": "function",
                            "function": {"name": name, "arguments": arguments},
                        }]}),
                        Value::Null,
                        None,
                    ));
                    tool_index += 1;
                }
            }
            "messageStopEvent" | "metadataEvent" | "MetadataEvent" => {
                let reason = payload
                    .get("stopReason")
                    .or_else(|| payload.get("stop_reason"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                finish = Some(
                    match reason {
                        "tool_use" | "tool_calls" => "tool_calls",
                        "max_tokens" | "length" => "length",
                        _ => "stop",
                    }
                    .to_string(),
                );
            }
            "metricsEvent" => {
                let metrics = payload
                    .get("metricsEvent")
                    .cloned()
                    .unwrap_or_else(|| payload.clone());
                let prompt = metrics
                    .get("inputTokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let completion = metrics
                    .get("outputTokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if prompt > 0 || completion > 0 {
                    usage = Some(json!({
                        "prompt_tokens": prompt,
                        "completion_tokens": completion,
                        "total_tokens": prompt + completion,
                    }));
                }
            }
            _ => {}
        }
    }
    chunks.push(make(
        json!({}),
        json!(finish.unwrap_or_else(|| {
            if tool_index > 0 {
                "tool_calls".to_string()
            } else {
                "stop".to_string()
            }
        })),
        usage,
    ));
    chunks
}

/// Bedrock EventStream frames -> inner wire events (base64 `bytes`
/// payloads carrying Anthropic events or OpenAI chunks).
fn bedrock_frames_to_events(frames: &[EventStreamFrame]) -> Vec<Value> {
    use base64::Engine as _;
    let mut events = Vec::new();
    for frame in frames {
        if let Some(encoded) = frame.payload.get("bytes").and_then(Value::as_str) {
            if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(encoded) {
                if let Ok(value) = openproxy_core::json_depth::parse_guarded_json_slice(&decoded) {
                    events.push(value);
                    continue;
                }
            }
        }
        events.push(frame.payload.clone());
    }
    events
}

/// Responses API object -> OpenAI chat completion (non-streaming
/// responses-format providers).
fn responses_object_to_chat(payload: &Value, model: &str) -> Value {
    let mut content = String::new();
    let mut tools: Vec<Value> = Vec::new();
    if let Some(output) = payload.get("output").and_then(Value::as_array) {
        for item in output {
            match item.get("type").and_then(Value::as_str) {
                Some("message") => {
                    if let Some(parts) = item.get("content").and_then(Value::as_array) {
                        for part in parts {
                            if let Some(text) = part.get("text").and_then(Value::as_str) {
                                content.push_str(text);
                            }
                        }
                    }
                }
                Some("function_call") => {
                    tools.push(json!({
                        "index": tools.len(),
                        "id": item.get("call_id").and_then(Value::as_str).unwrap_or("call_0"),
                        "type": "function",
                        "function": {
                            "name": item.get("name").and_then(Value::as_str).unwrap_or(""),
                            "arguments": item.get("arguments").and_then(Value::as_str).unwrap_or("{}"),
                        },
                    }));
                }
                _ => {}
            }
        }
    }
    if content.is_empty() {
        if let Some(text) = payload.get("output_text").and_then(Value::as_str) {
            content = text.to_string();
        }
    }
    let usage = payload.get("usage").cloned().unwrap_or_else(|| json!({}));
    let prompt = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut message = json!({"role": "assistant", "content": content});
    let finish = if tools.is_empty() {
        "stop"
    } else {
        message["tool_calls"] = Value::Array(tools);
        "tool_calls"
    };
    json!({
        "id": payload.get("id").and_then(Value::as_str).unwrap_or("chatcmpl-responses"),
        "object": "chat.completion",
        "created": payload.get("created_at").and_then(Value::as_i64).unwrap_or(0),
        "model": payload.get("model").and_then(Value::as_str).unwrap_or(model),
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": {
            "prompt_tokens": prompt,
            "completion_tokens": completion,
            "total_tokens": prompt + completion,
        },
    })
}

/// Convert a materialized upstream success body to a chat
/// completion for one translated kind.
fn convert_translated_body(
    kind: TranslatedKind,
    target: &ResolvedChatTarget,
    bytes: &[u8],
) -> Result<Value, String> {
    let text = String::from_utf8_lossy(bytes).into_owned();
    match kind {
        TranslatedKind::Responses => {
            if let Ok(payload) = openproxy_core::json_depth::parse_guarded_json_str(&text) {
                if payload.get("output").is_some()
                    || payload.get("object").and_then(Value::as_str) == Some("response")
                {
                    return Ok(responses_object_to_chat(&payload, &target.model));
                }
                if payload.get("choices").is_some() {
                    return Ok(payload);
                }
            }
            // Force-stream SSE: run events through the chunk
            // converter and aggregate.
            let mut state = json!({});
            let mut chunks = Vec::new();
            for event in parse_sse_chunks(&text) {
                chunks.extend(convert_stream_event(
                    kind,
                    &event,
                    &mut state,
                    &target.model,
                ));
            }
            if chunks.is_empty() {
                return Err("Upstream returned a non-JSON response".to_string());
            }
            Ok(aggregate_chat_chunks(&chunks, &target.model))
        }
        TranslatedKind::Ollama => {
            if let Ok(payload) = openproxy_core::json_depth::parse_guarded_json_str(&text) {
                if payload.get("message").is_some() {
                    return openproxy_gateway::chat_core::translate_non_streaming_response(
                        &payload,
                        &json!("ollama"),
                        &json!("openai"),
                        None,
                    );
                }
                if payload.get("choices").is_some() {
                    return Ok(payload);
                }
            }
            // NDJSON stream collected.
            let mut state = json!({});
            let mut chunks = Vec::new();
            for line in text.lines() {
                if let Ok(event) = openproxy_core::json_depth::parse_guarded_json_str(line.trim()) {
                    chunks.extend(convert_stream_event(
                        kind,
                        &event,
                        &mut state,
                        &target.model,
                    ));
                }
            }
            if chunks.is_empty() {
                return Err("Upstream returned a non-JSON response".to_string());
            }
            Ok(aggregate_chat_chunks(&chunks, &target.model))
        }
        TranslatedKind::Gemini | TranslatedKind::CloudCode => {
            if let Ok(payload) = openproxy_core::json_depth::parse_guarded_json_str(&text) {
                let inner = if kind == TranslatedKind::CloudCode {
                    payload
                        .get("response")
                        .cloned()
                        .unwrap_or_else(|| payload.clone())
                } else {
                    payload.clone()
                };
                if inner.get("candidates").is_some() {
                    return openproxy_gateway::chat_core::translate_non_streaming_response(
                        &inner,
                        &json!("gemini"),
                        &json!("openai"),
                        None,
                    );
                }
                if inner.get("choices").is_some() {
                    return Ok(inner);
                }
            }
            let mut state = json!({});
            let mut chunks = Vec::new();
            for event in parse_sse_chunks(&text) {
                chunks.extend(convert_stream_event(
                    kind,
                    &event,
                    &mut state,
                    &target.model,
                ));
            }
            if chunks.is_empty() {
                return Err("Upstream returned a non-JSON response".to_string());
            }
            Ok(aggregate_chat_chunks(&chunks, &target.model))
        }
        TranslatedKind::CommandCode => {
            let mut state = json!({});
            let mut chunks = Vec::new();
            for line in text.lines() {
                let line = line
                    .trim()
                    .strip_prefix("data:")
                    .map(str::trim)
                    .unwrap_or(line.trim());
                if line.is_empty() || line == "[DONE]" {
                    continue;
                }
                if let Ok(event) = openproxy_core::json_depth::parse_guarded_json_str(line) {
                    if event.get("type").and_then(Value::as_str) == Some("error") {
                        let parsed =
                            openproxy_providers::executors_commandcode::parse_command_code_error(
                                event,
                            )
                            .unwrap_or_else(|_| json!({}));
                        return Err(parsed
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("CommandCode upstream error")
                            .to_string());
                    }
                    chunks.extend(convert_stream_event(
                        kind,
                        &event,
                        &mut state,
                        &target.model,
                    ));
                }
            }
            if chunks.is_empty() {
                if let Ok(payload) = openproxy_core::json_depth::parse_guarded_json_str(&text) {
                    if payload.get("choices").is_some() {
                        return Ok(payload);
                    }
                }
                return Err("Upstream returned a non-JSON response".to_string());
            }
            Ok(aggregate_chat_chunks(&chunks, &target.model))
        }
        TranslatedKind::Kiro => {
            let frames = parse_eventstream_frames(bytes);
            if frames.is_empty() {
                if let Ok(payload) = openproxy_core::json_depth::parse_guarded_json_str(&text) {
                    if payload.get("choices").is_some() {
                        return Ok(payload);
                    }
                }
                return Err("Kiro upstream returned no EventStream frames".to_string());
            }
            for frame in &frames {
                if matches!(
                    frame_header(frame, ":message-type"),
                    Some("error") | Some("exception")
                ) {
                    return Err(frame
                        .payload
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Kiro upstream EventStream error")
                        .to_string());
                }
            }
            let chunks = kiro_frames_to_chunks(&frames, &target.model);
            Ok(aggregate_chat_chunks(&chunks, &target.model))
        }
        TranslatedKind::BedrockClaude => {
            if let Ok(payload) = openproxy_core::json_depth::parse_guarded_json_str(&text) {
                if payload.get("content").is_some()
                    || payload.get("type").and_then(Value::as_str) == Some("message")
                {
                    return openproxy_gateway::chat_core::translate_non_streaming_response(
                        &payload,
                        &json!("claude"),
                        &json!("openai"),
                        None,
                    );
                }
                if payload.get("choices").is_some() {
                    return Ok(payload);
                }
            }
            let frames = parse_eventstream_frames(bytes);
            let events = bedrock_frames_to_events(&frames);
            let mut state = json!({});
            let mut chunks = Vec::new();
            for event in &events {
                if let Ok(translated) =
                    openproxy_translate::claude::claude_to_openai_response::claude_to_open_ai_response(
                        event,
                        &state,
                        &anthropic_now_entropy(),
                    )
                {
                    state = translated.get("state").cloned().unwrap_or_else(|| json!({}));
                    match translated.get("response").cloned().unwrap_or(Value::Null) {
                        Value::Array(items) => chunks.extend(items),
                        Value::Null => {}
                        other => chunks.push(other),
                    }
                }
            }
            if chunks.is_empty() {
                return Err("Bedrock upstream returned no EventStream frames".to_string());
            }
            Ok(aggregate_chat_chunks(&chunks, &target.model))
        }
        TranslatedKind::BedrockOpenAi => {
            if let Ok(payload) = openproxy_core::json_depth::parse_guarded_json_str(&text) {
                if payload.get("choices").is_some() {
                    return Ok(payload);
                }
            }
            let frames = parse_eventstream_frames(bytes);
            let events = bedrock_frames_to_events(&frames);
            if events.is_empty() {
                return Err("Bedrock upstream returned no EventStream frames".to_string());
            }
            Ok(aggregate_chat_chunks(&events, &target.model))
        }
    }
}

/// Translated-format chat attempt (responses/ollama/gemini/
/// cloudcode/commandcode/kiro/bedrock).
async fn v1_post_chat_translated(
    state: &AppState,
    target: ResolvedChatTarget,
    body: Value,
    is_stream: bool,
    kind: TranslatedKind,
) -> ChatAttempt {
    let upstream_stream = is_stream
        || target.force_stream
        || matches!(kind, TranslatedKind::CommandCode | TranslatedKind::Kiro);
    let upstream_body = match translate_chat_request(&target, &body, upstream_stream, kind) {
        Ok(v) => v,
        Err(e) => {
            return ChatAttempt::local_error(
                StatusCode::BAD_GATEWAY,
                &format!("OpenAI request translation failed: {e}"),
            );
        }
    };
    let url = if upstream_stream {
        stream_variant_url(&target.url, kind)
    } else {
        target.url.clone()
    };
    // Codex internal flags (_compact/_autoCodexWebSearch) are read
    // from the original client body (translation drops them),
    // stripped from the sent body, and _compact switches the
    // upstream URL to .../compact (oracle codex.js:243-246,415-428).
    let (url, upstream_body) = if target.provider == "codex" {
        let plan = openproxy_providers::executors_codex::prepare_codex_request_from(
            &url,
            &upstream_body,
            &body,
        );
        (plan.url, plan.body)
    } else {
        (url, upstream_body)
    };
    execute_translated_chat(
        state,
        target,
        url,
        upstream_body,
        is_stream,
        upstream_stream,
        kind,
    )
    .await
}

/// Shared send/convert core for translated attempts and mimo-free.
#[allow(clippy::too_many_arguments)]
async fn execute_translated_chat(
    state: &AppState,
    target: ResolvedChatTarget,
    url: String,
    upstream_body: Value,
    is_stream: bool,
    upstream_stream: bool,
    kind: TranslatedKind,
) -> ChatAttempt {
    let client = match shared_http_client(300) {
        Ok(c) => c,
        Err(e) => {
            return ChatAttempt::local_error(StatusCode::INTERNAL_SERVER_ERROR, &e);
        }
    };
    let mut target = target;
    let body_bytes = serde_json::to_vec(&upstream_body).unwrap_or_default();
    let send = |client: &reqwest::Client,
                target: &ResolvedChatTarget|
     -> Result<reqwest::RequestBuilder, String> {
        let headers = translated_send_headers(target, &url, &body_bytes, upstream_stream, kind)?;
        Ok(apply_headers(
            client.post(&url).body(body_bytes.clone()),
            &headers,
        ))
    };
    let mut upstream = match send(&client, &target) {
        Ok(request) => match request.send().await {
            Ok(r) => r,
            Err(e) => {
                let error = e.to_string();
                let should_fallback = record_account_outcome(&state.store, &target, 502, &error);
                return ChatAttempt::from_response(
                    v1_chat_error(
                        StatusCode::BAD_GATEWAY,
                        &format!("Upstream request failed: {e}"),
                    ),
                    should_fallback,
                    error,
                );
            }
        },
        Err(e) => return ChatAttempt::local_error(StatusCode::BAD_REQUEST, &e),
    };
    if v1_target_auth_expired(upstream.status().as_u16()) {
        if let Ok(true) = refresh_v1_target_connection(state, &mut target).await {
            if let Ok(request) = send(&client, &target) {
                if let Ok(retry) = request.send().await {
                    if retry.status().is_success() {
                        upstream = retry;
                    }
                }
            }
        }
    }

    let status_code = upstream.status().as_u16();
    let status = StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY);
    if is_stream && (200..300).contains(&status_code) {
        record_account_outcome(&state.store, &target, status_code, "");
        let out = translated_stream_to_openai_sse(
            upstream.bytes_stream(),
            kind,
            target.clone(),
            state.store.clone(),
        );
        let mut resp = (StatusCode::OK, axum::body::Body::from_stream(out)).into_response();
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        if let Some(map) = v1::cors_headers_chat().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        return ChatAttempt::Done(resp);
    }

    let bytes = match read_body_capped(upstream, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(b) => b,
        Err(e) => {
            let error = e.to_string();
            let should_fallback = record_account_outcome(&state.store, &target, 502, &error);
            return ChatAttempt::from_response(
                v1_chat_error(StatusCode::BAD_GATEWAY, &error),
                should_fallback,
                error,
            );
        }
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if !(200..300).contains(&status_code) {
        let payload: Value = openproxy_core::json_depth::parse_guarded_json_str(&text)
            .unwrap_or_else(|_| json!({"error": text.clone()}));
        let should_fallback = record_account_outcome(&state.store, &target, status_code, &text);
        let mut resp = (status, Json(payload)).into_response();
        if let Some(map) = v1::cors_headers_chat().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        return ChatAttempt::from_response(resp, should_fallback, text);
    }
    let payload = match convert_translated_body(kind, &target, &bytes) {
        Ok(v) => v,
        Err(e) => return ChatAttempt::local_error(StatusCode::BAD_GATEWAY, &e),
    };
    let should_fallback = record_account_outcome(&state.store, &target, status_code, "");
    let mut resp = (status, Json(payload.clone())).into_response();
    if let Some(map) = v1::cors_headers_chat().as_object() {
        resp.headers_mut().extend(cors_headers(map));
    }
    record_v1_usage(
        &state.store,
        &target,
        &payload,
        status,
        "/v1/chat/completions",
    );
    ChatAttempt::from_response(resp, should_fallback, text)
}

/// Streaming conversion to OpenAI SSE for translated kinds. Text
/// kinds parse `data:`/NDJSON lines; binary kinds (kiro/bedrock)
/// buffer until EOF then emit converted chunks (EventStream frames
/// are not safely splittable mid-read without a frame parser state
/// machine; correctness over latency for those two). Both are
/// bounded: a text line over
/// [`openproxy_core::upstream_body::MAX_SSE_LINE_BYTES`], or a
/// binary body over [`MAX_UPSTREAM_BODY_BYTES`] (the buffered-body
/// cap — it is buffered whole), ends the body with an error after
/// any frames completed before it instead of accumulating
/// without bound.
fn translated_stream_to_openai_sse(
    upstream: impl Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send + 'static,
    kind: TranslatedKind,
    target: ResolvedChatTarget,
    store: std::sync::Arc<openproxy_db::sqlite_store::SqliteStore>,
) -> impl Stream<Item = Result<axum::body::Bytes, std::io::Error>> {
    use futures_util::stream::StreamExt as _;
    let binary = matches!(
        kind,
        TranslatedKind::Kiro | TranslatedKind::BedrockClaude | TranslatedKind::BedrockOpenAi
    );
    struct State {
        src: futures_util::stream::BoxStream<'static, Result<bytes::Bytes, reqwest::Error>>,
        line_buffer: SseByteLineBuffer,
        binary_buf: Vec<u8>,
        conv_state: Value,
        pending_out: String,
        pending_error: Option<String>,
        done: bool,
        target: ResolvedChatTarget,
        store: std::sync::Arc<openproxy_db::sqlite_store::SqliteStore>,
    }
    fn process_line(
        line: &[u8],
        kind: TranslatedKind,
        conv_state: &mut Value,
        model: &str,
        out: &mut String,
    ) {
        let line = String::from_utf8_lossy(line);
        let line = line.trim();
        let payload = line.strip_prefix("data:").map(str::trim).unwrap_or(line);
        if payload.is_empty() || payload == "[DONE]" {
            return;
        }
        if let Ok(event) = openproxy_core::json_depth::parse_guarded_json_str(payload) {
            for chunk in convert_stream_event(kind, &event, conv_state, model) {
                if let Ok(s) = serde_json::to_string(&chunk) {
                    out.push_str(&format!("data: {s}\n\n"));
                }
            }
        }
    }
    let state = State {
        src: upstream.boxed(),
        line_buffer: SseByteLineBuffer::new(),
        binary_buf: Vec::new(),
        conv_state: json!({}),
        pending_out: String::new(),
        pending_error: None,
        done: false,
        target,
        store,
    };
    futures_util::stream::unfold(state, move |mut st| async move {
        loop {
            if !st.pending_out.is_empty() {
                let out = std::mem::take(&mut st.pending_out);
                return Some((Ok(axum::body::Bytes::from(out)), st));
            }
            if let Some(error) = st.pending_error.take() {
                st.done = true;
                return Some((
                    Err(std::io::Error::new(std::io::ErrorKind::InvalidData, error)),
                    st,
                ));
            }
            if st.done {
                return None;
            }
            match st.src.next().await {
                Some(Ok(bytes)) => {
                    if binary {
                        if st.binary_buf.len() + bytes.len() > MAX_UPSTREAM_BODY_BYTES {
                            st.binary_buf.clear();
                            st.pending_error = Some(format!(
                                "response body larger than {MAX_UPSTREAM_BODY_BYTES} bytes"
                            ));
                        } else {
                            st.binary_buf.extend_from_slice(&bytes);
                        }
                    } else {
                        let push = st.line_buffer.push(&bytes);
                        for line in &push.lines {
                            process_line(
                                line,
                                kind,
                                &mut st.conv_state,
                                &st.target.model,
                                &mut st.pending_out,
                            );
                        }
                        if let Some(error) = push.error {
                            st.pending_error = Some(error.to_string());
                        }
                    }
                }
                _ => {
                    // EOF (or transport error): flush remainder.
                    st.done = true;
                    if binary {
                        let frames = parse_eventstream_frames(&st.binary_buf);
                        let chunks = match kind {
                            TranslatedKind::Kiro => {
                                kiro_frames_to_chunks(&frames, &st.target.model)
                            }
                            TranslatedKind::BedrockOpenAi => bedrock_frames_to_events(&frames),
                            _ => {
                                let events = bedrock_frames_to_events(&frames);
                                let mut chunks = Vec::new();
                                for event in &events {
                                    if let Ok(translated) = openproxy_translate::claude::claude_to_openai_response::claude_to_open_ai_response(
                                        event,
                                        &st.conv_state,
                                        &anthropic_now_entropy(),
                                    ) {
                                        st.conv_state = translated
                                            .get("state")
                                            .cloned()
                                            .unwrap_or_else(|| json!({}));
                                        match translated
                                            .get("response")
                                            .cloned()
                                            .unwrap_or(Value::Null)
                                        {
                                            Value::Array(items) => chunks.extend(items),
                                            Value::Null => {}
                                            other => chunks.push(other),
                                        }
                                    }
                                }
                                chunks
                            }
                        };
                        for chunk in chunks {
                            if let Ok(s) = serde_json::to_string(&chunk) {
                                st.pending_out.push_str(&format!("data: {s}\n\n"));
                            }
                        }
                    } else {
                        match st.line_buffer.finish() {
                            Ok(Some(rest)) => process_line(
                                &rest,
                                kind,
                                &mut st.conv_state,
                                &st.target.model,
                                &mut st.pending_out,
                            ),
                            Ok(None) => {}
                            Err(error) => st.pending_error = Some(error.to_string()),
                        }
                    }
                    if st.pending_error.is_none() {
                        st.pending_out.push_str("data: [DONE]\n\n");
                    }
                    let _ = &st.store;
                }
            }
        }
    })
}

/// MiMo free lane (executors/mimo-free.js): bootstrap a JWT with a
/// device fingerprint, inject the MiMoCode system marker, then
/// proxy OpenAI chat with the JWT. Bootstrap URL seam:
/// `providerSpecificData.bootstrapUrl`, else derived from a
/// base-URL override origin, else the catalog bootstrap endpoint.
async fn v1_post_chat_mimo_free(
    state: &AppState,
    target: ResolvedChatTarget,
    body: Value,
    is_stream: bool,
) -> ChatAttempt {
    use sha2::Digest as _;
    let psd = target
        .connection
        .as_ref()
        .and_then(|c| c.get("providerSpecificData"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let bootstrap_url = psd_str(&psd, "bootstrapUrl")
        .map(str::to_string)
        .unwrap_or_else(|| {
            if target.base_override {
                if let Some(idx) = target.url.find("/v1/") {
                    return format!("{}/api/free-ai/bootstrap", &target.url[..idx]);
                }
            }
            "https://api.xiaomimimo.com/api/free-ai/bootstrap".to_string()
        });
    let fingerprint = {
        let seed = format!(
            "{}|{}|{}|openproxy",
            std::env::var("HOSTNAME").unwrap_or_default(),
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        let digest = sha2::Sha256::digest(seed.as_bytes());
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let client = match shared_http_client(120) {
        Ok(c) => c,
        Err(e) => {
            return ChatAttempt::local_error(StatusCode::INTERNAL_SERVER_ERROR, &e);
        }
    };
    let bootstrap = client
        .post(&bootstrap_url)
        .header("Content-Type", "application/json")
        .header(
            "User-Agent",
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        )
        .json(&json!({"client": fingerprint}))
        .send()
        .await;
    let jwt = match bootstrap {
        Ok(resp) if resp.status().is_success() => {
            let payload: Value = read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES)
                .await
                .unwrap_or_else(|_| json!({}));
            match payload.get("jwt").and_then(Value::as_str) {
                Some(jwt) if !jwt.is_empty() => jwt.to_string(),
                _ => {
                    return ChatAttempt::local_error(
                        StatusCode::BAD_GATEWAY,
                        "MiMo bootstrap returned no JWT",
                    );
                }
            }
        }
        Ok(resp) => {
            return ChatAttempt::local_error(
                StatusCode::BAD_GATEWAY,
                &format!("MiMo bootstrap failed: {}", resp.status().as_u16()),
            );
        }
        Err(e) => {
            return ChatAttempt::local_error(
                StatusCode::BAD_GATEWAY,
                &format!("MiMo bootstrap failed: {e}"),
            );
        }
    };
    const MARKER: &str = "You are MiMoCode, an interactive CLI tool that helps users with software engineering tasks.";
    let mut upstream_body = transform_openai_body(&target, &body, is_stream);
    if let Some(obj) = upstream_body.as_object_mut() {
        obj.insert("model".to_string(), json!(target.model));
        obj.insert("stream".to_string(), Value::Bool(is_stream));
        let has_marker = obj
            .get("messages")
            .and_then(Value::as_array)
            .is_some_and(|messages| {
                messages.iter().any(|m| {
                    m.get("role").and_then(Value::as_str) == Some("system")
                        && m.get("content")
                            .and_then(Value::as_str)
                            .is_some_and(|c| c.contains(MARKER))
                })
            });
        if !has_marker {
            if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
                messages.insert(0, json!({"role": "system", "content": MARKER}));
            }
        }
    }
    let mut target = target;
    target
        .headers
        .push(("X-Mimo-Source".to_string(), "mimocode-cli-free".to_string()));
    target.headers.push((
        "User-Agent".to_string(),
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".to_string(),
    ));
    target.headers.push((
        "x-session-affinity".to_string(),
        format!(
            "ses_{}",
            openproxy_db::sqlite_store::new_uuid_v4()
                .replace('-', "")
                .chars()
                .take(24)
                .collect::<String>()
        ),
    ));
    target.auth = V1Auth::Combined {
        header: "Authorization".to_string(),
        scheme: "bearer".to_string(),
    };
    target.access_token = jwt;
    // Reuse the openai-compat attempt with the bootstrapped JWT.
    if let Some(conn) = target.connection.as_mut() {
        if let Some(obj) = conn.as_object_mut() {
            obj.remove("apiKey");
        }
    }
    v1_post_chat_openai_compat(state, target, &upstream_body, is_stream).await
}

fn v1_responses_error(status: StatusCode, message: &str) -> Response {
    let body = openproxy_core::errors::build_error_body(
        &json!(status.as_u16()),
        &json!(openproxy_core::redact::redact_secrets(message)),
    )
    .to_value();
    let mut resp = (status, Json(body)).into_response();
    if let Some(map) = v1::cors_headers_responses().as_object() {
        resp.headers_mut().extend(cors_headers(map));
    }
    resp
}

/// POST /v1/responses — oracle `responses/route.js` is `handleChat`,
/// so this runs the same in-request account/combo rotation driver
/// as chat (chat.js:268-390, combo.js). Per attempt: a
/// Responses-capable connection (`apiType=responses` on
/// openai/openai-compatible) is proxied natively to its
/// `/v1/responses` endpoint; every other wired chat target
/// (chat-format openai-compatible, anthropic-native, deployment
/// providers) goes through the oracle translator chain
/// (`open-sse/translator/{request,response}/openai-responses.js`):
/// Responses→chat request, chat attempt, chat→Responses response.
/// Streaming rotates only before the first byte: a streamed error
/// status is materialized and decided on its real error text; a
/// streamed 2xx is committed as-is (mid-stream failure ends the
/// stream, never replays on another account).
async fn v1_post_responses(
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(body): Json<Value>,
) -> Response {
    let requested = match v1_str(&body, "model") {
        Some(m) => m.to_string(),
        None => return v1_responses_error(StatusCode::BAD_REQUEST, "Missing model"),
    };
    // Oracle: /v1/responses is handleChat (responses/route.js), so the
    // same marker strip + key-access gate as chat (chat.js:58-100).
    let requested = openproxy_core::models_markers::strip_model_context_marker(&requested).model;
    if let Some(denied) = key_access::enforce_key_access(
        &state.store,
        &headers,
        key_access::query_key_owned(&uri).as_deref(),
        &requested,
    ) {
        return denied;
    }
    let is_stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    // Simulation (mock) mode, native Responses shape: after
    // key-access, before credential resolution (mock works with no
    // credentials), exactly like the chat seam.
    if let Some(resp) = mock_routes::simulated_responses_response(&state, &requested, &body) {
        let mut resp = resp;
        if let Some(map) = v1::cors_headers_responses().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        return resp;
    }
    let body = std::sync::Arc::new(body);
    run_v1_rotation(
        state.store.clone(),
        &requested,
        V1TargetKind::Chat,
        v1_responses_error,
        v1::cors_headers_responses(),
        RotationExhausted::Chat503,
        move |target| {
            let state = state.clone();
            let body = (*body).clone();
            async move { v1_responses_attempt(&state, target, body, is_stream).await }
        },
    )
    .await
}

/// One `/v1/responses` attempt against one resolved account.
async fn v1_responses_attempt(
    state: &AppState,
    target: ResolvedChatTarget,
    body: Value,
    is_stream: bool,
) -> ChatAttempt {
    let responses_capable = target.api_type == "responses"
        || target.url.ends_with("/responses")
        || target.native_format == "openai-responses";
    let openai_responses_provider = target.provider == "openai"
        || target.native_format == "openai-responses"
        || openproxy_core::constants::is_openai_compatible_provider(&target.provider);
    if !target.deployment && responses_capable && openai_responses_provider {
        v1_responses_native_attempt(state, target, body, is_stream).await
    } else {
        v1_responses_via_chat_attempt(state, &target, body, is_stream).await
    }
}

/// Native Responses proxy attempt: JSON, or SSE passthrough for
/// `stream:true` 2xx. Streamed error statuses are materialized so
/// rotation decides before any byte is committed. 401/403 gets
/// the same refresh-retry as chat attempts (chatCore).
async fn v1_responses_native_attempt(
    state: &AppState,
    mut target: ResolvedChatTarget,
    mut body: Value,
    is_stream: bool,
) -> ChatAttempt {
    if let Some(obj) = body.as_object_mut() {
        obj.insert("model".to_string(), Value::String(target.model.clone()));
    }
    if target.provider == "codex" {
        let plan = openproxy_providers::executors_codex::prepare_codex_request(&target.url, &body);
        target.url = plan.url;
        body = plan.body;
    }
    let client = match shared_http_client(120) {
        Ok(c) => c,
        Err(e) => {
            return ChatAttempt::from_response(
                v1_responses_error(StatusCode::INTERNAL_SERVER_ERROR, &e),
                false,
                e,
            );
        }
    };
    let send = |client: &reqwest::Client, target: &ResolvedChatTarget, body: &Value| {
        let mut request = client.post(&target.url).json(body);
        if !target.api_key.is_empty() {
            request = request.header("Authorization", format!("Bearer {}", target.api_key));
        }
        request.header("Content-Type", "application/json").send()
    };
    let mut upstream = match send(&client, &target, &body).await {
        Ok(r) => r,
        Err(e) => {
            let error = e.to_string();
            let should_fallback = record_account_outcome(&state.store, &target, 502, &error);
            return ChatAttempt::from_response(
                v1_responses_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("Upstream request failed: {e}"),
                ),
                should_fallback,
                error,
            );
        }
    };
    if v1_target_auth_expired(upstream.status().as_u16()) {
        if let Ok(true) = refresh_v1_target_connection(state, &mut target).await {
            if let Ok(retry) = send(&client, &target, &body).await {
                if retry.status().is_success() {
                    upstream = retry;
                }
            }
        }
    }
    let status_code = upstream.status().as_u16();
    let status = StatusCode::from_u16(status_code).unwrap_or(StatusCode::BAD_GATEWAY);
    if is_stream && (200..300).contains(&status_code) {
        // Committed: clear/mark on status, stream as-is. A
        // mid-stream transport failure terminates this stream;
        // the driver never sees it, so no duplicate replay.
        record_account_outcome(&state.store, &target, status_code, "");
        let mut resp = (
            status,
            axum::body::Body::from_stream(upstream.bytes_stream()),
        )
            .into_response();
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        if let Some(map) = v1::cors_headers_responses().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        return ChatAttempt::Done(resp);
    }
    // Non-streaming, or streamed error status (materialized).
    let text = match read_text_capped(upstream, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(t) => t,
        Err(e) => {
            let error = e.to_string();
            let should_fallback = record_account_outcome(&state.store, &target, 502, &error);
            return ChatAttempt::from_response(
                v1_responses_error(StatusCode::BAD_GATEWAY, &error),
                should_fallback,
                error,
            );
        }
    };
    let payload: Value = openproxy_core::json_depth::parse_guarded_json_str(&text)
        .unwrap_or_else(|_| json!({"error": text.clone()}));
    let should_fallback = record_account_outcome(&state.store, &target, status_code, &text);
    let mut resp = (status, Json(payload.clone())).into_response();
    if let Some(map) = v1::cors_headers_responses().as_object() {
        resp.headers_mut().extend(cors_headers(map));
    }
    record_v1_usage(&state.store, &target, &payload, status, "/v1/responses");
    ChatAttempt::from_response(resp, should_fallback, text)
}

/// Chat-format `/v1/responses` attempt (deployment, anthropic-
/// native, chat-format openai-compatible/openai/deepseek/groq/
/// openrouter): Responses request translated to OpenAI chat, run
/// through the matching chat attempt (which records the account
/// outcome and classifies fallback), completion/SSE translated
/// back to Responses shape. Fallback outcomes propagate verbatim
/// so the driver rotates accounts/members exactly as chat does.
async fn v1_responses_via_chat_attempt(
    state: &AppState,
    target: &ResolvedChatTarget,
    mut body: Value,
    is_stream: bool,
) -> ChatAttempt {
    if let Some(obj) = body.as_object_mut() {
        obj.insert("model".to_string(), Value::String(target.model.clone()));
    }
    let chat_body =
        match openproxy_translate::responses::openai_responses_request::openai_responses_to_open_ai_request(
            &json!(target.model),
            &body,
            &json!(is_stream),
            &json!({}),
            &js_values::js::undefined(),
        ) {
            Ok(v) => v,
            Err(e) => {
                let error = format!("Responses->chat request translation failed: {e}");
                return ChatAttempt::from_response(
                    v1_responses_error(StatusCode::BAD_GATEWAY, &error),
                    false,
                    error,
                );
            }
        };
    if !chat_body
        .get("messages")
        .and_then(Value::as_array)
        .is_some_and(|m| !m.is_empty())
    {
        let error = "input is required (no messages after Responses->chat translation)";
        return ChatAttempt::from_response(
            v1_responses_error(StatusCode::BAD_REQUEST, error),
            false,
            error.to_string(),
        );
    }
    let outcome = v1_chat_attempt(state, target.clone(), chat_body, is_stream).await;
    let resp = match outcome {
        ChatAttempt::Done(resp) => resp,
        fallback => return fallback,
    };
    if !resp.status().is_success() {
        return ChatAttempt::Done(resp);
    }
    if is_stream {
        let out = chat_sse_to_responses_sse(resp.into_body());
        let mut resp = (StatusCode::OK, axum::body::Body::from_stream(out)).into_response();
        resp.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        if let Some(map) = v1::cors_headers_responses().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        return ChatAttempt::Done(resp);
    }
    let status = resp.status();
    let bytes = match axum::body::to_bytes(resp.into_body(), 10 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return ChatAttempt::from_response(
                v1_responses_error(StatusCode::BAD_GATEWAY, &e.to_string()),
                false,
                e.to_string(),
            );
        }
    };
    let payload: Value = match openproxy_core::json_depth::parse_guarded_json_slice(&bytes) {
        Ok(v) => v,
        Err(_) => {
            let error = "Upstream returned a non-JSON response";
            return ChatAttempt::from_response(
                v1_responses_error(StatusCode::BAD_GATEWAY, error),
                false,
                error.to_string(),
            );
        }
    };
    let responses = match openproxy_gateway::chat_core::translate_non_streaming_response(
        &payload,
        &json!("openai"),
        &json!("openai-responses"),
        None,
    ) {
        Ok(v) => v,
        Err(e) => {
            let error = format!("chat->Responses response translation failed: {e}");
            return ChatAttempt::from_response(
                v1_responses_error(StatusCode::BAD_GATEWAY, &error),
                false,
                error,
            );
        }
    };
    record_v1_usage(
        state.store.as_ref(),
        target,
        &payload,
        status,
        "/v1/responses",
    );
    let mut resp = (status, Json(responses)).into_response();
    if let Some(map) = v1::cors_headers_responses().as_object() {
        resp.headers_mut().extend(cors_headers(map));
    }
    ChatAttempt::Done(resp)
}

/// One translator event (`{event, data}` wrapper,
/// openai-responses.js emit) as an SSE frame.
fn responses_sse_frame(item: &Value) -> String {
    if item.is_null() {
        return String::new();
    }
    let (event, data) = match (item.get("event"), item.get("data")) {
        (Some(event), Some(data)) => (event.as_str().unwrap_or_default(), data.clone()),
        _ => (
            item.get("type").and_then(Value::as_str).unwrap_or_default(),
            item.clone(),
        ),
    };
    if event.is_empty() {
        format!("data: {data}\n\n")
    } else {
        format!("event: {event}\ndata: {data}\n\n")
    }
}

/// Translate an OpenAI chat-completion SSE body to Responses SSE
/// events chunk-wise (`openaiToOpenAIResponsesResponse`, oracle
/// `open-sse/translator/response/openai-responses.js`), emitting
/// `event: {type}` frames. `[DONE]` ends the stream (the terminal
/// `response.completed` event comes from the finish chunk). A
/// line over [`openproxy_core::upstream_body::MAX_SSE_LINE_BYTES`]
/// ends the body with an error after any frames completed
/// before it instead of accumulating without bound.
fn chat_sse_to_responses_sse(
    body: axum::body::Body,
) -> impl Stream<Item = Result<axum::body::Bytes, std::io::Error>> {
    use futures_util::stream::StreamExt as _;
    // Translator state init (oracle translator/index.js:283-307).
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let initial_state = json!({
        "seq": 0,
        "responseId": format!("resp_{now_ms}"),
        "created": now_ms / 1000,
        "started": false,
        "msgTextBuf": {},
        "msgItemAdded": {},
        "msgContentAdded": {},
        "msgItemDone": {},
        "reasoningId": "",
        "reasoningIndex": -1,
        "reasoningBuf": "",
        "reasoningPartAdded": false,
        "reasoningDone": false,
        "inThinking": false,
        "funcArgsBuf": {},
        "funcNames": {},
        "funcCallIds": {},
        "funcArgsDone": {},
        "funcItemDone": {},
        "responsesUsage": null,
        "completionPending": false,
        "completedSent": false,
    });
    struct State {
        src: std::pin::Pin<
            Box<dyn futures_util::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Send>,
        >,
        buffer: SseLineBuffer,
        conv_state: Value,
        pending_out: String,
        pending_error: Option<String>,
        done: bool,
    }
    fn process_line(line: &str, conv_state: &mut Value, out: &mut String) {
        let line = line.trim();
        let Some(data) = line.strip_prefix("data:") else {
            return;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            return;
        }
        let Ok(chunk) = openproxy_core::json_depth::parse_guarded_json_str(data) else {
            return;
        };
        let translated = match openproxy_translate::responses::openai_responses_response::openai_to_open_ai_responses_response(&chunk, conv_state) {
            Ok(v) => v,
            Err(_) => return,
        };
        *conv_state = translated.get("state").cloned().unwrap_or(Value::Null);
        let response = translated.get("response").cloned().unwrap_or(Value::Null);
        let items: Vec<Value> = match response {
            Value::Array(a) => a,
            Value::Null => Vec::new(),
            other => vec![other],
        };
        for item in items {
            out.push_str(&responses_sse_frame(&item));
        }
    }
    let state = State {
        src: Box::pin(body.into_data_stream()),
        buffer: SseLineBuffer::new(),
        conv_state: initial_state,
        pending_out: String::new(),
        pending_error: None,
        done: false,
    };
    futures_util::stream::unfold(state, |mut st| async move {
        loop {
            if !st.pending_out.is_empty() {
                let out = std::mem::take(&mut st.pending_out);
                return Some((Ok(axum::body::Bytes::from(out)), st));
            }
            if let Some(error) = st.pending_error.take() {
                st.done = true;
                return Some((
                    Err(std::io::Error::new(std::io::ErrorKind::InvalidData, error)),
                    st,
                ));
            }
            if st.done {
                return None;
            }
            match st.src.next().await {
                Some(Ok(bytes)) => {
                    let push = st.buffer.push(&String::from_utf8_lossy(&bytes));
                    for line in &push.lines {
                        process_line(line, &mut st.conv_state, &mut st.pending_out);
                    }
                    if let Some(error) = push.error {
                        st.pending_error = Some(error.to_string());
                    }
                }
                _ => {
                    // Flush a trailing unterminated data line.
                    st.done = true;
                    match st.buffer.finish() {
                        Ok(Some(rest)) => {
                            process_line(&rest, &mut st.conv_state, &mut st.pending_out)
                        }
                        Ok(None) => {}
                        Err(error) => st.pending_error = Some(error.to_string()),
                    }
                }
            }
        }
    })
}

#[cfg(test)]
fn models_list_body(rows: &[Value]) -> Value {
    let mut data: Vec<Value> = rows
        .iter()
        .filter_map(|r| {
            let provider = r
                .get("provider")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())?;
            let model = r
                .get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())?;
            Some(json!({
                "id": format!("{provider}/{model}"),
                "object": "model",
                "created": 0,
                "owned_by": provider,
            }))
        })
        .collect();
    data.sort_by(|a, b| {
        let ai = a.get("id").and_then(Value::as_str).unwrap_or_default();
        let bi = b.get("id").and_then(Value::as_str).unwrap_or_default();
        ai.cmp(bi)
    });
    data.dedup_by(|a, b| a.get("id") == b.get("id"));
    json!({"object": "list", "data": data})
}

/// Oracle `fetchCompatibleModelIds` (v1/models/route.js:211-280):
/// GET `{baseUrl}/models` on a compatible-node connection, 5 s
/// timeout, internal-fetch header to break cross-instance loops.
/// Any failure yields no models (never an error response).
async fn fetch_compatible_model_ids(connection: &Value) -> Vec<String> {
    let provider = connection
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let api_key = connection
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if api_key.is_empty() {
        return Vec::new();
    }
    let base = connection
        .get("providerSpecificData")
        .and_then(|p| p.get("baseUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .trim_end_matches('/');
    if base.is_empty() {
        return Vec::new();
    }
    let is_openai = openproxy_core::constants::is_openai_compatible_provider(provider);
    let is_anthropic = openproxy_core::constants::is_anthropic_compatible_provider(provider);
    if !is_openai && !is_anthropic {
        return Vec::new();
    }
    let mut url = format!("{base}/models");
    if is_anthropic {
        if url.ends_with("/messages/models") {
            url.truncate(url.len() - "/models".len());
        } else if base.ends_with("/messages") {
            url = format!("{}/models", base.trim_end_matches("/messages"));
        }
    }
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let mut request = client
        .get(&url)
        .header("Content-Type", "application/json")
        .header("x-9r-internal-models-fetch", "1")
        .header("Authorization", format!("Bearer {api_key}"));
    if is_anthropic {
        request = request
            .header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01");
    }
    let Ok(resp) = request.send().await else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(bytes) = read_body_capped(resp, MAX_UPSTREAM_BODY_BYTES).await else {
        return Vec::new();
    };
    let Ok(payload) = openproxy_core::json_depth::parse_guarded_json_slice(&bytes) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = Vec::new();
    if let Some(data) = payload.get("data").and_then(Value::as_array) {
        for item in data {
            let id = match item {
                Value::String(s) => Some(s.clone()),
                _ => item.get("id").and_then(Value::as_str).map(str::to_string),
            };
            if let Some(id) = id.filter(|s| !s.trim().is_empty()) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

/// Process-global live model catalog resolver :
/// one resolver so its per-credential TTL cache is shared across
/// `/v1/models` calls, same `OnceLock` pattern as the browser pool.
fn live_model_resolver() -> &'static openproxy_providers::live_models::LiveModelResolver {
    static RESOLVER: std::sync::OnceLock<openproxy_providers::live_models::LiveModelResolver> =
        std::sync::OnceLock::new();
    RESOLVER.get_or_init(openproxy_providers::live_models::LiveModelResolver::new)
}

/// Overall live-catalog budget for one `/v1/models` build: oracle
/// resolvers carry 5–30 s per-provider timeouts and run
/// sequentially, which can hang the list on a dead upstream; cap
/// the whole live phase (env `OPENPROXY_LIVE_MODELS_TIMEOUT_MS`,
/// default 8 s) and fall back to static ids past it.
fn live_models_budget() -> std::time::Duration {
    std::env::var("OPENPROXY_LIVE_MODELS_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map(std::time::Duration::from_millis)
        .unwrap_or_else(|| std::time::Duration::from_secs(8))
}

/// Live catalog flattened for the models-list merge (oracle
/// `rawModelIds` replacement + `liveModelKindById` +
/// `liveCapabilitiesById`, route.js:496-521).
struct LiveCatalogMerge {
    model_ids: Vec<String>,
    caps_by_id: std::collections::HashMap<String, Value>,
    kind_by_id: std::collections::HashMap<String, String>,
}

fn merge_live_catalog(catalog: &openproxy_providers::live_models::LiveCatalog) -> LiveCatalogMerge {
    let mut model_ids: Vec<String> = Vec::new();
    for id in catalog.model_ids() {
        let id = id.trim();
        if !id.is_empty() && !model_ids.iter().any(|m| m == id) {
            model_ids.push(id.to_string());
        }
    }
    let kind_by_id = catalog
        .models
        .iter()
        .filter_map(|m| {
            m.kind
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(|k| (m.id.clone(), k.to_string()))
        })
        .collect();
    LiveCatalogMerge {
        model_ids,
        caps_by_id: catalog.caps_by_id(),
        kind_by_id,
    }
}

/// Resolve one connection's live catalog within the remaining
/// budget. Any failure (resolver error, empty catalog, budget
/// exhausted) logs like the oracle (`Live model fetch failed for
/// …`, route.js:518-520) and returns `None` → static fallback;
/// `/v1/models` never fails on a live fetch.
/// `OPENPROXY_LIVE_MODELS_BASE_URL` is an operator/test seam
/// redirecting resolver origins (loopback mocks, self-hosted
/// gateways), forwarded as `base_url_override`.
async fn resolve_live_catalog(
    conn: &Value,
    provider_id: &str,
    deadline: tokio::time::Instant,
) -> Option<LiveCatalogMerge> {
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        eprintln!("Live model fetch failed for {provider_id}: live models budget exhausted");
        return None;
    }
    let creds = openproxy_providers::live_models::LiveModelCredentials::from_connection(conn);
    let options = openproxy_providers::live_models::LiveModelsOptions {
        force_refresh: false,
        base_url_override: std::env::var("OPENPROXY_LIVE_MODELS_BASE_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| v.trim().to_string()),
        timeout: Some(remaining),
    };
    match tokio::time::timeout(remaining, live_model_resolver().resolve(&creds, &options)).await {
        Ok(Ok(catalog)) if !catalog.models.is_empty() => Some(merge_live_catalog(&catalog)),
        Ok(Ok(_)) => {
            eprintln!("Live model fetch failed for {provider_id}: empty live catalog");
            None
        }
        Ok(Err(e)) => {
            eprintln!(
                "Live model fetch failed for {provider_id}: {}",
                openproxy_core::redact::redact_secrets(&e.to_string())
            );
            None
        }
        Err(_) => {
            eprintln!("Live model fetch failed for {provider_id}: timed out");
            None
        }
    }
}

/// GET /v1/models — oracle `buildModelsList([llm])`
/// (v1/models/route.js:343+): combos first, then models from active
/// DB connections (enabledModels / static catalog for the provider /
/// custom models / model aliases / dynamic compatible-node fetch,
/// output alias = node prefix), then the remaining static catalog.
/// Deduped by id, first occurrence wins; disabled models filtered.
/// Entries carry `capabilities` + `context_length` /
/// `max_completion_tokens` / `thinking_levels` (route.js:596-628;
/// combos aggregated, route.js:398-423), and the list is filtered
/// per API key (`filterModelsListForKey`, keyAccess.js:165-184):
/// a restricted key sees only its allowed combos/models.
/// Unfiltered LLM `/v1/models` list (oracle `buildModelsList(["llm"])`,
/// v1/models/route.js) plus the routing tables per-key filtering
/// needs. Shared by `GET /v1/models` and the single-model lookup
/// `GET /v1/models/{provider}/{model}` ([...model]/route.js:56-58
/// matches against this same catalog).
pub(crate) async fn build_v1_llm_models(
    state: &AppState,
    skip_dynamic_fetch: bool,
) -> v1_models_cache::ModelsList {
    // Exact-key cache over a snapshot of every DB input (see
    // `v1_models_cache`): identical inputs serve the previous
    // build, any mutation rebuilds, network-dependent builds
    // bypass. Output is identical to the uncached build below.
    v1_models_cache::build_v1_llm_models_cached(state, skip_dynamic_fetch).await
}

/// Uncached build from a pre-read snapshot — the snapshot is the
/// same one the cache key was derived from, so a racing mutation
/// cannot be cached under the pre-mutation key.
pub(crate) async fn build_v1_llm_models_uncached(
    snapshot: &v1_models_cache::ModelsSnapshot,
    skip_dynamic_fetch: bool,
) -> v1_models_cache::ModelsList {
    let mut data: Vec<Value> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut push = |data: &mut Vec<Value>, entry: Value| {
        if let Some(id) = entry.get("id").and_then(Value::as_str) {
            if seen.insert(id.to_string()) {
                data.push(entry);
            }
        }
    };

    // Combos first (oracle route.js:398-423).
    let combos = snapshot.combos.clone();
    for combo in &combos {
        let Some(_name) = combo
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let kind = combo.get("kind").and_then(Value::as_str);
        if matches!(kind, Some("webSearch") | Some("webFetch")) {
            continue; // LLM list only (oracle kindFilter)
        }
        push(&mut data, models_routes::v1_combo_entry(combo, &combos));
    }

    let disabled = &snapshot.disabled;
    let is_disabled = |alias: &str, model_id: &str| {
        disabled
            .get(alias)
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(model_id)))
    };
    let static_rows = v1_models_cache::static_catalog();
    let custom_models = &snapshot.custom_models;
    let model_aliases = &snapshot.model_aliases;
    let nodes = &snapshot.nodes;
    let node_prefix = |provider_id: &str| -> Option<String> {
        nodes
            .iter()
            .find(|n| n.get("id").and_then(Value::as_str) == Some(provider_id))
            .and_then(|n| n.get("prefix"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    // Connection-derived models (oracle route.js:466-640).
    let connections = &snapshot.connections;
    let mut seen_providers: std::collections::HashSet<String> = std::collections::HashSet::new();
    // One overall deadline for all live-catalog fetches in this
    // build (see `live_models_budget`).
    let live_deadline = tokio::time::Instant::now() + live_models_budget();
    for conn in connections {
        let Some(provider_id) = conn
            .get("provider")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !seen_providers.insert(provider_id.to_string()) {
            continue;
        }
        let psd = conn
            .get("providerSpecificData")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let static_alias = openproxy_core::constants::get_provider_alias_value(json!(provider_id))
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| provider_id.to_string());
        let output_alias = psd
            .get("prefix")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| node_prefix(provider_id))
            .unwrap_or_else(|| static_alias.clone());

        let mut model_ids: Vec<String> = Vec::new();
        let add_id = |model_ids: &mut Vec<String>, raw: &str| {
            let mut id = raw.trim().to_string();
            for prefix in [&output_alias, &static_alias, &provider_id.to_string()] {
                if let Some(rest) = id.strip_prefix(&format!("{prefix}/")) {
                    id = rest.to_string();
                    break;
                }
            }
            if !id.is_empty() && !model_ids.contains(&id) {
                model_ids.push(id);
            }
        };
        let enabled = psd.get("enabledModels").and_then(Value::as_array);
        let has_explicit_enabled_models = enabled.is_some_and(|a| !a.is_empty());
        if let Some(enabled) = enabled.filter(|a| !a.is_empty()) {
            for m in enabled {
                if let Some(m) = m.as_str() {
                    add_id(&mut model_ids, m);
                }
            }
        } else {
            for row in static_rows {
                let row_provider = row
                    .get("provider")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if row_provider == static_alias || row_provider == provider_id {
                    if let Some(m) = row.get("model").and_then(Value::as_str) {
                        add_id(&mut model_ids, m);
                    }
                }
            }
        }
        // Live catalog override (oracle route.js:496-521): for
        // live-resolver providers without explicit enabledModels,
        // the live ids replace the static base ids (custom/alias
        // ids still merge after, as in the oracle); failure keeps
        // the static ids. Caps/kinds ride along per model id.
        let mut live_merge: Option<LiveCatalogMerge> = None;
        if !has_explicit_enabled_models
            && openproxy_providers::live_models::LIVE_MODEL_PROVIDERS.contains(&provider_id)
        {
            if let Some(merge) = resolve_live_catalog(conn, provider_id, live_deadline).await {
                model_ids.clear();
                for id in &merge.model_ids {
                    add_id(&mut model_ids, id);
                }
                live_merge = Some(merge);
            }
        }
        for custom in custom_models {
            let alias = custom
                .get("providerAlias")
                .and_then(Value::as_str)
                .or_else(|| custom.get("provider").and_then(Value::as_str))
                .unwrap_or_default();
            if alias == static_alias || alias == output_alias || alias == provider_id {
                let ty = custom.get("type").and_then(Value::as_str).unwrap_or("llm");
                if ty != "llm" && ty != "imageToText" {
                    continue;
                }
                if let Some(id) = custom
                    .get("id")
                    .and_then(Value::as_str)
                    .or_else(|| custom.get("model").and_then(Value::as_str))
                {
                    add_id(&mut model_ids, id);
                }
            }
        }
        if let Some(aliases) = model_aliases.as_object() {
            for full in aliases.values().filter_map(Value::as_str) {
                if full.starts_with(&format!("{output_alias}/"))
                    || full.starts_with(&format!("{static_alias}/"))
                    || full.starts_with(&format!("{provider_id}/"))
                {
                    add_id(&mut model_ids, full);
                }
            }
        }
        let is_compatible = openproxy_core::constants::is_openai_compatible_provider(provider_id)
            || openproxy_core::constants::is_anthropic_compatible_provider(provider_id);
        if is_compatible && model_ids.is_empty() && !skip_dynamic_fetch {
            for id in fetch_compatible_model_ids(conn).await {
                add_id(&mut model_ids, &id);
            }
        }
        for model_id in model_ids {
            // Oracle kind resolution (route.js:575-585): static
            // registry kind wins, unknown ids fall to the heuristic;
            // non-LLM models stay out of the LLM list (custom
            // imageToText already filtered above).
            let kind = live_merge
                .as_ref()
                .and_then(|m| m.kind_by_id.get(&model_id))
                .cloned()
                .or_else(|| v1_models_subroutes::registry_first_kind(&output_alias, &model_id))
                .or_else(|| v1_models_subroutes::registry_first_kind(&static_alias, &model_id))
                .unwrap_or_else(|| {
                    openproxy_gateway::v1_models::infer_kind_from_unknown_model_id(&model_id)
                        .to_string()
                });
            if kind != "llm" {
                continue;
            }
            if is_disabled(&output_alias, &model_id)
                || is_disabled(&static_alias, &model_id)
                || is_disabled(provider_id, &model_id)
            {
                continue;
            }
            push(
                &mut data,
                models_routes::v1_model_entry(
                    &format!("{output_alias}/{model_id}"),
                    &output_alias,
                    provider_id,
                    &model_id,
                    None,
                    live_merge
                        .as_ref()
                        .and_then(|m| m.caps_by_id.get(&model_id)),
                ),
            );
        }
    }

    // Remaining static catalog + unconnected custom models (kept so
    // the list never shrinks vs the pre-round3 behavior).
    // Alias->provider-id resolution is a linear registry scan;
    // memoize per provider for this build (~170 providers, 1413 rows).
    let mut caps_provider_by_alias: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for row in static_rows {
        let (Some(provider), Some(model)) = (
            row.get("provider").and_then(Value::as_str),
            row.get("model").and_then(Value::as_str),
        ) else {
            continue;
        };
        if provider.is_empty() || model.is_empty() || is_disabled(provider, model) {
            continue;
        }
        // Static catalog rows are registry models: exact kind, so
        // embedding/tts/stt/image/video rows do not leak into the
        // LLM list (oracle route.js:440-455 kind filter).
        if v1_models_subroutes::registry_first_kind(provider, model)
            .is_some_and(|kind| kind != "llm")
        {
            continue;
        }
        let caps_provider = caps_provider_by_alias
            .entry(provider.to_string())
            .or_insert_with(|| {
                openproxy_core::constants::resolve_provider_id_value(json!(provider))
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_else(|| provider.to_string())
            })
            .clone();
        push(
            &mut data,
            models_routes::v1_model_entry(
                &format!("{provider}/{model}"),
                provider,
                &caps_provider,
                model,
                None,
                None,
            ),
        );
    }
    for custom in custom_models {
        let alias = custom
            .get("providerAlias")
            .and_then(Value::as_str)
            .or_else(|| custom.get("provider").and_then(Value::as_str))
            .unwrap_or_default();
        let id = custom
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| custom.get("model").and_then(Value::as_str))
            .unwrap_or_default()
            .trim();
        let ty = custom.get("type").and_then(Value::as_str).unwrap_or("llm");
        if alias.is_empty() || id.is_empty() || (ty != "llm" && ty != "imageToText") {
            continue;
        }
        let caps_provider = openproxy_core::constants::resolve_provider_id_value(json!(alias))
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| alias.to_string());
        push(
            &mut data,
            models_routes::v1_model_entry(
                &format!("{alias}/{id}"),
                alias,
                &caps_provider,
                id,
                Some(ty),
                None,
            ),
        );
    }

    (Arc::new(data), combos, model_aliases.clone(), nodes.clone())
}

async fn v1_models_get(
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    let skip_dynamic_fetch = headers
        .get("x-9r-internal-models-fetch")
        .and_then(|v| v.to_str().ok())
        == Some("1");
    // Per-key filtering (oracle GET route.js:677-695 ->
    // filterModelsListForKey): unrestricted/no/unknown key = full list.
    let restricted = models_routes::restricted_key_allow(
        &state.store,
        &headers,
        key_access::query_key_owned(&uri).as_deref(),
    );
    // Both paths finish through `ModelsBody::respond`: ETag /
    // If-None-Match (304) and gzip when accepted, exact identity
    // bytes otherwise. CORS headers ride on 200 and 304 alike.
    let finish = |mut resp: Response| {
        if let Some(map) = v1::cors_headers_chat().as_object() {
            resp.headers_mut().extend(cors_headers(map));
        }
        resp
    };
    // Unrestricted polls serve the cached serialized body (same
    // exact-key invalidation as the list cache, precompressed
    // gzip variant included); restricted keys and
    // network-dependent builds take the list path below.
    if restricted.is_none() {
        if let Some(body) = v1_models_cache::v1_models_body_cached(&state, skip_dynamic_fetch).await
        {
            return finish(body.respond(&headers));
        }
    }
    let (data, combos, model_aliases, nodes) =
        build_v1_llm_models(&state, skip_dynamic_fetch).await;
    let data: std::borrow::Cow<'_, [Value]> = match restricted {
        Some(allow) => std::borrow::Cow::Owned(models_routes::filter_v1_models_for_allow(
            &data,
            &allow,
            &combos,
            &model_aliases,
            &nodes,
            models_routes::claude_oauth_fallback(&state.store),
        )),
        None => std::borrow::Cow::Borrowed(&data),
    };

    // Serialize the slice directly: `json!({"data": data})` would
    // clone the whole ~1031-entry tree into a fresh Value first.
    let mut body = b"{\"object\":\"list\",\"data\":".to_vec();
    body.extend_from_slice(&serde_json::to_vec(&*data).unwrap_or_else(|_| b"[]".to_vec()));
    body.push(b'}');
    finish(v1_models_cache::ModelsBody::from_vec(body).respond(&headers))
}

/// POST /v1/embeddings — oracle `handleEmbeddings`
/// (embeddings.js:97-170): credential + fallback loop mirroring
/// chat, exhausted status `lastStatus || lastErrorCode || 503`.
/// Proxy to wired OpenAI-compatible embeddings endpoints.
pub async fn v1_embeddings_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(body): Json<Value>,
) -> Response {
    let requested = match v1_str(&body, "model") {
        Some(m) => m.to_string(),
        None => return v1_chat_error(StatusCode::BAD_REQUEST, "Missing model"),
    };
    if body.get("input").is_none() {
        return v1_chat_error(StatusCode::BAD_REQUEST, "Input is required");
    }
    // Oracle embeddings.js:79-89: enforceKeyAccessResolved on the
    // getModelInfo-resolved provider/model, before credential lookup.
    if let Some(denied) = key_access::enforce_key_access_for_model_string(
        &state.store,
        &headers,
        key_access::query_key_owned(&uri).as_deref(),
        &requested,
    ) {
        return denied;
    }
    let body = std::sync::Arc::new(body);
    run_v1_rotation(
        state.store.clone(),
        &requested,
        V1TargetKind::Embeddings,
        v1_chat_error,
        v1::cors_headers_chat(),
        RotationExhausted::LastStatus,
        move |target| {
            let state = state.clone();
            let body = (*body).clone();
            async move { v1_embeddings_attempt(&state, target, body).await }
        },
    )
    .await
}

// ---- Round 6 media dispatch (embeddings/TTS/STT/images) ----

/// Send one media request; transport failure records the account outcome
/// and returns a 502 attempt. Callers record HTTP outcomes themselves.
async fn media_send(
    state: &AppState,
    target: &ResolvedChatTarget,
    request: reqwest::RequestBuilder,
) -> Result<(u16, Vec<u8>, String), ChatAttempt> {
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            let content_type = response
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("application/json")
                .to_string();
            match read_body_capped(response, MAX_UPSTREAM_MEDIA_BYTES).await {
                Ok(bytes) => Ok((status, bytes.to_vec(), content_type)),
                Err(error) => {
                    let message = format!("upstream body read failed: {error}");
                    let should_fallback =
                        record_account_outcome(&state.store, target, 502, &message);
                    Err(ChatAttempt::from_response(
                        v1_chat_error(StatusCode::BAD_GATEWAY, &message),
                        should_fallback,
                        message,
                    ))
                }
            }
        }
        Err(error) => {
            let message = format!("upstream request failed: {error}");
            let should_fallback = record_account_outcome(&state.store, target, 502, &message);
            Err(ChatAttempt::from_response(
                v1_chat_error(StatusCode::BAD_GATEWAY, &message),
                should_fallback,
                message,
            ))
        }
    }
}

fn media_client(_target: &ResolvedChatTarget) -> reqwest::Client {
    shared_http_client(180).unwrap_or_else(|_| reqwest::Client::new())
}

fn target_psd_str(target: &ResolvedChatTarget, key: &str) -> Option<String> {
    target
        .connection
        .as_ref()
        .and_then(|connection| connection.get("providerSpecificData"))
        .and_then(|psd| psd_str(psd, key))
        .map(str::to_string)
}

fn media_json_request(
    target: &ResolvedChatTarget,
    url: &str,
    body: &Value,
    extra_headers: &[(String, String)],
) -> reqwest::RequestBuilder {
    let mut request = media_client(target).post(url).json(body);
    request = apply_headers(request, &target.send_headers(false));
    apply_headers(request, extra_headers)
}

/// Record + passthrough an upstream media error.
fn media_upstream_error(
    state: &AppState,
    target: &ResolvedChatTarget,
    status: u16,
    bytes: Vec<u8>,
    content_type: &str,
) -> ChatAttempt {
    let text = String::from_utf8_lossy(&bytes).to_string();
    let should_fallback = record_account_outcome(&state.store, target, status, &text);
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut response = Response::new(axum::body::Body::from(bytes));
    *response.status_mut() = code;
    if let Ok(value) = HeaderValue::from_str(content_type) {
        response
            .headers_mut()
            .insert(axum::http::header::CONTENT_TYPE, value);
    }
    ChatAttempt::from_response(response, should_fallback, text)
}

fn media_json_success(state: &AppState, target: &ResolvedChatTarget, value: Value) -> ChatAttempt {
    record_account_outcome(&state.store, target, 200, "");
    ChatAttempt::from_response(Json(value).into_response(), false, String::new())
}

fn media_audio_success(
    state: &AppState,
    target: &ResolvedChatTarget,
    bytes: Vec<u8>,
    content_type: &str,
) -> ChatAttempt {
    record_account_outcome(&state.store, target, 200, "");
    let mut response = Response::new(axum::body::Body::from(bytes));
    if let Ok(value) = HeaderValue::from_str(content_type) {
        response
            .headers_mut()
            .insert(axum::http::header::CONTENT_TYPE, value);
    }
    ChatAttempt::from_response(response, false, String::new())
}

fn b64_decode(value: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(value.trim())
        .ok()
}

fn b64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn hex_decode(value: &str) -> Option<Vec<u8>> {
    let clean = value.trim();
    if !clean.len().is_multiple_of(2) {
        return None;
    }
    (0..clean.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&clean[i..i + 2], 16).ok())
        .collect()
}

/// How an upstream-supplied URL (fal.ai `status_url` /
/// `response_url` in the submit response) may be fetched. The URL
/// is chosen by the upstream, not the operator: fetching it with
/// the provider credential and redirect-following (the previous
/// behaviour) let a hostile/compromised upstream aim the server
/// at internal/metadata addresses and collect the response.
/// Same-origin as the configured target stays allowed (loopback
/// mocks and private provider bases are operator-configured);
/// anything else must be public https, resolve-validate-pinned
/// per redirect hop, with credential headers dropped unless the
/// hop host is the target host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpstreamUrlClass {
    SameOrigin,
    PublicHttps,
    Blocked,
}

fn upstream_supplied_url_class(url: &str, target_url: &str) -> UpstreamUrlClass {
    let (Ok(parsed), Ok(target)) = (reqwest::Url::parse(url), reqwest::Url::parse(target_url))
    else {
        return UpstreamUrlClass::Blocked;
    };
    let origin = |u: &reqwest::Url| {
        (
            u.scheme().to_string(),
            u.host_str().unwrap_or_default().to_lowercase(),
            u.port_or_known_default(),
        )
    };
    if parsed.username().is_empty()
        && parsed.password().is_none()
        && origin(&parsed) == origin(&target)
    {
        return UpstreamUrlClass::SameOrigin;
    }
    if parsed.scheme() == "https" && openproxy_core::ssrf_guard::assert_public_url(url).is_ok() {
        return UpstreamUrlClass::PublicHttps;
    }
    UpstreamUrlClass::Blocked
}

fn media_blocked_url_attempt(
    state: &AppState,
    target: &ResolvedChatTarget,
    message: &str,
) -> ChatAttempt {
    let should_fallback = record_account_outcome(&state.store, target, 502, message);
    ChatAttempt::from_response(
        v1_chat_error(StatusCode::BAD_GATEWAY, message),
        should_fallback,
        message.to_string(),
    )
}

/// GET an upstream-supplied URL under [`UpstreamUrlClass`] rules,
/// following at most 5 redirects, re-classifying every hop (so a
/// same-origin or public-https URL cannot redirect to a private
/// address or downgrade to plain http off-origin).
async fn media_get_upstream_supplied(
    state: &AppState,
    target: &ResolvedChatTarget,
    url: &str,
    extra_headers: &[(String, String)],
) -> Result<(u16, Vec<u8>, String), ChatAttempt> {
    let target_host = reqwest::Url::parse(&target.url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_lowercase));
    let mut current = url.to_string();
    for _ in 0..=5 {
        let class = upstream_supplied_url_class(&current, &target.url);
        if class == UpstreamUrlClass::Blocked {
            return Err(media_blocked_url_attempt(
                state,
                target,
                "upstream supplied a blocked URL",
            ));
        }
        let hop_host = reqwest::Url::parse(&current)
            .ok()
            .and_then(|u| u.host_str().map(str::to_lowercase));
        let mut headers = target.send_headers(false);
        headers.extend(extra_headers.iter().cloned());
        if hop_host != target_host {
            headers.retain(|(name, _)| {
                !matches!(
                    name.to_ascii_lowercase().as_str(),
                    "authorization" | "cookie" | "x-api-key" | "x-goog-api-key" | "api-key"
                )
            });
        }
        let response = match class {
            UpstreamUrlClass::SameOrigin => {
                let client = reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(180))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .map_err(|e| media_blocked_url_attempt(state, target, &e.to_string()))?;
                let mut request = client.get(&current);
                request = apply_headers(request, &headers);
                request.send().await.map_err(|e| {
                    media_blocked_url_attempt(
                        state,
                        target,
                        &format!("upstream request failed: {e}"),
                    )
                })?
            }
            UpstreamUrlClass::PublicHttps => {
                let pinned = openproxy_core::ssrf_guard::resolve_pinned_target(&current, true)
                    .await
                    .map_err(|e| media_blocked_url_attempt(state, target, &e))?;
                let header_refs: Vec<(&str, &str)> = headers
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                openproxy_core::ssrf_guard::send_pinned_once(
                    &pinned,
                    "GET",
                    &header_refs,
                    None,
                    std::time::Duration::from_secs(180),
                )
                .await
                .map_err(|e| {
                    media_blocked_url_attempt(
                        state,
                        target,
                        &format!("upstream request failed: {e}"),
                    )
                })?
            }
            UpstreamUrlClass::Blocked => unreachable!("classified above"),
        };
        let status = response.status().as_u16();
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if (300..400).contains(&status) && location.is_some() {
            let location = location.unwrap_or_default();
            current = reqwest::Url::parse(&current)
                .and_then(|base| base.join(&location))
                .map(|u| u.to_string())
                .unwrap_or(location);
            continue;
        }
        let content_type = response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/json")
            .to_string();
        let bytes = read_body_capped(response, MAX_UPSTREAM_MEDIA_BYTES)
            .await
            .map_err(|e| {
                media_blocked_url_attempt(state, target, &format!("upstream body read failed: {e}"))
            })?;
        return Ok((status, bytes.to_vec(), content_type));
    }
    Err(media_blocked_url_attempt(
        state,
        target,
        "upstream supplied URL exceeded the redirect limit",
    ))
}

/// Poll a JSON GET until `done` returns Some(result) or attempts exhaust.
/// `upstream_supplied` marks a URL taken from the upstream response
/// (fal.ai status/response URLs) rather than constructed from the
/// configured target; those go through
/// [`media_get_upstream_supplied`].
async fn media_poll_json(
    state: &AppState,
    target: &ResolvedChatTarget,
    url: &str,
    extra_headers: &[(String, String)],
    upstream_supplied: bool,
    mut done: impl FnMut(&Value) -> Option<Result<Value, String>>,
) -> Result<Value, ChatAttempt> {
    for attempt in 0..90 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        let (status, bytes, content_type) = if upstream_supplied {
            media_get_upstream_supplied(state, target, url, extra_headers).await?
        } else {
            let mut request = media_client(target).get(url);
            request = apply_headers(request, &target.send_headers(false));
            request = apply_headers(request, extra_headers);
            media_send(state, target, request).await?
        };
        if !(200..300).contains(&(status as i32)) {
            return Err(media_upstream_error(
                state,
                target,
                status,
                bytes,
                &content_type,
            ));
        }
        let value: Value =
            openproxy_core::json_depth::parse_guarded_json_slice(&bytes).unwrap_or(Value::Null);
        if let Some(result) = done(&value) {
            return result.map_err(|message| {
                let should_fallback = record_account_outcome(&state.store, target, 502, &message);
                ChatAttempt::from_response(
                    v1_chat_error(StatusCode::BAD_GATEWAY, &message),
                    should_fallback,
                    message,
                )
            });
        }
    }
    let message = "media polling timeout".to_string();
    let should_fallback = record_account_outcome(&state.store, target, 504, &message);
    Err(ChatAttempt::from_response(
        v1_chat_error(StatusCode::GATEWAY_TIMEOUT, &message),
        should_fallback,
        message,
    ))
}

async fn v1_embeddings_attempt(
    state: &AppState,
    mut target: ResolvedChatTarget,
    body: Value,
) -> ChatAttempt {
    if let Err(message) = prepare_target_credentials(state, &mut target).await {
        return ChatAttempt::local_error(StatusCode::BAD_GATEWAY, &message);
    }
    if target.native_format == "embeddings-gemini" {
        // Oracle gemini embeddings: embedContent / batchEmbedContents.
        let input = body.get("input").cloned().unwrap_or(Value::Null);
        let texts: Vec<String> = match &input {
            Value::String(text) => vec![text.clone()],
            Value::Array(items) => items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        };
        if texts.is_empty() {
            return ChatAttempt::local_error(
                StatusCode::BAD_REQUEST,
                "input must be a string or array of strings",
            );
        }
        let (url, upstream_body) = if texts.len() == 1 {
            (
                target.url.clone(),
                json!({
                    "model": format!("models/{}", target.model),
                    "content": {"parts": [{"text": texts[0]}]},
                }),
            )
        } else {
            (
                target.url.replace(":embedContent", ":batchEmbedContents"),
                json!({
                    "requests": texts.iter().map(|text| json!({
                        "model": format!("models/{}", target.model),
                        "content": {"parts": [{"text": text}]},
                    })).collect::<Vec<_>>(),
                }),
            )
        };
        let request = media_json_request(&target, &url, &upstream_body, &[]);
        return match media_send(state, &target, request).await {
            Ok((status, bytes, content_type)) => {
                if !(200..300).contains(&(status as i32)) {
                    return media_upstream_error(state, &target, status, bytes, &content_type);
                }
                let value: Value = openproxy_core::json_depth::parse_guarded_json_slice(&bytes)
                    .unwrap_or(Value::Null);
                let embeddings: Vec<Value> =
                    if let Some(list) = value.get("embeddings").and_then(Value::as_array) {
                        list.iter()
                            .map(|item| item.get("values").cloned().unwrap_or(json!([])))
                            .collect()
                    } else if let Some(values) = value
                        .get("embedding")
                        .and_then(|embedding| embedding.get("values"))
                    {
                        vec![values.clone()]
                    } else {
                        Vec::new()
                    };
                let data: Vec<Value> = embeddings
                    .into_iter()
                    .enumerate()
                    .map(|(index, embedding)| {
                        json!({"object": "embedding", "index": index, "embedding": embedding})
                    })
                    .collect();
                media_json_success(
                    state,
                    &target,
                    json!({"object": "list", "data": data, "model": target.model, "usage": {"prompt_tokens": 0, "total_tokens": 0}}),
                )
            }
            Err(attempt) => attempt,
        };
    }
    // OpenAI-shape embeddings (catalog + service adapters).
    let mut upstream_body = body.clone();
    if let Some(object) = upstream_body.as_object_mut() {
        object.insert("model".to_string(), json!(target.model));
    }
    let request = media_json_request(&target, &target.url.clone(), &upstream_body, &[]);
    match media_send(state, &target, request).await {
        Ok((status, bytes, content_type)) => {
            if !(200..300).contains(&(status as i32)) {
                return media_upstream_error(state, &target, status, bytes, &content_type);
            }
            record_account_outcome(&state.store, &target, status, "");
            let code = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
            let mut response = Response::new(axum::body::Body::from(bytes));
            *response.status_mut() = code;
            if let Ok(value) = HeaderValue::from_str(&content_type) {
                response
                    .headers_mut()
                    .insert(axum::http::header::CONTENT_TYPE, value);
            }
            ChatAttempt::from_response(response, false, String::new())
        }
        Err(attempt) => attempt,
    }
}

/// POST /v1/audio/speech — oracle `handleTts` (tts.js:87-127):
/// combo expansion + credential fallback loop, exhausted status
/// `lastStatus || lastErrorCode || 503`. Proxy JSON TTS to wired
/// providers (openai / openai-compatible).
async fn v1_audio_speech_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(body): Json<Value>,
) -> Response {
    let requested = match v1_str(&body, "model") {
        Some(m) => m.to_string(),
        None => return v1_chat_error(StatusCode::BAD_REQUEST, "Missing model"),
    };
    if v1_str(&body, "input").is_none() {
        return v1_chat_error(StatusCode::BAD_REQUEST, "Input is required");
    }
    // Oracle tts.js:45-50: enforceKeyAccess before combo expansion.
    if let Some(denied) = key_access::enforce_key_access(
        &state.store,
        &headers,
        key_access::query_key_owned(&uri).as_deref(),
        &requested,
    ) {
        return denied;
    }
    let body = std::sync::Arc::new(body);
    run_v1_rotation(
        state.store.clone(),
        &requested,
        V1TargetKind::Speech,
        v1_chat_error,
        v1::cors_headers_chat(),
        RotationExhausted::LastStatus,
        move |target| {
            let state = state.clone();
            let body = (*body).clone();
            async move { v1_audio_speech_attempt(&state, target, body).await }
        },
    )
    .await
}

fn pcm_to_wav(pcm: &[u8]) -> Vec<u8> {
    // Gemini TTS: PCM L16 mono @ 24kHz (oracle gemini.js).
    let sample_rate: u32 = 24000;
    let channels: u16 = 1;
    let bits: u16 = 16;
    let byte_rate = sample_rate * u32::from(channels) * u32::from(bits) / 8;
    let block_align = channels * bits / 8;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// Boxed non-inlined boundary (round 41 binary trim, same
/// pattern as `v1_chat_attempt`): as a plain `async fn` awaited
/// through the generic `run_v1_rotation` closure, LLVM cloned
/// its `poll` state machine into 2 codegen units (118,303 B
/// total in the release rlib at 08b023a, the largest remaining
/// duplicate). The wrapper leaves one copy reached through the
/// vtable; behavior is unchanged apart from one allocation per
/// speech attempt, on a path that already does upstream HTTP.
#[inline(never)]
fn v1_audio_speech_attempt<'a>(
    state: &'a AppState,
    target: ResolvedChatTarget,
    body: Value,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ChatAttempt> + Send + 'a>> {
    Box::pin(v1_audio_speech_attempt_inner(state, target, body))
}

async fn v1_audio_speech_attempt_inner(
    state: &AppState,
    mut target: ResolvedChatTarget,
    body: Value,
) -> ChatAttempt {
    if let Err(message) = prepare_target_credentials(state, &mut target).await {
        return ChatAttempt::local_error(StatusCode::BAD_GATEWAY, &message);
    }
    // Deployment-provider audio (nlpcloud speech-t5): vendor plan +
    // reply translation live in v1_extra_routes; wrap its outcome
    // for the rotation driver exactly like the other attempts.
    if target.deployment
        && openproxy_providers::executors_deployment::supports_audio(&target.provider)
    {
        let out = v1_extra_routes::deployment_speech_attempt(
            state,
            &target.provider,
            &target.model,
            &target.api_key,
            target.connection.as_ref(),
            &body,
        )
        .await;
        return ChatAttempt::from_response(out.response, out.should_fallback, out.error);
    }
    // Precise TTS transports (google-tts/edge-tts/local-device).
    if let Some(attempt) =
        precise_dispatch::precise_speech_attempt(state, target.clone(), body.clone()).await
    {
        return attempt;
    }
    let text = body
        .get("input")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let voice = body
        .get("voice")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| target_psd_str(&target, "voiceId"));
    let format = body
        .get("response_format")
        .and_then(Value::as_str)
        .unwrap_or("mp3")
        .to_string();
    let audio_ct = match format.as_str() {
        "wav" => "audio/wav",
        "opus" => "audio/opus",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "pcm" => "audio/pcm",
        _ => "audio/mpeg",
    };
    let model = target.model.clone();
    // (url, body, extra headers, decode mode)
    let (url, upstream_body, extra, mode): (String, Value, Vec<(String, String)>, &str) =
        match target.native_format.as_str() {
            "speech-openrouter" => {
                // Oracle openrouter TTS: chat completions audio modality,
                // model/voice split on last slash when voice not given.
                let (tts_model, tts_voice) = match (&voice, model.rsplit_once('/')) {
                    (Some(voice), _) => (model.clone(), voice.clone()),
                    (None, Some((prefix, suffix))) => (prefix.to_string(), suffix.to_string()),
                    (None, None) => (model.clone(), "alloy".to_string()),
                };
                (
                    target.url.clone(),
                    json!({
                        "model": tts_model,
                        "messages": [{"role": "user", "content": text}],
                        "modalities": ["text", "audio"],
                        "audio": {"voice": tts_voice, "format": "wav"},
                        "stream": true,
                    }),
                    Vec::new(),
                    "openrouter-audio",
                )
            }
            "speech-xiaomi-mimo" => (
                target.url.clone(),
                json!({
                    "model": model,
                    "messages": [{"role": "assistant", "content": text}],
                    "audio": {"format": "wav", "voice": voice.clone().unwrap_or_else(|| "mimo_default".to_string())},
                }),
                Vec::new(),
                "xiaomi-audio",
            ),
            "speech-elevenlabs" => (
                format!(
                    "{}/{}",
                    target.url.trim_end_matches('/'),
                    escape_path_segment(voice.as_deref().unwrap_or("21m00Tcm4TlvDq8ikWAM"))
                ),
                json!({"text": text, "model_id": model}),
                vec![("Accept".to_string(), "audio/mpeg".to_string())],
                "binary",
            ),
            "speech-gemini" => (
                target.url.clone(),
                json!({
                    "contents": [{"parts": [{"text": format!("Say: {text}")}]}],
                    "generationConfig": {
                        "responseModalities": ["AUDIO"],
                        "speechConfig": {"voiceConfig": {"prebuiltVoiceConfig": {"voiceName": voice.clone().unwrap_or_else(|| "Kore".to_string())}}},
                    },
                }),
                Vec::new(),
                "gemini-audio",
            ),
            "speech-minimax" => (
                target.url.clone(),
                json!({
                    "model": if model.is_empty() { "speech-2.8-hd".to_string() } else { model.clone() },
                    "text": text,
                    "stream": false,
                    "language_boost": "auto",
                    "output_format": "hex",
                    "voice_setting": {"voice_id": voice.clone().unwrap_or_else(|| "English_expressive_narrator".to_string()), "speed": 1, "vol": 1, "pitch": 0},
                    "audio_setting": {"sample_rate": 32000, "bitrate": 128000, "format": "mp3", "channel": 1},
                }),
                Vec::new(),
                "minimax-audio",
            ),
            "speech-cartesia" => {
                let mut upstream = json!({
                    "model_id": if model.is_empty() { "sonic-2".to_string() } else { model.clone() },
                    "transcript": text,
                    "output_format": {"container": "mp3", "bit_rate": 128000, "sample_rate": 44100},
                });
                if let Some(voice) = &voice {
                    upstream["voice"] = json!({"mode": "id", "id": voice});
                }
                (
                    target.url.clone(),
                    upstream,
                    vec![("Cartesia-Version".to_string(), "2024-06-10".to_string())],
                    "binary",
                )
            }
            "speech-fish-audio" => {
                let mut upstream = json!({"text": text, "format": "mp3"});
                if let Some(voice) = &voice {
                    upstream["reference_id"] = json!(voice);
                }
                (
                    target.url.clone(),
                    upstream,
                    vec![(
                        "model".to_string(),
                        if model.is_empty() {
                            "s2.1-pro-free".to_string()
                        } else {
                            model.clone()
                        },
                    )],
                    "binary",
                )
            }
            "speech-inworld" => (
                target.url.clone(),
                json!({
                    "text": text,
                    "voiceId": voice.clone().unwrap_or_else(|| "Alex".to_string()),
                    "modelId": if model.is_empty() { "inworld-tts-1.5-mini".to_string() } else { model.clone() },
                    "audioConfig": {"audioEncoding": "MP3"},
                }),
                Vec::new(),
                "inworld-audio",
            ),
            "speech-playht" => {
                // Oracle playht: stored key is "userId:apiKey".
                let stored = target.stored_api_key();
                let (user_id, key) = match stored.split_once(':') {
                    Some((user, key)) => (user.to_string(), key.to_string()),
                    None => (
                        target_psd_str(&target, "userId").unwrap_or_default(),
                        stored.to_string(),
                    ),
                };
                target.api_key = key;
                target.auth = V1Auth::Combined {
                    header: "Authorization".to_string(),
                    scheme: "bearer".to_string(),
                };
                (
                    target.url.clone(),
                    json!({
                        "text": text,
                        "voice": voice.clone().unwrap_or_else(|| "s3://voice-cloning-zero-shot/d9ff78ba-d016-47f6-b0ef-dd630f59414e/female-cs/manifest.json".to_string()),
                        "voice_engine": if model.is_empty() { "PlayDialog".to_string() } else { model.clone() },
                        "output_format": "mp3",
                        "speed": 1,
                    }),
                    vec![
                        ("Accept".to_string(), "audio/mpeg".to_string()),
                        ("X-USER-ID".to_string(), user_id),
                    ],
                    "binary",
                )
            }
            "speech-coqui" => {
                let mut upstream = json!({"text": text});
                if let Some(voice) = &voice {
                    upstream["speaker_id"] = json!(voice);
                }
                (target.url.clone(), upstream, Vec::new(), "binary-wav")
            }
            "speech-tortoise" => (
                target.url.clone(),
                json!({"text": text, "voice": voice.clone().unwrap_or_else(|| "random".to_string())}),
                Vec::new(),
                "binary-wav",
            ),
            "speech-aws-polly" => (
                target.url.clone(),
                json!({
                    "Text": text,
                    "VoiceId": voice.clone().unwrap_or_else(|| "Joanna".to_string()),
                    "OutputFormat": "mp3",
                    "Engine": if model.is_empty() { "standard".to_string() } else { model.clone() },
                }),
                Vec::new(),
                "polly",
            ),
            _ => {
                // speech-openai and any OpenAI-shape service config.
                let mut upstream = body.clone();
                if let Some(object) = upstream.as_object_mut() {
                    object.insert("model".to_string(), json!(model));
                }
                (target.url.clone(), upstream, Vec::new(), "binary")
            }
        };
    let mut headers = target.send_headers(false);
    if mode == "polly" {
        // SigV4-sign the Polly JSON request (unsigned only behind an
        // explicit baseUrl override with no AWS credentials, mirroring
        // bedrock).
        let body_bytes = serde_json::to_vec(&upstream_body).unwrap_or_default();
        let creds = json!({
            "apiKey": target.stored_api_key(),
            "providerSpecificData": target.connection.as_ref()
                .and_then(|c| c.get("providerSpecificData")).cloned().unwrap_or_else(|| json!({})),
        });
        match openproxy_core::aws_credentials::resolve_aws_credentials(&creds) {
            Ok(resolved) => {
                let sign_headers = [
                    ("Content-Type".to_string(), "application/json".to_string()),
                    ("Accept".to_string(), "audio/mpeg".to_string()),
                ];
                match openproxy_core::aws_sigv4::sign_aws_request(
                    &openproxy_core::aws_sigv4::SignRequest {
                        method: "POST".to_string(),
                        url: url.clone(),
                        headers: sign_headers
                            .iter()
                            .map(|(k, v)| {
                                (
                                    k.clone(),
                                    openproxy_core::aws_sigv4::HeaderValue::Text(v.clone()),
                                )
                            })
                            .collect(),
                        body: openproxy_core::aws_sigv4::Body::Bytes(body_bytes),
                        region: resolved.region.clone(),
                        service: "polly".to_string(),
                        credentials: openproxy_core::aws_sigv4::Credentials {
                            access_key_id: resolved.access_key_id.clone(),
                            secret_access_key: resolved.secret_access_key.clone(),
                            session_token: resolved.session_token.clone(),
                        },
                        double_encode_path: true,
                        date: openproxy_core::aws_sigv4::SigningTime::Now,
                    },
                ) {
                    Ok(signed) => {
                        headers = signed
                            .pairs
                            .iter()
                            .filter_map(|(name, value)| match value {
                                openproxy_core::aws_sigv4::HeaderValue::Text(text) => {
                                    Some((name.clone(), text.clone()))
                                }
                                _ => None,
                            })
                            .collect();
                    }
                    Err(error) => {
                        return ChatAttempt::local_error(
                            StatusCode::BAD_GATEWAY,
                            &format!("AWS Polly signing failed: {}", error.message()),
                        );
                    }
                }
            }
            Err(error) => {
                if !target.base_override {
                    return ChatAttempt::local_error(
                        StatusCode::BAD_REQUEST,
                        &format!("AWS Polly credentials unresolved: {error}"),
                    );
                }
            }
        }
    }
    let mut request = media_client(&target).post(&url).json(&upstream_body);
    request = apply_headers(request, &headers);
    request = apply_headers(request, &extra);
    let (status, bytes, content_type) = match media_send(state, &target, request).await {
        Ok(result) => result,
        Err(attempt) => return attempt,
    };
    if !(200..300).contains(&(status as i32)) {
        return media_upstream_error(state, &target, status, bytes, &content_type);
    }
    let decoded: Option<(Vec<u8>, &str)> = match mode {
        "binary" | "polly" => Some((bytes.to_vec(), audio_ct)),
        "binary-wav" => Some((bytes.to_vec(), "audio/wav")),
        "openrouter-audio" => {
            let text_body = String::from_utf8_lossy(&bytes);
            let mut audio = Vec::new();
            for chunk in parse_sse_chunks(&text_body) {
                if let Some(data) = chunk
                    .pointer("/choices/0/delta/audio/data")
                    .and_then(Value::as_str)
                {
                    if let Some(part) = b64_decode(data) {
                        audio.extend(part);
                    }
                }
            }
            if audio.is_empty() {
                None
            } else {
                Some((audio, "audio/wav"))
            }
        }
        "xiaomi-audio" => {
            let value: Value =
                openproxy_core::json_depth::parse_guarded_json_slice(&bytes).unwrap_or(Value::Null);
            value
                .pointer("/choices/0/message/audio/data")
                .and_then(Value::as_str)
                .and_then(b64_decode)
                .map(|audio| (audio, "audio/wav"))
        }
        "gemini-audio" => {
            let value: Value =
                openproxy_core::json_depth::parse_guarded_json_slice(&bytes).unwrap_or(Value::Null);
            let mut audio = None;
            if let Some(parts) = value
                .pointer("/candidates/0/content/parts")
                .and_then(Value::as_array)
            {
                for part in parts {
                    if let Some(data) = part.pointer("/inlineData/data").and_then(Value::as_str) {
                        audio = b64_decode(data).map(|pcm| (pcm_to_wav(&pcm), "audio/wav"));
                        break;
                    }
                }
            }
            audio
        }
        "minimax-audio" => {
            let value: Value =
                openproxy_core::json_depth::parse_guarded_json_slice(&bytes).unwrap_or(Value::Null);
            let base_resp = value.get("base_resp").cloned().unwrap_or(Value::Null);
            let status_code = base_resp
                .get("status_code")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if status_code != 0 {
                let message = base_resp
                    .get("status_msg")
                    .and_then(Value::as_str)
                    .unwrap_or("MiniMax TTS upstream error")
                    .to_string();
                let should_fallback = record_account_outcome(&state.store, &target, 502, &message);
                return ChatAttempt::from_response(
                    v1_chat_error(StatusCode::BAD_GATEWAY, &message),
                    should_fallback,
                    message,
                );
            }
            value
                .pointer("/data/audio")
                .and_then(Value::as_str)
                .and_then(hex_decode)
                .map(|audio| (audio, "audio/mpeg"))
        }
        "inworld-audio" => {
            let value: Value =
                openproxy_core::json_depth::parse_guarded_json_slice(&bytes).unwrap_or(Value::Null);
            value
                .get("audioContent")
                .and_then(Value::as_str)
                .and_then(b64_decode)
                .map(|audio| (audio, "audio/mpeg"))
        }
        _ => None,
    };
    match decoded {
        Some((audio, ct)) => media_audio_success(state, &target, audio, ct),
        None => {
            let message = format!("{} TTS returned no audio", target.provider);
            let should_fallback = record_account_outcome(&state.store, &target, 502, &message);
            ChatAttempt::from_response(
                v1_chat_error(StatusCode::BAD_GATEWAY, &message),
                should_fallback,
                message,
            )
        }
    }
}

fn multipart_field_str(body: &str, name: &str) -> Option<String> {
    // Very small parser for text form fields in multipart bodies.
    let needle = format!("name=\"{name}\"");
    let idx = body.find(&needle)?;
    let rest = &body[idx..];
    let sep = rest.find("\r\n\r\n").or_else(|| rest.find("\n\n"))?;
    let after = &rest[sep
        + if rest[sep..].starts_with("\r\n\r\n") {
            4
        } else {
            2
        }..];
    let end = after
        .find("\r\n--")
        .or_else(|| after.find("\n--"))
        .unwrap_or(after.len());
    Some(after[..end].trim_end_matches('\r').to_string())
}

/// Replace the `model` text field value in a multipart body with
/// the resolved bare model (combo members / aliases must not leak
/// the requested combo name upstream). Byte-level splice so binary
/// file parts are untouched; no-op when the field is not found.
fn multipart_replace_model(bytes: &[u8], model: &str) -> Vec<u8> {
    let needle = b"name=\"model\"";
    let Some(idx) = bytes.windows(needle.len()).position(|w| w == needle) else {
        return bytes.to_vec();
    };
    let rest = &bytes[idx..];
    let Some(sep) = rest
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| (p, 4))
        .or_else(|| rest.windows(2).position(|w| w == b"\n\n").map(|p| (p, 2)))
    else {
        return bytes.to_vec();
    };
    let value_start = idx + sep.0 + sep.1;
    let tail = &bytes[value_start..];
    let value_len = tail
        .windows(4)
        .position(|w| w == b"\r\n--")
        .or_else(|| tail.windows(3).position(|w| w == b"\n--"))
        .unwrap_or(tail.len());
    let mut out = Vec::with_capacity(bytes.len() + model.len());
    out.extend_from_slice(&bytes[..value_start]);
    out.extend_from_slice(model.as_bytes());
    out.extend_from_slice(&bytes[value_start + value_len..]);
    out
}

/// POST /v1/audio/transcriptions — oracle `handleStt`
/// (stt.js:83-140): multipart model+file, credential fallback
/// loop, exhausted status `lastStatus || lastErrorCode || 503`.
/// Proxy to OpenAI-compatible /audio/transcriptions.
pub async fn v1_audio_transcriptions_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: axum::http::Request<axum::body::Body>,
) -> Response {
    let ct = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let req_headers = req.headers().clone();
    let req_uri = req.uri().clone();
    let bytes = match axum::body::to_bytes(req.into_body(), 30 * 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return v1_chat_error(StatusCode::BAD_REQUEST, "Invalid multipart form data"),
    };
    let boundary = ct
        .split("boundary=")
        .nth(1)
        .map(|b| b.trim().trim_matches('"').to_string());
    let Some(boundary) = boundary else {
        if let Ok(v) = openproxy_core::json_depth::parse_guarded_json_slice(&bytes) {
            if v1_str(&v, "model").is_none() {
                return v1_chat_error(StatusCode::BAD_REQUEST, "Missing model");
            }
            return v1_chat_error(StatusCode::BAD_REQUEST, "Missing required field: file");
        }
        return v1_chat_error(StatusCode::BAD_REQUEST, "Invalid multipart form data");
    };
    let text_lossy = String::from_utf8_lossy(&bytes).to_string();
    let needle = format!("--{boundary}");
    if !text_lossy.contains(&needle) {
        return v1_chat_error(StatusCode::BAD_REQUEST, "Invalid multipart form data");
    }
    let model = multipart_field_str(&text_lossy, "model");
    let has_file = text_lossy.contains("name=\"file\"");
    if model.as_deref().unwrap_or("").is_empty() {
        return v1_chat_error(StatusCode::BAD_REQUEST, "Missing model");
    }
    if !has_file {
        return v1_chat_error(StatusCode::BAD_REQUEST, "Missing required field: file");
    }
    let requested = model.unwrap();
    // Oracle stt.js:62-70: enforceKeyAccessResolved on the
    // getModelInfo-resolved provider/model, before credential lookup.
    if let Some(denied) = key_access::enforce_key_access_for_model_string(
        &state.store,
        &req_headers,
        key_access::query_key_owned(&req_uri).as_deref(),
        &requested,
    ) {
        return denied;
    }
    let bytes = std::sync::Arc::new(bytes.to_vec());
    let ct = std::sync::Arc::new(ct);
    run_v1_rotation(
        state.store.clone(),
        &requested,
        V1TargetKind::Transcriptions,
        v1_chat_error,
        v1::cors_headers_chat(),
        RotationExhausted::LastStatus,
        move |target| {
            let state = state.clone();
            let bytes = bytes.clone();
            let ct = (*ct).clone();
            async move { v1_audio_transcriptions_attempt(&state, target, &bytes, &ct).await }
        },
    )
    .await
}

struct MultipartPart {
    name: String,
    filename: Option<String>,
    content_type: Option<String>,
    data: Vec<u8>,
}

fn parse_multipart(body: &[u8], content_type: &str) -> Vec<MultipartPart> {
    let Some(boundary) = content_type
        .split("boundary=")
        .nth(1)
        .map(|value| value.trim().trim_matches('"').to_string())
    else {
        return Vec::new();
    };
    let delimiter = format!("--{boundary}").into_bytes();
    let mut parts = Vec::new();
    let mut positions = Vec::new();
    let mut index = 0;
    while index + delimiter.len() <= body.len() {
        if &body[index..index + delimiter.len()] == delimiter.as_slice() {
            positions.push(index);
            index += delimiter.len();
        } else {
            index += 1;
        }
    }
    for window in positions.windows(2) {
        let segment = &body[window[0] + delimiter.len()..window[1]];
        let segment = segment.strip_prefix(b"\r\n").unwrap_or(segment);
        let segment = segment.strip_suffix(b"\r\n").unwrap_or(segment);
        let Some(split) = segment.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&segment[..split]).to_string();
        let data = segment[split + 4..].to_vec();
        let mut name = String::new();
        let mut filename = None;
        let mut part_content_type = None;
        for line in head.lines() {
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("content-disposition:") {
                for piece in line.split(';') {
                    let piece = piece.trim();
                    if let Some(value) = piece.strip_prefix("name=") {
                        name = value.trim_matches('"').to_string();
                    } else if let Some(value) = piece.strip_prefix("filename=") {
                        filename = Some(value.trim_matches('"').to_string());
                    }
                }
            } else if lower.starts_with("content-type:") {
                part_content_type = Some(line["content-type:".len()..].trim().to_string());
            }
        }
        if !name.is_empty() {
            parts.push(MultipartPart {
                name,
                filename,
                content_type: part_content_type,
                data,
            });
        }
    }
    parts
}

/// Strip CR/LF/quote/control bytes from a multipart *header*
/// parameter (field name, filename, part content-type). Filename
/// and content-type come from the client's upload part; unescaped
/// interpolation would let a quote break out of the disposition
/// parameter (header injection into the upstream request). Field
/// *values* are body content and keep their bytes verbatim.
fn sanitize_multipart_header_param(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .collect()
}

fn build_multipart(
    fields: &[(&str, &str)],
    file: Option<(&str, &str, &str, &[u8])>,
) -> (String, Vec<u8>) {
    let boundary = format!(
        "----openproxy{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    );
    let mut body = Vec::new();
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{value}\r\n",
                sanitize_multipart_header_param(name)
            )
            .as_bytes(),
        );
    }
    if let Some((name, filename, content_type, data)) = file {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                sanitize_multipart_header_param(name),
                sanitize_multipart_header_param(filename),
                sanitize_multipart_header_param(content_type)
            )
            .as_bytes(),
        );
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// Boxed non-inlined boundary (round 41 binary trim, same
/// pattern as `v1_audio_speech_attempt`): as a plain `async fn`
/// awaited through the generic `run_v1_rotation` closure, LLVM
/// cloned its `poll` state machine into 3 codegen units
/// (91,932 B total in the release rlib at 08b023a). Behavior is
/// unchanged apart from one allocation per transcription
/// attempt, on a path that already uploads audio upstream.
#[inline(never)]
fn v1_audio_transcriptions_attempt<'a>(
    state: &'a AppState,
    target: ResolvedChatTarget,
    multipart_body: &'a [u8],
    content_type: &'a str,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ChatAttempt> + Send + 'a>> {
    Box::pin(v1_audio_transcriptions_attempt_inner(
        state,
        target,
        multipart_body,
        content_type,
    ))
}

async fn v1_audio_transcriptions_attempt_inner(
    state: &AppState,
    mut target: ResolvedChatTarget,
    multipart_body: &[u8],
    content_type: &str,
) -> ChatAttempt {
    if let Err(message) = prepare_target_credentials(state, &mut target).await {
        return ChatAttempt::local_error(StatusCode::BAD_GATEWAY, &message);
    }
    // Deployment-provider audio (nlpcloud whisper ASR): see the
    // speech attempt above.
    if target.deployment
        && openproxy_providers::executors_deployment::supports_audio(&target.provider)
    {
        let out = v1_extra_routes::deployment_transcription_attempt(
            state,
            &target.provider,
            &target.model,
            &target.api_key,
            target.connection.as_ref(),
            multipart_body,
            content_type,
        )
        .await;
        return ChatAttempt::from_response(out.response, out.should_fallback, out.error);
    }
    let parts = parse_multipart(multipart_body, content_type);
    let file_part = parts.iter().find(|part| part.name == "file");
    let model = target.model.clone();
    match target.native_format.as_str() {
        "stt-elevenlabs" => {
            let Some(file) = file_part else {
                return ChatAttempt::local_error(StatusCode::BAD_REQUEST, "file part is required");
            };
            let (ct, body) = build_multipart(
                &[("model_id", &model)],
                Some((
                    "file",
                    file.filename.as_deref().unwrap_or("audio.wav"),
                    file.content_type.as_deref().unwrap_or("audio/wav"),
                    &file.data,
                )),
            );
            let mut request = media_client(&target).post(&target.url).body(body);
            request = apply_headers(
                request,
                &target
                    .send_headers(false)
                    .into_iter()
                    .filter(|(name, _)| !name.eq_ignore_ascii_case("content-type"))
                    .collect::<Vec<_>>(),
            );
            request = request.header(axum::http::header::CONTENT_TYPE, ct);
            match media_send(state, &target, request).await {
                Ok((status, bytes, response_ct)) => {
                    if !(200..300).contains(&(status as i32)) {
                        return media_upstream_error(state, &target, status, bytes, &response_ct);
                    }
                    let value: Value = openproxy_core::json_depth::parse_guarded_json_slice(&bytes)
                        .unwrap_or(Value::Null);
                    let text = value
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    media_json_success(state, &target, json!({"text": text}))
                }
                Err(attempt) => attempt,
            }
        }
        "stt-huggingface" | "stt-deepgram" => {
            let Some(file) = file_part else {
                return ChatAttempt::local_error(StatusCode::BAD_REQUEST, "file part is required");
            };
            let url = if target.native_format == "stt-deepgram" {
                let separator = if target.url.contains('?') { '&' } else { '?' };
                format!(
                    "{}{}model={}&smart_format=true",
                    target.url,
                    separator,
                    escape_path_segment(&model)
                )
            } else {
                target.url.clone()
            };
            let mut request = media_client(&target).post(&url).body(file.data.clone());
            request = apply_headers(
                request,
                &target
                    .send_headers(false)
                    .into_iter()
                    .filter(|(name, _)| !name.eq_ignore_ascii_case("content-type"))
                    .collect::<Vec<_>>(),
            );
            request = request.header(
                axum::http::header::CONTENT_TYPE,
                file.content_type.as_deref().unwrap_or("audio/wav"),
            );
            match media_send(state, &target, request).await {
                Ok((status, bytes, response_ct)) => {
                    if !(200..300).contains(&(status as i32)) {
                        return media_upstream_error(state, &target, status, bytes, &response_ct);
                    }
                    let value: Value = openproxy_core::json_depth::parse_guarded_json_slice(&bytes)
                        .unwrap_or(Value::Null);
                    let text = if target.native_format == "stt-deepgram" {
                        value
                            .pointer("/results/channels/0/alternatives/0/transcript")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                    } else {
                        value
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                    };
                    media_json_success(state, &target, json!({"text": text}))
                }
                Err(attempt) => attempt,
            }
        }
        "stt-assemblyai" => {
            let Some(file) = file_part else {
                return ChatAttempt::local_error(StatusCode::BAD_REQUEST, "file part is required");
            };
            let base = target.url.trim_end_matches('/').to_string();
            let mut upload = media_client(&target)
                .post(format!("{base}/v2/upload"))
                .body(file.data.clone());
            upload = apply_headers(
                upload,
                &target
                    .send_headers(false)
                    .into_iter()
                    .filter(|(name, _)| !name.eq_ignore_ascii_case("content-type"))
                    .collect::<Vec<_>>(),
            );
            upload = upload.header(axum::http::header::CONTENT_TYPE, "application/octet-stream");
            let (status, bytes, response_ct) = match media_send(state, &target, upload).await {
                Ok(result) => result,
                Err(attempt) => return attempt,
            };
            if !(200..300).contains(&(status as i32)) {
                return media_upstream_error(state, &target, status, bytes, &response_ct);
            }
            let upload_value: Value =
                openproxy_core::json_depth::parse_guarded_json_slice(&bytes).unwrap_or(Value::Null);
            let Some(audio_url) = upload_value.get("upload_url").and_then(Value::as_str) else {
                return media_upstream_error(state, &target, 502, bytes, &response_ct);
            };
            let mut create_body = json!({"audio_url": audio_url});
            if !model.is_empty() && model != "default" {
                create_body["speech_model"] = json!(model);
            }
            let create =
                media_json_request(&target, &format!("{base}/v2/transcript"), &create_body, &[]);
            let (status, bytes, response_ct) = match media_send(state, &target, create).await {
                Ok(result) => result,
                Err(attempt) => return attempt,
            };
            if !(200..300).contains(&(status as i32)) {
                return media_upstream_error(state, &target, status, bytes, &response_ct);
            }
            let created: Value =
                openproxy_core::json_depth::parse_guarded_json_slice(&bytes).unwrap_or(Value::Null);
            let Some(id) = created.get("id").and_then(Value::as_str) else {
                return media_upstream_error(state, &target, 502, bytes, &response_ct);
            };
            let poll_url = format!("{base}/v2/transcript/{}", escape_path_segment(id));
            match media_poll_json(state, &target, &poll_url, &[], false, |value| {
                match value.get("status").and_then(Value::as_str) {
                    Some("completed") => Some(Ok(json!({
                        "text": value.get("text").and_then(Value::as_str).unwrap_or_default()
                    }))),
                    Some("error") => Some(Err(value
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("AssemblyAI transcription failed")
                        .to_string())),
                    _ => None,
                }
            })
            .await
            {
                Ok(value) => media_json_success(state, &target, value),
                Err(attempt) => attempt,
            }
        }
        "stt-gemini" => {
            let Some(file) = file_part else {
                return ChatAttempt::local_error(StatusCode::BAD_REQUEST, "file part is required");
            };
            let upstream = json!({
                "contents": [{"parts": [
                    {"text": "Transcribe this audio exactly. Return only the transcript text."},
                    {"inlineData": {"mimeType": file.content_type.as_deref().unwrap_or("audio/wav"), "data": b64_encode(&file.data)}},
                ]}],
            });
            let request = media_json_request(&target, &target.url.clone(), &upstream, &[]);
            match media_send(state, &target, request).await {
                Ok((status, bytes, response_ct)) => {
                    if !(200..300).contains(&(status as i32)) {
                        return media_upstream_error(state, &target, status, bytes, &response_ct);
                    }
                    let value: Value = openproxy_core::json_depth::parse_guarded_json_slice(&bytes)
                        .unwrap_or(Value::Null);
                    let text = value
                        .pointer("/candidates/0/content/parts")
                        .and_then(Value::as_array)
                        .map(|parts| {
                            parts
                                .iter()
                                .filter_map(|part| part.get("text").and_then(Value::as_str))
                                .collect::<String>()
                        })
                        .unwrap_or_default();
                    media_json_success(state, &target, json!({"text": text.trim()}))
                }
                Err(attempt) => attempt,
            }
        }
        _ => {
            // stt-openai / stt-codex: multipart passthrough, model replaced.
            let upstream_body = multipart_replace_model(multipart_body, &model);
            let mut request = media_client(&target).post(&target.url).body(upstream_body);
            request = apply_headers(
                request,
                &target
                    .send_headers(false)
                    .into_iter()
                    .filter(|(name, _)| !name.eq_ignore_ascii_case("content-type"))
                    .collect::<Vec<_>>(),
            );
            request = request.header(axum::http::header::CONTENT_TYPE, content_type);
            match media_send(state, &target, request).await {
                Ok((status, bytes, response_ct)) => {
                    if !(200..300).contains(&(status as i32)) {
                        return media_upstream_error(state, &target, status, bytes, &response_ct);
                    }
                    record_account_outcome(&state.store, &target, status, "");
                    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
                    let mut response = Response::new(axum::body::Body::from(bytes));
                    *response.status_mut() = code;
                    if let Ok(value) = HeaderValue::from_str(&response_ct) {
                        response
                            .headers_mut()
                            .insert(axum::http::header::CONTENT_TYPE, value);
                    }
                    ChatAttempt::from_response(response, false, String::new())
                }
                Err(attempt) => attempt,
            }
        }
    }
}

pub async fn v1_images_generations_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(body): Json<Value>,
) -> Response {
    let requested = match v1_str(&body, "model") {
        Some(m) => m.to_string(),
        None => return v1_chat_error(StatusCode::BAD_REQUEST, "Missing model"),
    };
    if v1_str(&body, "prompt").is_none() {
        return v1_chat_error(StatusCode::BAD_REQUEST, "Missing required field: prompt");
    }
    // Oracle imageGeneration.js:69-74: enforceKeyAccess before combo
    // expansion / credential lookup.
    if let Some(denied) = key_access::enforce_key_access(
        &state.store,
        &headers,
        key_access::query_key_owned(&uri).as_deref(),
        &requested,
    ) {
        return denied;
    }
    let body = std::sync::Arc::new(body);
    run_v1_rotation(
        state.store.clone(),
        &requested,
        V1TargetKind::Images,
        v1_chat_error,
        v1::cors_headers_chat(),
        RotationExhausted::LastStatus,
        move |target| {
            let state = state.clone();
            let body = (*body).clone();
            async move { v1_images_attempt(&state, target, body).await }
        },
    )
    .await
}

fn size_dimensions(size: Option<&str>) -> (u64, u64) {
    let Some(size) = size else {
        return (1024, 1024);
    };
    let mut parts = size.split(['x', 'X', ':']);
    let width = parts.next().and_then(|v| v.parse().ok()).unwrap_or(1024);
    let height = parts.next().and_then(|v| v.parse().ok()).unwrap_or(1024);
    (width, height)
}

fn image_data_response(items: Vec<Value>) -> Value {
    json!({
        "created": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0),
        "data": items,
    })
}

/// Boxed non-inlined boundary (round 38 binary trim): the plain
/// `async fn` poll was cloned into 5 codegen units
/// (299,691 B total in the release rlib). See
/// `refresh_v1_target_connection` for the pattern; behavior is
/// unchanged apart from one allocation per image attempt.
#[inline(never)]
fn v1_images_attempt<'a>(
    state: &'a AppState,
    target: ResolvedChatTarget,
    body: Value,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ChatAttempt> + Send + 'a>> {
    Box::pin(v1_images_attempt_inner(state, target, body))
}

async fn v1_images_attempt_inner(
    state: &AppState,
    mut target: ResolvedChatTarget,
    body: Value,
) -> ChatAttempt {
    if let Err(message) = prepare_target_credentials(state, &mut target).await {
        return ChatAttempt::local_error(StatusCode::BAD_GATEWAY, &message);
    }
    // Precise image transports (comfyui/grok-web/uc-web/veoaifree-web).
    if let Some(attempt) =
        precise_dispatch::precise_images_attempt(state, target.clone(), body.clone()).await
    {
        return attempt;
    }
    let prompt = body
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let model = target.model.clone();
    match target.native_format.as_str() {
        "image-gemini" | "image-antigravity" => {
            let inner = json!({
                "contents": [{"parts": [{"text": prompt}]}],
                "generationConfig": {"responseModalities": ["IMAGE", "TEXT"]},
            });
            let upstream = if target.native_format == "image-antigravity" {
                json!({
                    "project": target_psd_str(&target, "projectId").unwrap_or_default(),
                    "model": model,
                    "request": inner,
                })
            } else {
                inner
            };
            let request = media_json_request(&target, &target.url.clone(), &upstream, &[]);
            match media_send(state, &target, request).await {
                Ok((status, bytes, response_ct)) => {
                    if !(200..300).contains(&(status as i32)) {
                        return media_upstream_error(state, &target, status, bytes, &response_ct);
                    }
                    let mut value: Value =
                        openproxy_core::json_depth::parse_guarded_json_slice(&bytes)
                            .unwrap_or(Value::Null);
                    if let Some(inner) = value.get("response").cloned() {
                        value = inner;
                    }
                    let mut items = Vec::new();
                    if let Some(parts) = value
                        .pointer("/candidates/0/content/parts")
                        .and_then(Value::as_array)
                    {
                        for part in parts {
                            if let Some(data) =
                                part.pointer("/inlineData/data").and_then(Value::as_str)
                            {
                                items.push(json!({"b64_json": data}));
                            }
                        }
                    }
                    media_json_success(state, &target, image_data_response(items))
                }
                Err(attempt) => attempt,
            }
        }
        "image-sdwebui" => {
            let (width, height) = size_dimensions(body.get("size").and_then(Value::as_str));
            let upstream = json!({
                "prompt": prompt,
                "negative_prompt": body.get("negative_prompt").and_then(Value::as_str).unwrap_or_default(),
                "steps": body.get("steps").and_then(Value::as_u64).unwrap_or(20),
                "width": width,
                "height": height,
                "batch_size": body.get("n").and_then(Value::as_u64).unwrap_or(1),
            });
            let request = media_json_request(&target, &target.url.clone(), &upstream, &[]);
            match media_send(state, &target, request).await {
                Ok((status, bytes, response_ct)) => {
                    if !(200..300).contains(&(status as i32)) {
                        return media_upstream_error(state, &target, status, bytes, &response_ct);
                    }
                    let value: Value = openproxy_core::json_depth::parse_guarded_json_slice(&bytes)
                        .unwrap_or(Value::Null);
                    let items = value
                        .get("images")
                        .and_then(Value::as_array)
                        .map(|images| {
                            images
                                .iter()
                                .filter_map(Value::as_str)
                                .map(|image| json!({"b64_json": image}))
                                .collect()
                        })
                        .unwrap_or_default();
                    media_json_success(state, &target, image_data_response(items))
                }
                Err(attempt) => attempt,
            }
        }
        "image-huggingface" | "image-cloudflare" => {
            let upstream = if target.native_format == "image-huggingface" {
                json!({"inputs": prompt})
            } else {
                json!({"prompt": prompt})
            };
            let request = media_json_request(&target, &target.url.clone(), &upstream, &[]);
            match media_send(state, &target, request).await {
                Ok((status, bytes, response_ct)) => {
                    if !(200..300).contains(&(status as i32)) {
                        return media_upstream_error(state, &target, status, bytes, &response_ct);
                    }
                    if response_ct.contains("json") {
                        let value: Value =
                            openproxy_core::json_depth::parse_guarded_json_slice(&bytes)
                                .unwrap_or(Value::Null);
                        if let Some(image) = value.pointer("/result/image").and_then(Value::as_str)
                        {
                            return media_json_success(
                                state,
                                &target,
                                image_data_response(vec![json!({"b64_json": image})]),
                            );
                        }
                        return media_upstream_error(state, &target, 502, bytes, &response_ct);
                    }
                    media_json_success(
                        state,
                        &target,
                        image_data_response(vec![json!({"b64_json": b64_encode(&bytes)})]),
                    )
                }
                Err(attempt) => attempt,
            }
        }
        "image-fal" => {
            let url = format!("{}/{}", target.url.trim_end_matches('/'), model);
            let upstream = json!({"prompt": prompt, "num_images": body.get("n").and_then(Value::as_u64).unwrap_or(1)});
            let request = media_json_request(&target, &url, &upstream, &[]);
            let (status, bytes, response_ct) = match media_send(state, &target, request).await {
                Ok(result) => result,
                Err(attempt) => return attempt,
            };
            if !(200..300).contains(&(status as i32)) {
                return media_upstream_error(state, &target, status, bytes, &response_ct);
            }
            let submit: Value =
                openproxy_core::json_depth::parse_guarded_json_slice(&bytes).unwrap_or(Value::Null);
            let final_value = if submit.get("images").is_some() {
                submit.clone()
            } else {
                let Some(status_url) = submit.get("status_url").and_then(Value::as_str) else {
                    return media_upstream_error(state, &target, 502, bytes, &response_ct);
                };
                let response_url = submit
                    .get("response_url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                match media_poll_json(state, &target, status_url, &[], true, |value| {
                    match value.get("status").and_then(Value::as_str) {
                        Some("COMPLETED") => Some(Ok(value.clone())),
                        Some("ERROR") | Some("FAILED") => {
                            Some(Err("fal.ai generation failed".to_string()))
                        }
                        _ => None,
                    }
                })
                .await
                {
                    Ok(_) => {
                        if response_url.is_empty() {
                            submit.clone()
                        } else {
                            match media_get_upstream_supplied(state, &target, &response_url, &[])
                                .await
                            {
                                Ok((status, bytes, response_ct)) => {
                                    if !(200..300).contains(&(status as i32)) {
                                        return media_upstream_error(
                                            state,
                                            &target,
                                            status,
                                            bytes,
                                            &response_ct,
                                        );
                                    }
                                    openproxy_core::json_depth::parse_guarded_json_slice(&bytes)
                                        .unwrap_or(Value::Null)
                                }
                                Err(attempt) => return attempt,
                            }
                        }
                    }
                    Err(attempt) => return attempt,
                }
            };
            let items = final_value
                .get("images")
                .and_then(Value::as_array)
                .map(|images| {
                    images
                        .iter()
                        .filter_map(|image| image.get("url").and_then(Value::as_str))
                        .map(|url| json!({"url": url}))
                        .collect()
                })
                .unwrap_or_default();
            media_json_success(state, &target, image_data_response(items))
        }
        "image-bfl" => {
            let (width, height) = size_dimensions(body.get("size").and_then(Value::as_str));
            let url = format!("{}/{}", target.url.trim_end_matches('/'), model);
            let upstream = json!({"prompt": prompt, "width": width, "height": height});
            let request = media_json_request(&target, &url, &upstream, &[]);
            let (status, bytes, response_ct) = match media_send(state, &target, request).await {
                Ok(result) => result,
                Err(attempt) => return attempt,
            };
            if !(200..300).contains(&(status as i32)) {
                return media_upstream_error(state, &target, status, bytes, &response_ct);
            }
            let submit: Value =
                openproxy_core::json_depth::parse_guarded_json_slice(&bytes).unwrap_or(Value::Null);
            let Some(id) = submit.get("id").and_then(Value::as_str) else {
                return media_upstream_error(state, &target, 502, bytes, &response_ct);
            };
            let poll_url = format!(
                "{}/get_result?id={}",
                target.url.trim_end_matches('/'),
                escape_path_segment(id)
            );
            match media_poll_json(state, &target, &poll_url, &[], false, |value| {
                match value.get("status").and_then(Value::as_str) {
                    Some("Ready") => Some(Ok(value.clone())),
                    Some("Error") | Some("Failed") => {
                        Some(Err("Black Forest Labs generation failed".to_string()))
                    }
                    _ => None,
                }
            })
            .await
            {
                Ok(value) => {
                    let items = value
                        .pointer("/result/sample")
                        .and_then(Value::as_str)
                        .map(|url| vec![json!({"url": url})])
                        .unwrap_or_default();
                    media_json_success(state, &target, image_data_response(items))
                }
                Err(attempt) => attempt,
            }
        }
        "image-stability" => {
            let url = if model.is_empty() {
                target.url.clone()
            } else {
                format!("{}/{}", target.url.trim_end_matches('/'), model)
            };
            let (ct, multipart) =
                build_multipart(&[("prompt", &prompt), ("output_format", "png")], None);
            let mut request = media_client(&target).post(&url).body(multipart);
            request = apply_headers(
                request,
                &target
                    .send_headers(false)
                    .into_iter()
                    .filter(|(name, _)| !name.eq_ignore_ascii_case("content-type"))
                    .collect::<Vec<_>>(),
            );
            request = request
                .header(axum::http::header::CONTENT_TYPE, ct)
                .header(axum::http::header::ACCEPT, "image/*");
            match media_send(state, &target, request).await {
                Ok((status, bytes, response_ct)) => {
                    if !(200..300).contains(&(status as i32)) {
                        return media_upstream_error(state, &target, status, bytes, &response_ct);
                    }
                    media_json_success(
                        state,
                        &target,
                        image_data_response(vec![json!({"b64_json": b64_encode(&bytes)})]),
                    )
                }
                Err(attempt) => attempt,
            }
        }
        "image-runway" => {
            let ratio = body
                .get("size")
                .and_then(Value::as_str)
                .map(|size| size.replace('x', ":"))
                .unwrap_or_else(|| "1024:1024".to_string());
            let url = format!("{}/text_to_image", target.url.trim_end_matches('/'));
            let upstream = json!({"model": model, "promptText": prompt, "ratio": ratio});
            let request = media_json_request(
                &target,
                &url,
                &upstream,
                &[("X-Runway-Version".to_string(), "2024-11-06".to_string())],
            );
            let (status, bytes, response_ct) = match media_send(state, &target, request).await {
                Ok(result) => result,
                Err(attempt) => return attempt,
            };
            if !(200..300).contains(&(status as i32)) {
                return media_upstream_error(state, &target, status, bytes, &response_ct);
            }
            let submit: Value =
                openproxy_core::json_depth::parse_guarded_json_slice(&bytes).unwrap_or(Value::Null);
            let Some(id) = submit.get("id").and_then(Value::as_str) else {
                return media_upstream_error(state, &target, 502, bytes, &response_ct);
            };
            let poll_url = format!(
                "{}/tasks/{}",
                target.url.trim_end_matches('/'),
                escape_path_segment(id)
            );
            match media_poll_json(
                state,
                &target,
                &poll_url,
                &[("X-Runway-Version".to_string(), "2024-11-06".to_string())],
                false,
                |value| match value.get("status").and_then(Value::as_str) {
                    Some("SUCCEEDED") => Some(Ok(value.clone())),
                    Some("FAILED") => Some(Err("Runway generation failed".to_string())),
                    _ => None,
                },
            )
            .await
            {
                Ok(value) => {
                    let items = value
                        .get("output")
                        .and_then(Value::as_array)
                        .map(|outputs| {
                            outputs
                                .iter()
                                .filter_map(Value::as_str)
                                .map(|url| json!({"url": url}))
                                .collect()
                        })
                        .unwrap_or_default();
                    media_json_success(state, &target, image_data_response(items))
                }
                Err(attempt) => attempt,
            }
        }
        "image-nanobanana" => {
            let upstream = json!({
                "prompt": prompt,
                "type": "TEXTTOIAMGE",
                "numImages": body.get("n").and_then(Value::as_u64).unwrap_or(1),
                "image_size": "1:1",
                "callBackUrl": "https://localhost/callback",
            });
            let submit_url = if target.url.ends_with("/generate") {
                target.url.clone()
            } else {
                format!("{}/generate", target.url.trim_end_matches('/'))
            };
            let request = media_json_request(&target, &submit_url, &upstream, &[]);
            let (status, bytes, response_ct) = match media_send(state, &target, request).await {
                Ok(result) => result,
                Err(attempt) => return attempt,
            };
            if !(200..300).contains(&(status as i32)) {
                return media_upstream_error(state, &target, status, bytes, &response_ct);
            }
            let submit: Value =
                openproxy_core::json_depth::parse_guarded_json_slice(&bytes).unwrap_or(Value::Null);
            if submit.get("code").and_then(Value::as_i64) != Some(200) {
                return media_upstream_error(state, &target, 502, bytes, &response_ct);
            }
            let Some(task_id) = submit.pointer("/data/taskId").and_then(Value::as_str) else {
                return media_upstream_error(state, &target, 502, bytes, &response_ct);
            };
            // Poll base: psd pollUrl, else derive from submit URL origin.
            let poll_base = target_psd_str(&target, "pollUrl").unwrap_or_else(|| {
                let origin = target.url.split('/').take(3).collect::<Vec<_>>().join("/");
                format!("{origin}/api/v1/nanobanana/record-info")
            });
            let poll_url = format!("{}?taskId={}", poll_base, escape_path_segment(task_id));
            match media_poll_json(state, &target, &poll_url, &[], false, |value| {
                match value.pointer("/data/successFlag").and_then(Value::as_i64) {
                    Some(1) => Some(Ok(value.clone())),
                    Some(2) | Some(3) => Some(Err(value
                        .pointer("/data/errorMessage")
                        .and_then(Value::as_str)
                        .unwrap_or("NanoBanana generation failed")
                        .to_string())),
                    _ => None,
                }
            })
            .await
            {
                Ok(value) => {
                    let url = value
                        .pointer("/data/response/resultImageUrl")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            value
                                .pointer("/data/response/originImageUrl")
                                .and_then(Value::as_str)
                        });
                    let items = url
                        .map(|url| vec![json!({"url": url, "revised_prompt": prompt})])
                        .unwrap_or_default();
                    media_json_success(state, &target, image_data_response(items))
                }
                Err(attempt) => attempt,
            }
        }
        _ => {
            // image-openai passthrough.
            let mut upstream = body.clone();
            if let Some(object) = upstream.as_object_mut() {
                object.insert("model".to_string(), json!(model));
            }
            let request = media_json_request(&target, &target.url.clone(), &upstream, &[]);
            match media_send(state, &target, request).await {
                Ok((status, bytes, response_ct)) => {
                    if !(200..300).contains(&(status as i32)) {
                        return media_upstream_error(state, &target, status, bytes, &response_ct);
                    }
                    record_account_outcome(&state.store, &target, status, "");
                    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
                    let mut response = Response::new(axum::body::Body::from(bytes));
                    *response.status_mut() = code;
                    if let Ok(value) = HeaderValue::from_str(&response_ct) {
                        response
                            .headers_mut()
                            .insert(axum::http::header::CONTENT_TYPE, value);
                    }
                    ChatAttempt::from_response(response, false, String::new())
                }
                Err(attempt) => attempt,
            }
        }
    }
}

/// POST /v1/systemone — oracle systemone handler (validation subset):
/// requires model, state, questions(object non-array). Full decision engine
/// is not wired; explicit 501 after validation.
fn systemone_target(
    provider: &str,
    model: &str,
    connection: &Value,
) -> Option<(String, Vec<(&'static str, String)>)> {
    let base = connection
        .get("providerSpecificData")
        .and_then(|p| p.get("baseUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut headers: Vec<(&'static str, String)> = Vec::new();
    let url = match provider {
        "opencode" | "opencode-zen" => {
            headers.push(("x-opencode-client", "desktop".to_string()));
            headers.push(("User-Agent", "opencode/1.18.31".to_string()));
            base.unwrap_or("https://opencode.ai/zen/v1/systemone")
                .trim_end_matches('/')
                .to_string()
        }
        "openrouter" => {
            headers.push(("HTTP-Referer", "https://endpoint-proxy.local".to_string()));
            headers.push(("X-Title", "Endpoint Proxy".to_string()));
            base.unwrap_or("https://openrouter.ai/api/v1/systemone")
                .trim_end_matches('/')
                .to_string()
        }
        "v1m" => base
            .unwrap_or("https://v1m.ir/v1/systemone")
            .trim_end_matches('/')
            .to_string(),
        "ollama" => base
            .unwrap_or("https://ollama.com/v1/systemone")
            .trim_end_matches('/')
            .to_string(),
        "ollama-local" => {
            let b = base
                .unwrap_or("http://localhost:11434")
                .trim_end_matches('/');
            if b.ends_with("/v1/systemone") {
                b.to_string()
            } else {
                format!("{b}/v1/systemone")
            }
        }
        "nace" => {
            let b = base
                .unwrap_or("https://console.nace.ai/v1")
                .trim_end_matches('/');
            if b.ends_with("/v1/systemone") {
                b.to_string()
            } else if b.ends_with("/v1") {
                format!("{b}/systemone")
            } else {
                format!("{b}/v1/systemone")
            }
        }
        "cloudflare-ai" => {
            let account = connection
                .get("providerSpecificData")
                .and_then(|p| p.get("accountId"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if account.is_empty() {
                return None;
            }
            format!("https://api.cloudflare.com/client/v4/accounts/{account}/ai/run/{model}")
        }
        _ => return None,
    };
    Some((url, headers))
}

/// POST /v1/systemone — oracle-shaped validation + pass-through for providers
/// with static systemoneConfig, with the oracle account-rotation loop.
pub async fn v1_systemone_post(
    axum::extract::State(state): axum::extract::State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Json(mut body): Json<Value>,
) -> Response {
    let Some(model_str) = v1_str(&body, "model").map(str::to_string) else {
        return v1_chat_error(StatusCode::BAD_REQUEST, "Missing model");
    };
    if body.get("state").is_none() || body.get("state").is_some_and(Value::is_null) {
        return v1_chat_error(StatusCode::BAD_REQUEST, "Missing required field: state");
    }
    let q = body.get("questions");
    if !q.is_some_and(|v| v.is_object()) {
        return v1_chat_error(StatusCode::BAD_REQUEST, "Missing required field: questions");
    }
    // Oracle systemone.js:71-81: enforceKeyAccessResolved on the
    // getModelInfo-resolved provider/model, before credential lookup.
    if let Some(denied) = key_access::enforce_key_access_for_model_string(
        &state.store,
        &headers,
        key_access::query_key_owned(&uri).as_deref(),
        &model_str,
    ) {
        return denied;
    }
    let (provider, model) = if let Some((p, m)) = model_str.split_once('/') {
        (p.to_string(), m.to_string())
    } else {
        return v1_chat_error(StatusCode::BAD_REQUEST, "Invalid model format");
    };
    if let Some(obj) = body.as_object_mut() {
        obj.insert("model".to_string(), Value::String(model.clone()));
    }
    // Oracle systemone.js:89-157 credential + fallback loop
    // (mirrors embeddings): exclude tried accounts, mark
    // fallback-eligible failures, exhausted status
    // `lastStatus || lastErrorCode || 503`.
    let mut exclude_ids: Vec<String> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;
    let mut last_response: Option<Response> = None;
    loop {
        let conn = match select_active_connection_excluding(
            &state.store,
            &provider,
            Some(&model),
            &exclude_ids,
        ) {
            Ok(conn) => conn,
            Err(TargetError::AllLocked(mut locked)) => {
                if let Some(error) = last_error.filter(|e| !e.is_empty()) {
                    locked.last_error = Some(error);
                }
                let status = last_status
                    .or(locked.last_error_code)
                    .and_then(|n| StatusCode::from_u16(n).ok())
                    .unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
                return locked.into_response_with_status(status, v1::cors_headers_chat());
            }
            Err(TargetError::Plain(status, message)) => {
                if exclude_ids.is_empty() {
                    // Oracle: no credentials at all is a 400
                    // (systemone.js:105-107), not the chat 404.
                    let message = if status == StatusCode::BAD_REQUEST {
                        format!("No credentials for provider: {provider}")
                    } else {
                        message
                    };
                    return v1_chat_error(status, &message);
                }
                return last_response.unwrap_or_else(|| v1_chat_error(status, &message));
            }
        };
        let Some((url, extra_headers)) = systemone_target(&provider, &model, &conn) else {
            return v1_chat_error(
                StatusCode::NOT_IMPLEMENTED,
                &format!("Provider '{provider}' does not support System One in Rust server"),
            );
        };
        if provider == "cloudflare-ai"
            && conn
                .get("providerSpecificData")
                .and_then(|p| p.get("accountId"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty()
        {
            return v1_chat_error(
                StatusCode::BAD_REQUEST,
                "Provider 'cloudflare-ai' requires accountId in providerSpecificData.",
            );
        }
        let api_key = conn
            .get("apiKey")
            .and_then(Value::as_str)
            .or_else(|| conn.get("accessToken").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let mut req = reqwest::Client::new().post(&url).json(&body);
        if !api_key.is_empty() {
            req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {api_key}"));
        }
        for (k, v) in extra_headers {
            req = req.header(k, v);
        }
        let (status, bytes, error_text) = match req.send().await {
            Ok(resp) => {
                let status =
                    StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
                let bytes = axum::body::Bytes::from(
                    read_body_capped(resp, MAX_UPSTREAM_BODY_BYTES)
                        .await
                        .unwrap_or_default(),
                );
                let error_text = String::from_utf8_lossy(&bytes).into_owned();
                (status, bytes, error_text)
            }
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                axum::body::Bytes::from(json!({"error": e.to_string()}).to_string()),
                e.to_string(),
            ),
        };
        let should_fallback = record_account_outcome_for(
            &state.store,
            &provider,
            Some(&model),
            Some(&conn),
            status.as_u16(),
            &error_text,
        );
        let resp = Response::builder()
            .status(status)
            .header("content-type", "application/json")
            .header("access-control-allow-origin", "*")
            .body(axum::body::Body::from(bytes))
            .unwrap();
        if !should_fallback {
            return resp;
        }
        let conn_id = conn
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        match conn_id {
            Some(id) if !exclude_ids.contains(&id) && exclude_ids.len() < 128 => {
                exclude_ids.push(id);
                last_status = Some(status.as_u16());
                last_error = Some(error_text);
                last_response = Some(resp);
            }
            _ => return resp,
        }
    }
}

async fn v1_video_create_handler(
    state: AppState,
    action: String,
    req: axum::http::Request<axum::body::Body>,
) -> Response {
    if !matches!(action.as_str(), "generations" | "edits" | "extensions") {
        return v1_video_error(
            StatusCode::BAD_REQUEST,
            &format!("Unknown video action: {action}"),
        );
    }
    let (parts, body) = req.into_parts();
    let content_type = parts
        .headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let preferred = parts
        .headers
        .get("x-connection-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let idempotency = parts
        .headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let raw = match axum::body::to_bytes(body, 30 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return v1_video_error(
                StatusCode::BAD_REQUEST,
                &format!("Invalid request body: {e}"),
            );
        }
    };

    let is_json = content_type.contains("application/json");
    let mut forward_body: Vec<u8> = raw.to_vec();
    if is_json {
        let parsed: Value = match openproxy_core::json_depth::parse_guarded_json_slice(&raw) {
            Ok(v) => v,
            Err(_) => return v1_video_error(StatusCode::BAD_REQUEST, "Invalid JSON body"),
        };
        let requested_model = parsed
            .get("model")
            .and_then(Value::as_str)
            .map(|s| s.to_string())
            .or_else(|| parsed.get("model").map(|v| v.to_string()));
        let (provider, stripped_model) =
            match resolve_video_model_for_create(&state.store, requested_model.as_deref()) {
                Ok(p) => p,
                Err((status, msg)) => return v1_video_error(status, &msg),
            };
        // Oracle videoGeneration.js:121-128: enforceKeyAccessResolved
        // on the routed provider/model; a body with no readable model
        // is denied for restricted keys.
        if let Some(denied) = key_access::enforce_key_access_resolved(
            &state.store,
            &parts.headers,
            key_access::query_key_owned(&parts.uri).as_deref(),
            requested_model.as_deref().unwrap_or_default(),
            Some(&provider),
            stripped_model.as_deref(),
        ) {
            return denied;
        }
        // strip provider prefix like oracle if needed
        if let Some(m) = &stripped_model {
            if let Some(orig) = parsed.get("model").and_then(Value::as_str) {
                if orig != m {
                    let mut p = parsed.clone();
                    if let Some(obj) = p.as_object_mut() {
                        obj.insert("model".to_string(), Value::String(m.clone()));
                    }
                    forward_body = serde_json::to_vec(&p).unwrap_or_else(|_| raw.to_vec());
                }
            }
        }
        return v1_video_proxy_create(
            &state,
            provider,
            action,
            forward_body,
            content_type,
            idempotency,
            preferred,
        )
        .await;
    }

    // Non-JSON (incl. multipart): oracle uses default provider xai, forwards exact bytes.
    // ponytail: no multipart model parse; upgrade when video edits need provider-in-form.
    let (provider, _) = match resolve_video_model_for_create(&state.store, None) {
        Ok(p) => p,
        Err((status, msg)) => return v1_video_error(status, &msg),
    };
    // Oracle videoGeneration.js:125-128: an unparsed (multipart) body
    // has no verifiable model, so restricted keys are denied.
    if let Some(denied) = key_access::enforce_key_access_resolved(
        &state.store,
        &parts.headers,
        key_access::query_key_owned(&parts.uri).as_deref(),
        "",
        Some(&provider),
        None,
    ) {
        return denied;
    }
    v1_video_proxy_create(
        &state,
        provider,
        action,
        forward_body,
        content_type,
        idempotency,
        preferred,
    )
    .await
}

fn video_connection_psd<'a>(connection: &'a Value, key: &str) -> Option<&'a str> {
    connection
        .get("providerSpecificData")
        .and_then(|psd| psd_str(psd, key))
}

/// Video base URL for one connection: `providerSpecificData.baseUrl`
/// overrides the registry video base (custom gateway / loopback mock
/// seam, consistent with the chat dispatch override).
fn video_connection_base(
    connection: &Value,
    cfg: &openproxy_media::video::VideoConfig,
) -> Option<String> {
    video_connection_psd(connection, "baseUrl")
        .map(|base| base.trim_end_matches('/').to_string())
        .or_else(|| {
            cfg.base_url
                .as_ref()
                .map(|base| base.trim_end_matches('/').to_string())
        })
        .filter(|base| !base.is_empty())
}

/// Oracle vertex video auth (`videoProviders/vertex.js` resolveAuth):
/// SA JSON mints a token, else stored OAuth access token; project from
/// SA JSON or psd.projectId, location psd.location || us-central1.
async fn vertex_video_auth(connection: &Value) -> Result<(String, String, String), String> {
    let api_key = connection
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let sa = openproxy_auth::token_refresh::parse_vertex_sa_json(&json!(api_key));
    let project = sa
        .as_ref()
        .and_then(|value| value.get("project_id"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| video_connection_psd(connection, "projectId").map(str::to_string))
        .ok_or_else(|| {
            "Vertex video requires a project_id — use Service Account JSON or set providerSpecificData.projectId"
                .to_string()
        })?;
    let location = video_connection_psd(connection, "location")
        .unwrap_or("us-central1")
        .to_string();
    let token = if let Some(sa) = &sa {
        let token_url = connection
            .get("providerSpecificData")
            .and_then(|psd| psd_str(psd, "tokenUrl"));
        mint_vertex_sa_token(sa, token_url).await.map_err(|error| {
            format!("Vertex video: failed to mint access token from service account JSON: {error}")
        })?
    } else {
        connection
            .get("accessToken")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    if token.is_empty() {
        return Err(
            "Vertex video requires Service Account JSON or an OAuth access token (raw API keys are not supported)"
                .to_string(),
        );
    }
    Ok((token, project, location))
}

/// Operation name base64url-encoded as
/// the flat job id; pending/completed/failed job shape.
fn vertex_operation_to_job(value: &Value) -> Value {
    use base64::Engine as _;
    let Some(name) = value.get("name").and_then(Value::as_str) else {
        return value.clone();
    };
    let id = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(name.as_bytes());
    if let Some(error) = value.get("error") {
        if !error.is_null() {
            return json!({"id": id, "request_id": id, "status": "failed", "error": error});
        }
    }
    if value.get("done").and_then(Value::as_bool) != Some(true) {
        return json!({"id": id, "request_id": id, "status": "pending"});
    }
    let samples = value
        .pointer("/response/videos")
        .and_then(Value::as_array)
        .or_else(|| {
            value
                .pointer("/response/generateVideoResponse/generatedSamples")
                .and_then(Value::as_array)
        })
        .cloned()
        .unwrap_or_default();
    let videos: Vec<Value> = samples
        .iter()
        .map(|sample| {
            json!({
                "url": sample.get("gcsUri").cloned().unwrap_or_else(|| sample.pointer("/video/uri").cloned().unwrap_or_else(|| sample.get("uri").cloned().unwrap_or(Value::Null))),
                "b64_json": sample.get("bytesBase64Encoded").cloned().unwrap_or_else(|| sample.pointer("/video/bytesBase64Encoded").cloned().unwrap_or(Value::Null)),
                "mime_type": sample.get("mimeType").cloned().unwrap_or_else(|| sample.pointer("/video/mimeType").cloned().unwrap_or_else(|| json!("video/mp4"))),
            })
        })
        .collect();
    json!({
        "id": id,
        "request_id": id,
        "status": "completed",
        "video": videos.first().cloned().unwrap_or(Value::Null),
        "videos": videos,
    })
}

fn vertex_decode_job_id(id: &str) -> Option<String> {
    use base64::Engine as _;
    if id.is_empty() || id.len() > 1024 {
        return None;
    }
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(id)
        .ok()?;
    if base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&decoded) != id {
        return None;
    }
    let name = String::from_utf8(decoded).ok()?;
    // projects/{p}/locations/{l}/publishers/{pub}/models/{m}/operations/{op}
    let parts: Vec<&str> = name.split('/').collect();
    if parts.len() == 10
        && parts[0] == "projects"
        && parts[2] == "locations"
        && parts[4] == "publishers"
        && parts[6] == "models"
        && parts[8] == "operations"
        && parts.iter().all(|part| !part.is_empty() && *part != "..")
    {
        Some(name)
    } else {
        None
    }
}

async fn v1_video_proxy_create(
    state: &AppState,
    provider: String,
    action: String,
    forward_body: Vec<u8>,
    content_type: String,
    idempotency: Option<String>,
    preferred: Option<String>,
) -> Response {
    let cfg = match openproxy_media::video::video_config(&provider) {
        Some(c) => c,
        None => {
            return v1_video_error(
                StatusCode::BAD_REQUEST,
                &format!("Provider '{provider}' does not support video generation"),
            );
        }
    };
    if cfg.executor_driven {
        // Precise + dom_web transports: grok-web/uc-web/
        // veoaifree-web/muse-web executor video wired
        // synchronously (oracle videoCore shape).
        return precise_dispatch::executor_video_create(
            state,
            provider,
            action,
            forward_body,
            preferred,
        )
        .await;
    }
    // Model for lock selection/marking: JSON body's `model`
    // (provider prefix stripped), when present.
    let video_model = openproxy_core::json_depth::parse_guarded_json_slice(&forward_body)
        .ok()
        .and_then(|v| v.get("model").and_then(Value::as_str).map(str::to_string))
        .map(|m| {
            m.strip_prefix(&format!("{provider}/"))
                .unwrap_or(&m)
                .to_string()
        })
        .filter(|m| !m.is_empty());
    let timeout_ms = std::env::var("VIDEO_FETCH_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(120_000);
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(timeout_ms))
        .build()
    {
        Ok(c) => c,
        Err(e) => return v1_video_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    // Account rotation on 401/403/429 only (oracle videoCore credential
    // fallback): other statuses and transport failures return at once.
    let mut tried: Vec<String> = Vec::new();
    let mut last_error: Option<Response> = None;
    loop {
        let connection = if tried.is_empty() {
            resolve_video_connection(
                &state.store,
                &provider,
                video_model.as_deref(),
                preferred.as_deref(),
            )
        } else {
            select_active_connection_excluding(
                &state.store,
                &provider,
                video_model.as_deref(),
                &tried,
            )
            .map_err(|e| e.into_tuple())
        };
        let connection = match connection {
            Ok(c) => c,
            Err((s, m)) => {
                return last_error.unwrap_or_else(|| v1_video_error(s, &m));
            }
        };
        let conn_id = connection
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(id) = &conn_id {
            tried.push(id.clone());
        }
        let api_key = connection
            .get("apiKey")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let access_token = connection
            .get("accessToken")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        // Build the per-connection request (vertex adapter shaping or
        // base-URL proxy).
        let (url, body, token, request_content_type) = if provider == "vertex" {
            if !content_type.is_empty() && !content_type.contains("application/json") {
                return v1_video_error(
                    StatusCode::BAD_REQUEST,
                    "Vertex video requires an application/json body",
                );
            }
            if action != "generations" {
                return v1_video_error(
                    StatusCode::BAD_REQUEST,
                    &format!("Vertex video supports 'generations' only (got '{action}')"),
                );
            }
            let parsed: Value =
                match openproxy_core::json_depth::parse_guarded_json_slice(&forward_body) {
                    Ok(value) => value,
                    Err(_) => return v1_video_error(StatusCode::BAD_REQUEST, "Invalid JSON body"),
                };
            let Some(model) = video_model.clone() else {
                return v1_video_error(
                    StatusCode::BAD_REQUEST,
                    "Vertex video requires a model (e.g. vertex/veo-3.1-generate-preview)",
                );
            };
            if !model
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            {
                return v1_video_error(StatusCode::BAD_REQUEST, "Invalid Vertex video model id");
            }
            if parsed.get("prompt").is_none()
                && parsed.get("image").is_none()
                && parsed.get("image_url").is_none()
            {
                return v1_video_error(
                    StatusCode::BAD_REQUEST,
                    "Vertex video requires a prompt or an image",
                );
            }
            let (token, project, location) = match vertex_video_auth(&connection).await {
                Ok(auth) => auth,
                Err(message) => return v1_video_error(StatusCode::BAD_REQUEST, &message),
            };
            let Some(base) = video_connection_base(&connection, &cfg) else {
                return video_missing_base_error(&provider);
            };
            let mut instance =
                json!({"prompt": parsed.get("prompt").cloned().unwrap_or(Value::Null)});
            if let Some(image) = parsed.get("image").or_else(|| parsed.get("image_url")) {
                if image.is_object() {
                    instance["image"] = image.clone();
                } else if let Some(image) = image.as_str() {
                    if let Some((mime, data)) = image
                        .strip_prefix("data:")
                        .and_then(|rest| rest.split_once(";base64,"))
                    {
                        instance["image"] = json!({"bytesBase64Encoded": data, "mimeType": mime});
                    } else {
                        instance["image"] = json!({"gcsUri": image});
                    }
                }
            }
            if let Some(video) = parsed.get("video").filter(|video| video.is_object()) {
                instance["video"] = video.clone();
            }
            let mut parameters = json!({});
            if let Some(n) = parsed.get("n") {
                parameters["sampleCount"] = n.clone();
            }
            if let Some(duration) = parsed.get("duration") {
                parameters["durationSeconds"] = duration.clone();
            }
            if let Some(aspect) = parsed.get("aspect_ratio") {
                parameters["aspectRatio"] = aspect.clone();
            }
            if let Some(resolution) = parsed.get("resolution") {
                parameters["resolution"] = resolution.clone();
            }
            if let Some(seed) = parsed.get("seed") {
                parameters["seed"] = seed.clone();
            }
            if let Some(negative) = parsed.get("negative_prompt") {
                parameters["negativePrompt"] = negative.clone();
            }
            if let Some(storage) = parsed.get("storage_uri") {
                parameters["storageUri"] = storage.clone();
            }
            if let Some(audio) = parsed.get("generate_audio") {
                parameters["generateAudio"] = audio.clone();
            }
            let mut vertex_body = json!({"instances": [instance]});
            if parameters.as_object().is_some_and(|map| !map.is_empty()) {
                vertex_body["parameters"] = parameters;
            }
            (
                format!(
                    "{base}/v1/projects/{project}/locations/{location}/publishers/google/models/{model}:predictLongRunning"
                ),
                serde_json::to_vec(&vertex_body).unwrap_or_default(),
                token,
                "application/json".to_string(),
            )
        } else {
            let Some(base) = video_connection_base(&connection, &cfg) else {
                return video_missing_base_error(&provider);
            };
            let url = if base.ends_with(&format!("/{action}")) {
                base
            } else {
                format!("{base}/{action}")
            };
            let token = if !access_token.is_empty() {
                access_token.clone()
            } else {
                api_key.clone()
            };
            (url, forward_body.clone(), token, content_type.clone())
        };
        let mut builder = client
            .post(&url)
            .body(body)
            .header("Accept", "application/json");
        if !token.is_empty() {
            builder = builder.header("Authorization", format!("Bearer {token}"));
        }
        if !request_content_type.is_empty() {
            builder = builder.header("Content-Type", request_content_type);
        }
        if let Some(k) = &idempotency {
            builder = builder.header("Idempotency-Key", k);
        }
        for (k, v) in &cfg.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        let upstream = match builder.send().await {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("[{provider}] video upstream fetch failed: {e}");
                let secrets = openproxy_media::video::SecretStrings {
                    api_key: if api_key.is_empty() {
                        None
                    } else {
                        Some(api_key.clone())
                    },
                    access_token: if access_token.is_empty() {
                        None
                    } else {
                        Some(access_token.clone())
                    },
                    ..Default::default()
                };
                record_account_outcome_for(
                    &state.store,
                    &provider,
                    video_model.as_deref(),
                    Some(&connection),
                    502,
                    &msg,
                );
                return v1_video_error(
                    StatusCode::BAD_GATEWAY,
                    &openproxy_media::video::sanitize_text(&msg, &secrets),
                );
            }
        };
        let status =
            StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let ct = upstream
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = read_body_capped(upstream, MAX_UPSTREAM_MEDIA_BYTES)
            .await
            .unwrap_or_default();
        record_account_outcome_for(
            &state.store,
            &provider,
            video_model.as_deref(),
            Some(&connection),
            status.as_u16(),
            &String::from_utf8_lossy(&bytes),
        );
        if !status.is_success() {
            let text = String::from_utf8_lossy(&bytes).to_string();
            let fallback = if text.is_empty() {
                format!("HTTP {}", status.as_u16())
            } else {
                text
            };
            let msg = format!(
                "[{provider}] {}",
                fallback.chars().take(2000).collect::<String>()
            );
            let secrets = openproxy_media::video::SecretStrings {
                api_key: if api_key.is_empty() {
                    None
                } else {
                    Some(api_key.clone())
                },
                access_token: if access_token.is_empty() {
                    None
                } else {
                    Some(access_token.clone())
                },
                ..Default::default()
            };
            let response = v1_video_error(
                status,
                &openproxy_media::video::sanitize_text(&msg, &secrets),
            );
            if matches!(status.as_u16(), 401 | 403 | 429) {
                last_error = Some(response);
                continue;
            }
            return response;
        }
        if provider == "vertex" {
            let value: Value =
                openproxy_core::json_depth::parse_guarded_json_slice(&bytes).unwrap_or(Value::Null);
            let job = vertex_operation_to_job(&value);
            return v1_video_response(
                serde_json::to_vec(&job).unwrap_or_default().into(),
                status,
                Some("application/json"),
                conn_id.as_deref(),
                "POST, OPTIONS",
            );
        }
        return v1_video_response(
            bytes.into(),
            status,
            ct.as_deref(),
            conn_id.as_deref(),
            "POST, OPTIONS",
        );
    }
}

async fn v1_video_get_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    req: axum::http::Request<axum::body::Body>,
) -> Response {
    if id.trim().is_empty() {
        return v1_video_error(StatusCode::BAD_REQUEST, "Missing video request id");
    }
    let (parts, _body) = req.into_parts();
    let preferred = parts
        .headers
        .get("x-connection-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    // Also accept x-9router-connection-id if client echoes it back (task spec); oracle uses x-connection-id preferring that, then ?provider=
    let preferred = preferred.or_else(|| {
        parts
            .headers
            .get("x-9router-connection-id")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
    });
    let query_provider = parts.uri.query().and_then(|q| {
        q.split('&').find_map(|kv| {
            let mut it = kv.splitn(2, '=');
            let k = it.next()?;
            if k == "provider" {
                it.next().map(percent_decode_simple)
            } else {
                None
            }
        })
    });

    let mut provider: Option<String> = None;
    if let Some(cid) = &preferred {
        if let Ok(Some(conn)) = state.store.get_provider_connection_by_id(cid) {
            if let Some(p) = conn.get("provider").and_then(Value::as_str) {
                if openproxy_media::video::video_config(p).is_some() {
                    // If executor-driven, surface explicit 501 below
                    provider = Some(p.to_string());
                }
            }
        }
    }
    if provider.is_none() {
        if let Some(q) = &query_provider {
            if openproxy_media::video::video_config(q).is_some() {
                provider = Some(q.clone());
            }
        }
    }
    let provider = provider.unwrap_or_else(|| "xai".to_string());

    let cfg = match openproxy_media::video::video_config(&provider) {
        Some(c) => c,
        None => {
            return v1_video_error(
                StatusCode::BAD_REQUEST,
                &format!("Provider '{provider}' does not support video generation"),
            );
        }
    };
    if cfg.executor_driven {
        // Executor video (grok-web/uc-web/veoaifree-web/muse-web)
        // completes synchronously in the create response — no
        // pollable job exists (oracle videoCore returns the
        // finished artifact).
        return v1_video_error(
            StatusCode::BAD_REQUEST,
            &format!(
                "Provider '{provider}' video generation completes synchronously; there is no job to poll"
            ),
        );
    }
    let connection =
        match resolve_video_connection(&state.store, &provider, None, preferred.as_deref()) {
            Ok(c) => c,
            Err((s, m)) => return v1_video_error(s, &m),
        };
    // Vertex poll is a POST fetchPredictOperation on the decoded
    // operation name; other providers GET {base}/{id}. The
    // per-connection baseUrl override applies to both.
    let mut vertex_poll_body: Option<Vec<u8>> = None;
    let mut vertex_token: Option<String> = None;
    let url = if provider == "vertex" {
        let Some(operation) = vertex_decode_job_id(&id) else {
            return v1_video_error(StatusCode::BAD_REQUEST, "Invalid Vertex video job id");
        };
        let (token, _project, _location) = match vertex_video_auth(&connection).await {
            Ok(auth) => auth,
            Err(message) => return v1_video_error(StatusCode::BAD_REQUEST, &message),
        };
        vertex_token = Some(token);
        let Some(base) = video_connection_base(&connection, &cfg) else {
            return video_missing_base_error(&provider);
        };
        let model_path = operation
            .split("/operations/")
            .next()
            .unwrap_or_default()
            .to_string();
        vertex_poll_body =
            Some(serde_json::to_vec(&json!({"operationName": operation})).unwrap_or_default());
        format!("{base}/v1/{model_path}:fetchPredictOperation")
    } else {
        match video_connection_base(&connection, &cfg) {
            Some(base) => format!("{base}/{}", urlencoding_like_video(&id)),
            None => return video_missing_base_error(&provider),
        }
    };
    let conn_id = connection
        .get("id")
        .and_then(Value::as_str)
        .map(|s| s.to_string());
    let api_key = connection
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let access_token = connection
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let token = if let Some(vertex_token) = vertex_token {
        vertex_token
    } else if !access_token.is_empty() {
        access_token
    } else {
        api_key.clone()
    };

    let timeout_ms = std::env::var("VIDEO_FETCH_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(120_000);
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(timeout_ms))
        .build()
    {
        Ok(c) => c,
        Err(e) => return v1_video_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let mut builder = match &vertex_poll_body {
        Some(body) => client
            .post(&url)
            .body(body.clone())
            .header("Content-Type", "application/json")
            .header("Accept", "application/json"),
        None => client.get(&url).header("Accept", "application/json"),
    };
    if !token.is_empty() {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    for (k, v) in &cfg.headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    let upstream = match builder.send().await {
        Ok(r) => r,
        Err(e) => {
            let msg = format!("[{provider}] video upstream fetch failed: {e}");
            let secrets = openproxy_media::video::SecretStrings {
                api_key: Some(api_key.clone()),
                access_token: if token.is_empty() {
                    None
                } else {
                    Some(token.clone())
                },
                ..Default::default()
            };
            return v1_video_error(
                StatusCode::BAD_GATEWAY,
                &openproxy_media::video::sanitize_text(&msg, &secrets),
            );
        }
    };
    let status =
        StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let ct = upstream
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let bytes = read_body_capped(upstream, MAX_UPSTREAM_MEDIA_BYTES)
        .await
        .unwrap_or_default();
    if !status.is_success() {
        let text = String::from_utf8_lossy(&bytes).to_string();
        let fallback = if text.is_empty() {
            format!("HTTP {}", status.as_u16())
        } else {
            text
        };
        let msg = format!(
            "[{provider}] {}",
            fallback.chars().take(2000).collect::<String>()
        );
        let secrets = openproxy_media::video::SecretStrings {
            api_key: Some(api_key.clone()),
            access_token: if token.is_empty() {
                None
            } else {
                Some(token.clone())
            },
            ..Default::default()
        };
        return v1_video_error(
            status,
            &openproxy_media::video::sanitize_text(&msg, &secrets),
        );
    }
    if provider == "vertex" {
        let value: Value =
            openproxy_core::json_depth::parse_guarded_json_slice(&bytes).unwrap_or(Value::Null);
        let job = vertex_operation_to_job(&value);
        return v1_video_response(
            serde_json::to_vec(&job).unwrap_or_default().into(),
            status,
            Some("application/json"),
            conn_id.as_deref(),
            "GET, OPTIONS",
        );
    }
    v1_video_response(
        bytes.into(),
        status,
        ct.as_deref(),
        conn_id.as_deref(),
        "GET, OPTIONS",
    )
}

fn percent_decode_simple(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

async fn api_not_found(uri: axum::http::Uri) -> Response {
    let path = uri.path().to_string();
    if path.starts_with("/api/") {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "not implemented", "path": path})),
        )
            .into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

/// Resolve a request path inside the Astro dist dir:
/// exact file -> `{path}.html` -> `{path}/index.html` ->
/// `{parent}/_dynamic.html` (dynamic-segment shell for
/// user-added provider ids) -> `index.html` SPA fallback for
/// extensionless unknown routes. Asset-like paths (with an
/// extension) that miss return `None` (404), never HTML.
/// Returns the file path to serve.
fn resolve_web_dist_file(dir: &std::path::Path, uri_path: &str) -> Option<PathBuf> {
    let mut segments: Vec<String> = Vec::new();
    for raw in uri_path.split('/') {
        if raw.is_empty() || raw == "." {
            continue;
        }
        let decoded = percent_decode_segment(raw)?;
        if decoded == ".."
            || decoded.contains('/')
            || decoded.contains('\\')
            || decoded.contains('\0')
            // Windows drive segment (`/C:/Windows/win.ini`): a
            // `C:` component makes the collected relative path
            // drive-prefixed, and `dir.join(rel)` then discards
            // `dir` entirely — arbitrary file read on Windows.
            // A colon is never valid in a Windows filename and no
            // dist asset carries one, so reject it outright
            // (also covers NTFS ADS `file:stream` spellings).
            || decoded.contains(':')
        {
            return None;
        }
        segments.push(decoded);
    }
    if segments.is_empty() {
        let index = dir.join("index.html");
        return index.is_file().then_some(index);
    }
    let rel: PathBuf = segments.iter().collect();
    let exact = dir.join(&rel);
    if exact.is_file() {
        return Some(exact);
    }
    let html = dir.join(format!("{}.html", rel.to_string_lossy()));
    if html.is_file() {
        return Some(html);
    }
    let nested_index = exact.join("index.html");
    if nested_index.is_file() {
        return Some(nested_index);
    }
    if segments.len() >= 2 {
        let parent: PathBuf = segments[..segments.len() - 1].iter().collect();
        let dynamic = dir.join(parent).join("_dynamic.html");
        if dynamic.is_file() {
            return Some(dynamic);
        }
    }
    let last = segments.last().map(String::as_str).unwrap_or_default();
    if last.contains('.') {
        return None; // missing asset: honest 404
    }
    let index = dir.join("index.html");
    index.is_file().then_some(index)
}

fn percent_decode_segment(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = raw.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn web_content_type(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        "webmanifest" => "application/manifest+json",
        "map" => "application/json",
        _ => "application/octet-stream",
    }
}

async fn serve_web_dist(dir: &std::path::Path, req: axum::extract::Request) -> Response {
    let method = req.method().clone();
    if method != axum::http::Method::GET && method != axum::http::Method::HEAD {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(file) = resolve_web_dist_file(dir, req.uri().path()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match tokio::fs::read(&file).await {
        Ok(bytes) => {
            let len = bytes.len();
            let body = if method == axum::http::Method::HEAD {
                axum::body::Body::empty()
            } else {
                axum::body::Body::from(bytes)
            };
            let mut resp = (StatusCode::OK, body).into_response();
            resp.headers_mut().insert(
                axum::http::header::CONTENT_TYPE,
                HeaderValue::from_static(web_content_type(&file)),
            );
            resp.headers_mut().insert(
                axum::http::header::CONTENT_LENGTH,
                HeaderValue::from_str(&len.to_string()).unwrap_or(HeaderValue::from_static("0")),
            );
            resp
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

pub fn build_router(web_dist: Option<PathBuf>) -> Router {
    build_router_with_state(web_dist, None)
}

pub mod auth_extra_routes;
pub mod auth_routes;
pub mod cli_tools_extra_routes;
pub mod cli_tools_routes;
pub mod combos_extra_routes;
pub mod conditional_json;
pub mod db_backups_routes;
pub mod guard;
pub mod key_access;
pub mod mcp_routes;
pub mod misc2_routes;
pub mod misc_routes;
pub mod missing_api_routes;
pub mod mock_routes;
pub mod models_extra_routes;
pub mod models_routes;
pub mod oauth_extra_routes;
pub mod oauth_routes;
pub mod observability;
pub mod precise_dispatch;
pub mod provider_extras_routes;
pub mod providers_routes;
pub mod proxy_pools_routes;
pub mod pxpipe_routes;
pub mod serve;
pub mod settings_extra_routes;
pub mod tunnel_routes;
pub mod usage_routes;
pub mod v1_extra_routes;
pub mod v1_models_cache;
pub mod v1_models_subroutes;
pub mod web_login_routes;
pub mod xiaomi_mimo_routes;

pub fn build_router_with_state(
    web_dist: Option<PathBuf>,
    store: Option<Arc<openproxy_db::sqlite_store::SqliteStore>>,
) -> Router {
    build_router_with_state_and_dir(web_dist, store, None)
}

pub fn build_router_with_state_and_dir(
    web_dist: Option<PathBuf>,
    store: Option<Arc<openproxy_db::sqlite_store::SqliteStore>>,
    data_dir: Option<PathBuf>,
) -> Router {
    let real_data_dir = data_dir.is_some();
    // Pre-generate the SAML SP keypair in the background: RSA-2048
    // keygen takes seconds and must not land on the first
    // /api/auth/saml/metadata request.
    if let Some(dir) = &data_dir {
        auth_extra_routes::warm_saml_sp_identity(dir.clone());
    }
    let state = AppState {
        store: store.unwrap_or_else(|| {
            Arc::new(
                openproxy_db::sqlite_store::SqliteStore::open_in_memory()
                    .expect("in-memory settings store"),
            )
        }),
        data_dir,
    };
    // Background OAuth token refresh (oracle backgroundTokenRefresh.js):
    // only for the real server (data_dir set), never in router tests.
    if real_data_dir {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let tick_state = state.clone();
            let tick: openproxy_gateway::sse_background_refresh::RefreshTick =
                std::sync::Arc::new(move || {
                    let load_state = tick_state.clone();
                    let load = move || load_state.store.get_provider_connections(None, Some(true));
                    let refresh_state = tick_state.clone();
                    let refresh_handle = handle.clone();
                    let refresh = move |conn: &Value| -> Result<(), String> {
                        let conn = conn.clone();
                        let st = refresh_state.clone();
                        refresh_handle
                            .block_on(async move {
                                usage_routes::refresh_oauth_connection_dispatch(&st, &conn).await
                            })
                            .map(|_| ())
                    };
                    openproxy_gateway::sse_background_refresh::run_background_token_refresh_tick(
                        &load, &refresh,
                    );
                });
            let _ = openproxy_gateway::sse_background_refresh::start_background_token_refresh_with(
                None, 10_000, tick,
            );
        }
    }
    let api = Router::new()
        .route("/health", get(health_get).options(health_options))
        .route("/api/health", get(health_get).options(health_options))
        .route("/api/tags", get(tags_get))
        .route("/api/version", get(version_get))
        .route("/api/settings", get(settings_get).patch(settings_patch))
        .route(
            "/api/settings/require-login",
            get(settings_require_login_get),
        )
        .route("/api/init", get(init_get))
        .route("/api/locale", axum::routing::post(locale_post))
        .route(
            "/api/db-backups",
            get(db_backups_routes::list_handler)
                .put(db_backups_routes::create_handler)
                .delete(db_backups_routes::cleanup_handler),
        )
        .route(
            "/api/db-backups/restore",
            axum::routing::post(db_backups_routes::restore_handler),
        )
        .route(
            "/api/db-backups/export",
            get(db_backups_routes::export_handler),
        )
        .route(
            "/api/db-backups/import",
            axum::routing::post(db_backups_routes::import_handler),
        )
        .route(
            "/api/db-backups/{id}",
            axum::routing::delete(db_backups_routes::delete_one_handler),
        )
        .route(
            "/api/db/reload",
            axum::routing::post(db_backups_routes::reload_handler),
        )
        .route(
            "/api/settings/database",
            get(settings_extra_routes::database_get).post(settings_extra_routes::database_post),
        )
        .route(
            "/api/settings/payload-rules",
            get(settings_extra_routes::payload_rules_get)
                .put(settings_extra_routes::payload_rules_put),
        )
        .route(
            "/api/settings/system-prompt",
            get(settings_extra_routes::system_prompt_get)
                .put(settings_extra_routes::system_prompt_put),
        )
        .route(
            "/api/settings/proxy-test",
            axum::routing::post(settings_extra_routes::proxy_test_post),
        )
        .route("/api/auth/status", get(auth_routes::auth_status))
        .route(
            "/api/auth/login",
            axum::routing::post(auth_routes::auth_login),
        )
        .route(
            "/api/auth/logout",
            axum::routing::post(auth_routes::auth_logout),
        )
        .route(
            "/api/auth/reset-password",
            axum::routing::post(auth_routes::auth_reset_password),
        )
        .route(
            "/api/auth/oidc/test",
            axum::routing::post(auth_extra_routes::oidc_test_post),
        )
        .route(
            "/api/auth/saml/test",
            axum::routing::post(auth_extra_routes::saml_test_post),
        )
        .route(
            "/api/auth/oidc/login",
            get(auth_extra_routes::oidc_login_get),
        )
        .route(
            "/api/auth/oidc/callback",
            get(auth_extra_routes::oidc_callback_get),
        )
        .route(
            "/api/auth/saml/start",
            get(auth_extra_routes::saml_start_get),
        )
        .route(
            "/api/auth/saml/acs",
            axum::routing::post(auth_extra_routes::saml_acs_post),
        )
        .route(
            "/api/auth/saml/metadata",
            get(auth_extra_routes::saml_metadata_get),
        )
        .route(
            "/api/auth/password",
            axum::routing::post(auth_extra_routes::password_post),
        )
        .route("/api/keys", get(keys_get).post(keys_post))
        .route(
            "/api/keys/{id}",
            get(key_get).put(key_put).delete(key_delete),
        )
        .route("/api/combos", get(combos_get).post(combos_post))
        .route(
            "/api/combos/presets",
            get(combos_extra_routes::combos_presets_get)
                .post(combos_extra_routes::combos_presets_post),
        )
        .route(
            "/api/combos/{id}",
            get(combo_get).put(combo_put).delete(combo_delete),
        )
        .route(
            "/api/combos/{id}/health",
            get(combos_extra_routes::combo_health_get)
                .delete(combos_extra_routes::combo_health_delete),
        )
        .route(
            "/api/cli-tools/all-statuses",
            get(cli_tools_routes::cli_tools_all_statuses),
        )
        .route(
            "/api/cli-tools/antigravity-mitm",
            get(cli_tools_extra_routes::antigravity_mitm_get)
                .post(cli_tools_extra_routes::antigravity_mitm_post)
                .delete(cli_tools_extra_routes::antigravity_mitm_delete)
                .patch(cli_tools_extra_routes::antigravity_mitm_patch),
        )
        .route(
            "/api/cli-tools/antigravity-mitm/alias",
            get(cli_tools_extra_routes::antigravity_mitm_alias_get)
                .put(cli_tools_extra_routes::antigravity_mitm_alias_put),
        )
        .route(
            "/api/cli-tools/claude-settings",
            get(cli_tools_extra_routes::claude_settings_get)
                .post(cli_tools_extra_routes::claude_settings_post)
                .delete(cli_tools_extra_routes::claude_settings_delete),
        )
        .route(
            "/api/cli-tools/cline-settings",
            get(cli_tools_extra_routes::cline_settings_get)
                .post(cli_tools_extra_routes::cline_settings_post)
                .delete(cli_tools_extra_routes::cline_settings_delete),
        )
        .route(
            "/api/cli-tools/codex-profiles",
            get(cli_tools_extra_routes::codex_profiles_get)
                .post(cli_tools_extra_routes::codex_profiles_post)
                .delete(cli_tools_extra_routes::codex_profiles_delete),
        )
        .route(
            "/api/cli-tools/codex-settings",
            get(cli_tools_extra_routes::codex_settings_get)
                .post(cli_tools_extra_routes::codex_settings_post)
                .delete(cli_tools_extra_routes::codex_settings_delete),
        )
        .route(
            "/api/cli-tools/copilot-settings",
            get(cli_tools_extra_routes::copilot_settings_get)
                .post(cli_tools_extra_routes::copilot_settings_post)
                .delete(cli_tools_extra_routes::copilot_settings_delete),
        )
        .route(
            "/api/cli-tools/droid-settings",
            get(cli_tools_extra_routes::droid_settings_get)
                .post(cli_tools_extra_routes::droid_settings_post)
                .delete(cli_tools_extra_routes::droid_settings_delete),
        )
        .route(
            "/api/cli-tools/hermes-profiles",
            get(cli_tools_extra_routes::hermes_profiles_get),
        )
        .route(
            "/api/cli-tools/jcode-settings",
            get(cli_tools_extra_routes::jcode_settings_get)
                .post(cli_tools_extra_routes::jcode_settings_post)
                .delete(cli_tools_extra_routes::jcode_settings_delete),
        )
        .route(
            "/api/cli-tools/kilo-settings",
            get(cli_tools_extra_routes::kilo_settings_get)
                .post(cli_tools_extra_routes::kilo_settings_post)
                .delete(cli_tools_extra_routes::kilo_settings_delete),
        )
        .route(
            "/api/cli-tools/openclaw-settings",
            get(cli_tools_extra_routes::openclaw_settings_get)
                .post(cli_tools_extra_routes::openclaw_settings_post)
                .delete(cli_tools_extra_routes::openclaw_settings_delete),
        )
        .route(
            "/api/cli-tools/opencode-settings",
            get(cli_tools_extra_routes::opencode_settings_get)
                .post(cli_tools_extra_routes::opencode_settings_post)
                .patch(cli_tools_extra_routes::opencode_settings_patch)
                .delete(cli_tools_extra_routes::opencode_settings_delete),
        )
        .route(
            "/api/cli-tools/codewhale-settings",
            get(cli_tools_extra_routes::codewhale_settings_get)
                .post(cli_tools_extra_routes::codewhale_settings_post)
                .delete(cli_tools_extra_routes::codewhale_settings_delete),
        )
        .route(
            "/api/cli-tools/cowork-settings",
            get(cli_tools_extra_routes::cowork_settings_get)
                .post(cli_tools_extra_routes::cowork_settings_post)
                .delete(cli_tools_extra_routes::cowork_settings_delete),
        )
        .route(
            "/api/cli-tools/cowork-mcp-registry",
            get(cli_tools_extra_routes::cowork_mcp_registry_get),
        )
        .route(
            "/api/cli-tools/cowork-mcp-tools",
            axum::routing::post(cli_tools_extra_routes::cowork_mcp_tools_post),
        )
        .route(
            "/api/cli-tools/crush-settings",
            get(cli_tools_extra_routes::crush_settings_get)
                .post(cli_tools_extra_routes::crush_settings_post)
                .delete(cli_tools_extra_routes::crush_settings_delete),
        )
        .route(
            "/api/cli-tools/deepseek-tui-settings",
            get(cli_tools_extra_routes::deepseek_tui_settings_get)
                .post(cli_tools_extra_routes::deepseek_tui_settings_post)
                .delete(cli_tools_extra_routes::deepseek_tui_settings_delete),
        )
        .route(
            "/api/cli-tools/forge-settings",
            get(cli_tools_extra_routes::forge_settings_get)
                .post(cli_tools_extra_routes::forge_settings_post)
                .delete(cli_tools_extra_routes::forge_settings_delete),
        )
        .route(
            "/api/cli-tools/grok-build-settings",
            get(cli_tools_extra_routes::grok_build_settings_get)
                .post(cli_tools_extra_routes::grok_build_settings_post)
                .delete(cli_tools_extra_routes::grok_build_settings_delete),
        )
        .route(
            "/api/cli-tools/hermes-settings",
            get(cli_tools_extra_routes::hermes_settings_get)
                .post(cli_tools_extra_routes::hermes_settings_post)
                .delete(cli_tools_extra_routes::hermes_settings_delete),
        )
        .route(
            "/api/cli-tools/omp-settings",
            get(cli_tools_extra_routes::omp_settings_get)
                .post(cli_tools_extra_routes::omp_settings_post)
                .delete(cli_tools_extra_routes::omp_settings_delete),
        )
        .route(
            "/api/cli-tools/pi-settings",
            get(cli_tools_extra_routes::pi_settings_get)
                .post(cli_tools_extra_routes::pi_settings_post)
                .delete(cli_tools_extra_routes::pi_settings_delete),
        )
        .route(
            "/api/cli-tools/smelt-settings",
            get(cli_tools_extra_routes::smelt_settings_get)
                .post(cli_tools_extra_routes::smelt_settings_post)
                .delete(cli_tools_extra_routes::smelt_settings_delete),
        )
        .route(
            "/api/providers",
            get(providers_routes::providers_get).post(providers_routes::providers_post),
        )
        .route(
            "/api/oauth/commandcode/auto-import",
            get(oauth_routes::commandcode_auto_import),
        )
        .route(
            "/api/oauth/codex/bulk-import",
            axum::routing::post(oauth_extra_routes::codex_bulk_import),
        )
        .route(
            "/api/oauth/codex/stop-proxy",
            get(oauth_extra_routes::codex_stop_proxy).post(oauth_extra_routes::codex_stop_proxy),
        )
        .route(
            "/api/oauth/cursor/auto-import",
            get(oauth_extra_routes::cursor_auto_import),
        )
        .route(
            "/api/oauth/cursor/import",
            axum::routing::post(oauth_extra_routes::cursor_import)
                .get(oauth_extra_routes::cursor_import_instructions),
        )
        .route(
            "/api/oauth/gitlab/pat",
            axum::routing::post(oauth_extra_routes::gitlab_pat),
        )
        .route(
            "/api/oauth/grok-cli/bulk-import",
            axum::routing::post(oauth_extra_routes::grok_cli_bulk_import),
        )
        .route(
            "/api/oauth/iflow/cookie",
            axum::routing::post(oauth_extra_routes::iflow_cookie),
        )
        .route(
            "/api/oauth/kiro/api-key",
            axum::routing::post(oauth_extra_routes::kiro_api_key),
        )
        .route(
            "/api/oauth/kiro/auto-import",
            get(oauth_extra_routes::kiro_auto_import),
        )
        .route(
            "/api/oauth/kiro/import",
            axum::routing::post(oauth_extra_routes::kiro_import),
        )
        .route(
            "/api/oauth/kiro/import-cli-proxy",
            axum::routing::post(oauth_extra_routes::kiro_import_cli_proxy),
        )
        .route(
            "/api/oauth/kiro/social-authorize",
            get(oauth_extra_routes::kiro_social_authorize),
        )
        .route(
            "/api/oauth/kiro/social-exchange",
            axum::routing::post(oauth_extra_routes::kiro_social_exchange),
        )
        .route(
            "/api/oauth/xai/manual-code",
            axum::routing::post(oauth_extra_routes::xai_manual_code),
        )
        .route(
            "/api/oauth/xai/stop-proxy",
            get(oauth_extra_routes::xai_stop_proxy).post(oauth_extra_routes::xai_stop_proxy),
        )
        .route(
            "/api/oauth/xiaomi-mimo/api-key",
            axum::routing::post(oauth_extra_routes::xiaomi_mimo_api_key),
        )
        .route(
            "/api/oauth/xiaomi-mimo/authorize",
            get(oauth_extra_routes::xiaomi_mimo_authorize),
        )
        .route(
            "/api/oauth/xiaomi-mimo/auto-import",
            get(oauth_extra_routes::xiaomi_mimo_auto_import),
        )
        .route(
            "/api/oauth/xiaomi-mimo/exchange",
            axum::routing::post(oauth_extra_routes::xiaomi_mimo_exchange),
        )
        .route(
            "/api/oauth/xiaomi-mimo/poll-status",
            get(oauth_extra_routes::xiaomi_mimo_poll_status),
        )
        .route(
            "/api/oauth/xiaomi-mimo/login/start",
            axum::routing::post(xiaomi_mimo_routes::xiaomi_mimo_login_start),
        )
        .route(
            "/api/oauth/xiaomi-mimo/login/status",
            get(xiaomi_mimo_routes::xiaomi_mimo_login_status),
        )
        .route(
            "/api/oauth/zed/auto-import",
            get(oauth_extra_routes::zed_auto_import),
        )
        .route(
            "/api/oauth/zed/exchange",
            axum::routing::post(oauth_extra_routes::zed_exchange),
        )
        .route(
            "/api/oauth/zed/import",
            axum::routing::post(oauth_extra_routes::zed_import),
        )
        .route(
            "/api/oauth/zed/poll-status",
            get(oauth_extra_routes::zed_poll_status),
        )
        .route(
            "/api/oauth/zed/register-session",
            axum::routing::post(oauth_extra_routes::zed_register_session),
        )
        .route(
            "/api/oauth/zed/start-proxy",
            get(oauth_extra_routes::zed_start_proxy),
        )
        .route(
            "/api/oauth/codex/start-proxy",
            get(oauth_extra_routes::codex_start_proxy),
        )
        .route(
            "/api/oauth/xai/start-proxy",
            get(oauth_extra_routes::xai_start_proxy),
        )
        .route(
            "/api/oauth/zed/authorize",
            get(oauth_extra_routes::zed_authorize),
        )
        .route(
            "/api/oauth/zed/stop-proxy",
            get(oauth_extra_routes::zed_stop_proxy).post(oauth_extra_routes::zed_stop_proxy),
        )
        .route(
            "/api/oauth/{provider}/authorize",
            get(oauth_extra_routes::provider_authorize),
        )
        .route(
            "/api/oauth/{provider}/device-code",
            get(oauth_extra_routes::provider_device_code),
        )
        .route(
            "/api/oauth/{provider}/exchange",
            axum::routing::post(oauth_extra_routes::provider_exchange),
        )
        .route(
            "/api/oauth/{provider}/lease-connect",
            axum::routing::post(oauth_extra_routes::provider_lease_connect),
        )
        .route(
            "/api/oauth/{provider}/lease-status",
            get(oauth_extra_routes::provider_lease_status),
        )
        .route(
            "/api/oauth/{provider}/poll",
            axum::routing::post(oauth_extra_routes::provider_poll),
        )
        .route(
            "/api/oauth/{provider}/poll-status",
            get(oauth_extra_routes::provider_poll_status),
        )
        .route(
            "/api/providers/filters",
            get(provider_extras_routes::filters_get).put(provider_extras_routes::filters_put),
        )
        .route(
            "/api/providers/suggested-models",
            get(provider_extras_routes::suggested_models_get),
        )
        .route(
            "/api/providers/client",
            get(providers_routes::providers_client_get),
        )
        .route(
            "/api/providers/validate",
            axum::routing::post(provider_extras_routes::providers_validate),
        )
        .route(
            "/api/providers/test-batch",
            axum::routing::post(provider_extras_routes::test_batch),
        )
        .route(
            "/api/providers/{id}",
            get(providers_routes::provider_get)
                .put(providers_routes::provider_put)
                .delete(providers_routes::provider_delete),
        )
        .route(
            "/api/providers/{id}/models",
            get(provider_extras_routes::provider_models_get),
        )
        .route(
            "/api/providers/{id}/overrides",
            get(provider_extras_routes::overrides_get).put(provider_extras_routes::overrides_put),
        )
        .route(
            "/api/providers/{id}/test",
            axum::routing::post(provider_extras_routes::provider_test),
        )
        .route(
            "/api/provider-nodes",
            get(provider_extras_routes::nodes_get).post(provider_extras_routes::nodes_post),
        )
        .route(
            "/api/provider-nodes/validate",
            axum::routing::post(provider_extras_routes::node_validate),
        )
        .route(
            "/api/provider-nodes/{id}",
            axum::routing::put(provider_extras_routes::node_put)
                .delete(provider_extras_routes::node_delete),
        )
        .route(
            "/api/pricing",
            get(provider_extras_routes::pricing_get)
                .patch(provider_extras_routes::pricing_patch)
                .delete(provider_extras_routes::pricing_delete),
        )
        .route(
            "/api/models",
            get(models_routes::models_get).put(models_routes::models_put),
        )
        .route(
            "/api/models/alias",
            get(models_routes::alias_get)
                .put(models_routes::alias_put)
                .delete(models_routes::alias_delete),
        )
        .route(
            "/api/models/disabled",
            get(models_routes::disabled_get)
                .post(models_routes::disabled_post)
                .delete(models_routes::disabled_delete),
        )
        .route(
            "/api/models/custom",
            get(models_extra_routes::custom_get)
                .post(models_extra_routes::custom_post)
                .delete(models_extra_routes::custom_delete),
        )
        .route(
            "/api/models/availability",
            get(models_extra_routes::availability_get).post(models_extra_routes::availability_post),
        )
        .route(
            "/api/models/catalog-sync",
            get(models_extra_routes::catalog_sync_get).post(models_extra_routes::catalog_sync_post),
        )
        .route(
            "/api/models/test",
            axum::routing::post(models_extra_routes::model_test_post),
        )
        .route(
            "/api/models/favorites",
            get(models_extra_routes::favorites_get).put(models_extra_routes::favorites_put),
        )
        .route("/api/catalog", get(models_extra_routes::catalog_get))
        .route(
            "/api/providers/web-login",
            get(web_login_routes::web_login_get)
                .post(web_login_routes::web_login_post)
                .delete(web_login_routes::web_login_delete),
        )
        .route("/api/tunnel/status", get(tunnel_routes::status_get))
        .route(
            "/api/tunnel/enable",
            axum::routing::post(tunnel_routes::enable_post),
        )
        .route(
            "/api/tunnel/disable",
            axum::routing::post(tunnel_routes::disable_post),
        )
        .route(
            "/api/tunnel/tailscale-check",
            get(tunnel_routes::tailscale_check_get),
        )
        .route(
            "/api/tunnel/tailscale-enable",
            axum::routing::post(tunnel_routes::tailscale_enable_post),
        )
        .route(
            "/api/tunnel/tailscale-disable",
            axum::routing::post(tunnel_routes::tailscale_disable_post),
        )
        .route(
            "/api/tunnel/tailscale-install",
            axum::routing::post(tunnel_routes::tailscale_install_post),
        )
        .route("/api/usage/stats", get(usage_routes::stats_get))
        .route("/api/usage/history", get(usage_routes::history_get))
        .route("/api/usage/chart", get(usage_routes::chart_get))
        .route("/api/usage/logs", get(usage_routes::logs_get))
        .route(
            "/api/usage/request-logs",
            get(usage_routes::request_logs_get),
        )
        .route(
            "/api/usage/request-details",
            get(usage_routes::request_details_get),
        )
        .route("/api/usage/providers", get(usage_routes::providers_get))
        .route("/api/usage/stream", get(usage_routes::stream_get))
        .route(
            "/api/usage/{connectionId}/claude-reset",
            axum::routing::post(usage_routes::claude_reset_post),
        )
        .route(
            "/api/usage/{connectionId}/codex-reset-credits",
            axum::routing::get(usage_routes::codex_reset_credits_get)
                .post(usage_routes::codex_reset_credits_post),
        )
        .route(
            "/api/usage/{connectionId}",
            get(usage_routes::connection_usage_get),
        )
        .route("/api/usage/daily", get(misc_routes::usage_daily_get))
        .route("/api/cache/stats", get(misc_routes::cache_stats_get))
        .route(
            "/api/compression/stats",
            get(misc_routes::compression_stats_get),
        )
        .route(
            "/api/version/update",
            get(misc_routes::version_update_get).post(misc_routes::version_update_post),
        )
        .route(
            "/api/dashboard/shutdown",
            axum::routing::post(misc_routes::dashboard_shutdown_post),
        )
        .route(
            "/api/version/shutdown",
            axum::routing::post(misc_routes::version_shutdown_post),
        )
        .route(
            "/api/combos/test-model",
            axum::routing::post(misc2_routes::combos_test_model_post),
        )
        .route(
            "/api/dashboard/chat/completions",
            axum::routing::post(misc2_routes::dashboard_chat_completions_post),
        )
        .route(
            "/api/headroom/extras",
            get(misc2_routes::headroom_extras_get)
                .post(misc2_routes::headroom_extras_post)
                .delete(misc2_routes::headroom_extras_delete),
        )
        .route(
            "/api/headroom/restart",
            axum::routing::post(misc2_routes::headroom_restart_post),
        )
        .route(
            "/api/headroom/start",
            axum::routing::post(misc2_routes::headroom_start_post),
        )
        .route(
            "/api/headroom/status",
            get(misc2_routes::headroom_status_get),
        )
        .route(
            "/api/headroom/stop",
            axum::routing::post(misc2_routes::headroom_stop_post),
        )
        .route(
            "/api/headroom/proxy/{*path}",
            axum::routing::any(missing_api_routes::headroom_proxy),
        )
        .route("/api/mock/status", get(mock_routes::mock_status_get))
        .route(
            "/api/providers/kilo/free-models",
            get(misc2_routes::kilo_free_models_get),
        )
        .route(
            "/api/translator/console-logs",
            get(misc2_routes::translator_console_logs_get)
                .delete(misc2_routes::translator_console_logs_delete),
        )
        .route(
            "/api/translator/load",
            get(misc2_routes::translator_load_get),
        )
        .route(
            "/api/translator/save",
            axum::routing::post(misc2_routes::translator_save_post),
        )
        .route(
            "/api/translator/send",
            axum::routing::post(misc2_routes::translator_send_post),
        )
        .route(
            "/api/translator/translate",
            axum::routing::post(misc2_routes::translator_translate_post),
        )
        .route("/api/mitm-config", get(missing_api_routes::mitm_config_get))
        .route(
            "/api/mitm/start",
            axum::routing::post(missing_api_routes::mitm_start_post),
        )
        .route(
            "/api/mitm/stop",
            axum::routing::post(missing_api_routes::mitm_stop_post),
        )
        .route(
            "/api/observability/logs",
            get(missing_api_routes::observability_logs_get),
        )
        .route(
            "/api/quota/auto-ping/tick",
            axum::routing::post(missing_api_routes::quota_auto_ping_tick_post),
        )
        .route(
            "/api/media-providers/tts/voices",
            get(missing_api_routes::tts_voices_get),
        )
        .route(
            "/api/media-providers/tts/deepgram/voices",
            get(missing_api_routes::tts_deepgram_voices_get),
        )
        .route(
            "/api/media-providers/tts/elevenlabs/voices",
            get(missing_api_routes::tts_elevenlabs_voices_get),
        )
        .route(
            "/api/media-providers/tts/inworld/voices",
            get(missing_api_routes::tts_inworld_voices_get),
        )
        .route(
            "/api/media-providers/tts/minimax/voices",
            get(missing_api_routes::tts_minimax_voices_get),
        )
        .route(
            "/api/translator/console-logs/stream",
            get(missing_api_routes::translator_console_logs_stream_get),
        )
        .route("/api/pxpipe/status", get(pxpipe_routes::status_get))
        .route(
            "/api/pxpipe/health",
            get(pxpipe_routes::health_get).post(pxpipe_routes::health_post),
        )
        .route("/api/pxpipe/stats", get(pxpipe_routes::stats_get))
        .route("/api/pxpipe/logs", get(pxpipe_routes::logs_get))
        .route(
            "/api/mcp/{plugin}/message",
            axum::routing::post(mcp_routes::message_post),
        )
        .route("/api/mcp/{plugin}/sse", get(mcp_routes::sse_get))
        .route(
            "/api/pxpipe/start",
            axum::routing::post(pxpipe_routes::start_post),
        )
        .route(
            "/api/pxpipe/stop",
            axum::routing::post(pxpipe_routes::stop_post),
        )
        .route(
            "/api/pxpipe/restart",
            axum::routing::post(pxpipe_routes::restart_post),
        )
        .route(
            "/api/pxpipe/install",
            axum::routing::post(pxpipe_routes::install_post),
        )
        .route(
            "/api/proxy-pools",
            get(proxy_pools_routes::pools_get).post(proxy_pools_routes::pools_post),
        )
        .route(
            "/api/proxy-pools/vercel-deploy",
            axum::routing::post(proxy_pools_routes::vercel_deploy),
        )
        .route(
            "/api/proxy-pools/cloudflare-deploy",
            axum::routing::post(proxy_pools_routes::cloudflare_deploy),
        )
        .route(
            "/api/proxy-pools/deno-deploy",
            axum::routing::post(proxy_pools_routes::deno_deploy),
        )
        .route(
            "/api/proxy-pools/netlify-deploy",
            axum::routing::post(proxy_pools_routes::netlify_deploy),
        )
        .route(
            "/api/proxy-pools/{id}/test",
            axum::routing::post(proxy_pools_routes::pool_test),
        )
        .route(
            "/api/proxy-pools/{id}",
            get(proxy_pools_routes::pool_get)
                .put(proxy_pools_routes::pool_put)
                .delete(proxy_pools_routes::pool_delete),
        )
        .route(
            "/v1/chat/completions",
            axum::routing::options(|| v1_options(v1::options_chat(), v1::cors_headers_chat()))
                .post(v1_post_chat),
        )
        .route(
            "/v1/models",
            get(v1_models_get).options(|| v1_cors_options("GET, OPTIONS")),
        )
        .route(
            "/v1/models/info",
            get(v1_models_subroutes::v1_models_info_get)
                .options(v1_models_subroutes::v1_models_subroute_options),
        )
        .route(
            "/v1/models/{*path}",
            get(v1_models_subroutes::v1_models_catchall_get)
                .options(v1_models_subroutes::v1_models_subroute_options),
        )
        .route(
            "/v1/embeddings",
            axum::routing::options(|| v1_cors_options("POST, OPTIONS")).post(v1_embeddings_post),
        )
        .route(
            "/v1/audio/speech",
            axum::routing::options(|| v1_cors_options("POST, OPTIONS")).post(v1_audio_speech_post),
        )
        .route(
            "/v1/audio/transcriptions",
            axum::routing::options(|| v1_cors_options("POST, OPTIONS"))
                .post(v1_audio_transcriptions_post),
        )
        .route(
            "/v1/images/generations",
            axum::routing::options(|| v1_cors_options("POST, OPTIONS"))
                .post(v1_images_generations_post),
        )
        .route(
            "/v1/systemone",
            axum::routing::options(|| v1_cors_options("POST, OPTIONS")).post(v1_systemone_post),
        )
        .route(
            "/v1/responses",
            axum::routing::options(|| {
                v1_options(v1::options_responses(), v1::cors_headers_responses())
            })
            .post(v1_post_responses),
        )
        .route(
            "/v1/videos/generations",
            axum::routing::options(|| async {
                let mut resp = StatusCode::OK.into_response();
                resp.headers_mut()
                    .extend(v1_video_cors_methods("POST, OPTIONS"));
                resp
            })
            .post(
                |axum::extract::State(state): axum::extract::State<AppState>,
                 req: axum::http::Request<axum::body::Body>| async move {
                    v1_video_create_handler(state, "generations".to_string(), req).await
                },
            ),
        )
        .route(
            "/v1/videos/edits",
            axum::routing::options(|| async {
                let mut resp = StatusCode::OK.into_response();
                resp.headers_mut()
                    .extend(v1_video_cors_methods("POST, OPTIONS"));
                resp
            })
            .post(
                |axum::extract::State(state): axum::extract::State<AppState>,
                 req: axum::http::Request<axum::body::Body>| async move {
                    v1_video_create_handler(state, "edits".to_string(), req).await
                },
            ),
        )
        .route(
            "/v1/videos/extensions",
            axum::routing::options(|| async {
                let mut resp = StatusCode::OK.into_response();
                resp.headers_mut()
                    .extend(v1_video_cors_methods("POST, OPTIONS"));
                resp
            })
            .post(
                |axum::extract::State(state): axum::extract::State<AppState>,
                 req: axum::http::Request<axum::body::Body>| async move {
                    v1_video_create_handler(state, "extensions".to_string(), req).await
                },
            ),
        )
        .route(
            "/v1/videos/{id}",
            axum::routing::options(|| async {
                let mut resp = StatusCode::OK.into_response();
                resp.headers_mut()
                    .extend(v1_video_cors_methods("GET, OPTIONS"));
                resp
            })
            .get(v1_video_get_handler),
        )
        .route(
            "/v1beta/models",
            get(v1_extra_routes::v1beta_models_get).options(v1_extra_routes::v1beta_options),
        )
        .route(
            "/v1beta/models/{*path}",
            axum::routing::post(v1_extra_routes::v1beta_models_post)
                .options(v1_extra_routes::v1beta_options),
        )
        .route(
            "/v1/search",
            axum::routing::options(v1_extra_routes::search_options)
                .post(v1_extra_routes::search_post),
        )
        .route(
            "/v1/web/fetch",
            axum::routing::options(v1_extra_routes::web_fetch_options)
                .post(v1_extra_routes::web_fetch_post),
        )
        .route(
            "/v1/messages",
            axum::routing::options(v1_extra_routes::messages_options)
                .post(v1_extra_routes::messages_post),
        )
        .route(
            "/v1/messages/count_tokens",
            axum::routing::options(v1_extra_routes::count_tokens_options)
                .post(v1_extra_routes::count_tokens_post),
        )
        .route(
            "/v1/audio/voices",
            get(v1_extra_routes::audio_voices_get).options(v1_extra_routes::audio_voices_options),
        )
        .route(
            "/v1/api/chat",
            axum::routing::options(v1_extra_routes::api_chat_options)
                .post(v1_extra_routes::api_chat_post),
        )
        .route(
            "/v1/responses/compact",
            axum::routing::options(v1_extra_routes::responses_compact_options)
                .post(v1_extra_routes::responses_compact_post),
        )
        // Routes (missing oracle routes + rewrite
        // aliases). Registered before the /api/{*path} catch-all;
        // static segments win over {provider}/{id} params above.
        .route(
            "/api/cli-tools/devin-settings",
            get(cli_tools_routes::devin_settings_get),
        )
        .route(
            "/api/oauth/codex/import-token",
            axum::routing::post(oauth_routes::codex_import_token),
        )
        .route(
            "/api/oauth/trae/start-proxy",
            get(oauth_routes::trae_start_proxy),
        )
        .route(
            "/api/oauth/trae/stop-proxy",
            get(oauth_routes::trae_stop_proxy).post(oauth_routes::trae_stop_proxy),
        )
        .route(
            "/api/oauth/trae/register-session",
            axum::routing::post(oauth_routes::trae_register_session),
        )
        .route(
            "/api/oauth/trae/poll-status",
            get(oauth_routes::trae_poll_status),
        )
        .route(
            "/api/oauth/trae/ide-status",
            get(oauth_routes::trae_ide_status),
        )
        .route(
            "/api/oauth/windsurf/start-proxy",
            get(oauth_routes::windsurf_start_proxy),
        )
        .route(
            "/api/oauth/windsurf/stop-proxy",
            get(oauth_routes::windsurf_stop_proxy).post(oauth_routes::windsurf_stop_proxy),
        )
        .route(
            "/api/oauth/windsurf/register-session",
            axum::routing::post(oauth_routes::windsurf_register_session),
        )
        .route(
            "/api/oauth/windsurf/poll-status",
            get(oauth_routes::windsurf_poll_status),
        )
        .route(
            "/api/oauth/windsurf/ide-status",
            get(oauth_routes::windsurf_ide_status),
        )
        .route(
            "/api/providers/{id}/test-models",
            axum::routing::post(missing_api_routes::provider_test_models_post),
        )
        .route(
            "/api/shutdown",
            axum::routing::post(misc_routes::shutdown_post),
        )
        .route(
            "/v1",
            axum::routing::any(missing_api_routes::v1_alias_dispatch),
        )
        .route(
            "/v1/v1",
            axum::routing::any(missing_api_routes::v1_alias_dispatch),
        )
        .route(
            "/v1/v1/{*path}",
            axum::routing::any(missing_api_routes::v1_alias_dispatch),
        )
        .route(
            "/codex/{*path}",
            axum::routing::any(missing_api_routes::v1_alias_dispatch),
        )
        .route(
            "/responses",
            axum::routing::any(missing_api_routes::v1_alias_dispatch),
        )
        .route(
            "/systemone",
            axum::routing::any(missing_api_routes::v1_alias_dispatch),
        )
        // Unmatched /api/* -> 404 JSON. Explicit wildcard (not
        // Router::fallback) so merging with the static fallback
        // service stays valid (merge panics on two fallbacks).
        .route("/api/{*path}", axum::routing::any(api_not_found))
        .with_state(state.clone());

    // CSP phase-2 dist-wide inline-script hash union (round 38):
    // computed once here from the dist being served, so soft
    // navigation clones are covered by every page's policy.
    let csp_dist_hashes = std::sync::Arc::new(
        web_dist
            .as_deref()
            .filter(|dir| dir.exists())
            .map(crate::observability::csp_dist_inline_script_hashes)
            .unwrap_or_default(),
    );
    let merged = match web_dist {
        Some(dir) if dir.exists() => {
            // API routes win: merged routes take precedence over the
            // static fallback. Astro `build.format: "file"` emits
            // `login.html`, `dashboard.html`, `dashboard/combos.html`
            // etc., so extensionless routes resolve to the sibling
            // `.html` file (E2E bug 1), not the index fallback.
            let serve_dir = dir.clone();
            api.merge(Router::new().fallback(move |req: axum::extract::Request| {
                let dir = serve_dir.clone();
                async move { serve_web_dist(&dir, req).await }
            }))
        }
        _ => api.route("/", get(|| async { Json(json!({"ok": true, "service": "openproxy", "webDist": "missing - build web/ first"})) })),
    };
    // Dashboard guard (dashboardGuard.js proxy()) wraps the merged
    // router. Layer order matters: the LAST `.layer()` added runs
    // FIRST (outermost). The guard fn extracts `Extension<AppState>`,
    // so the Extension layer must be outermost relative to the guard —
    // i.e. added AFTER it. A tower layer inserted via `layer()` runs
    // before previously added layers... in axum, later `.layer()`
    // calls wrap earlier ones, so Extension must be the final layer.
    merged
        // Oracle body-size parity (see guard::max_client_body_bytes):
        // `proxyClientMaxBodySize` defaults to 128mb for long-context
        // / base64 `/v1` payloads, so axum extractors must not keep
        // their 2 MiB default. The layer is router-wide because the
        // routes share one Router; generic `/api/*` JSON is still
        // capped at 2 MiB by the guard before handlers run.
        .layer(axum::extract::DefaultBodyLimit::max(
            crate::guard::max_client_body_bytes(),
        ))
        // Conditional JSON (ETag/304/gzip for large allowlisted
        // GETs) sits INSIDE the guard: layers added later wrap
        // earlier ones, so the guard authenticates before this
        // middleware can answer a revalidation with 304.
        .layer(axum::middleware::from_fn(
            crate::conditional_json::conditional_json_middleware,
        ))
        .layer(axum::middleware::from_fn(
            crate::xiaomi_mimo_routes::mimo_login_proxy,
        ))
        .layer(axum::middleware::from_fn(crate::guard::dashboard_guard))
        .layer(axum::Extension(state))
        // Outermost (added last): request-id + access log wrap
        // the guard too, so 401/403 rejections, 404/405s, and
        // static assets all carry `x-request-id` and failures
        // are logged with it (see observability.rs).
        .layer(axum::middleware::from_fn(
            crate::observability::request_id_middleware,
        ))
        // Security headers (nosniff / referrer / frame + CSP
        // report-only on HTML)
        // + CORS allow-headers widening wrap everything,
        // including guard rejections and static assets.
        .layer(axum::middleware::from_fn_with_state(
            csp_dist_hashes,
            crate::observability::security_headers_middleware,
        ))
}

#[cfg(test)]
mod v1x_tests {
    use super::*;

    #[test]
    fn multipart_header_params_cannot_inject_headers() {
        let (_ct, body) = build_multipart(
            &[("prompt", "line1\r\nline2")],
            Some((
                "file",
                "a\"b\r\nInjected: 1.wav",
                "audio/wav\r\nInjected: 2",
                b"data",
            )),
        );
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("filename=\"abInjected: 1.wav\""), "{text}");
        assert!(
            text.contains("Content-Type: audio/wavInjected: 2\r\n"),
            "{text}"
        );
        assert!(!text.contains("\r\nInjected:"), "{text}");
        // Field values are body content: CRLF preserved verbatim.
        assert!(text.contains("line1\r\nline2"), "{text}");
    }

    #[test]
    fn web_dist_resolution_rejects_traversal_spellings() {
        let dir = std::env::temp_dir().join(format!("op-web-dist-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("index.html"), "index").unwrap();
        std::fs::write(dir.join("assets/app.js"), "js").unwrap();
        assert!(resolve_web_dist_file(&dir, "/assets/app.js").is_some());
        for path in [
            "/../secret.txt",
            "/%2e%2e/secret.txt",
            "/assets/%2e%2e/%2e%2e/secret.txt",
            "/assets/..%2fsecret.txt",
            "/assets/..%5csecret.txt",
            // Windows drive / ADS spellings must not escape dist.
            "/C:/Windows/win.ini",
            "/assets/app.js:evil",
        ] {
            assert!(
                resolve_web_dist_file(&dir, path).is_none(),
                "must refuse {path}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upstream_supplied_url_classification() {
        // fal.ai status/response URLs are upstream-chosen: only the
        // configured origin or public https may be fetched.
        let target = "https://queue.fal.run/fal-ai/flux";
        assert_eq!(
            upstream_supplied_url_class(
                "https://queue.fal.run/fal-ai/flux/requests/1/status",
                target
            ),
            UpstreamUrlClass::SameOrigin
        );
        assert_eq!(
            upstream_supplied_url_class("https://cdn.example.com/result.json", target),
            UpstreamUrlClass::PublicHttps
        );
        for blocked in [
            "http://169.254.169.254/latest/meta-data/",
            "https://169.254.169.254/latest/meta-data/",
            "https://[::ffff:7f00:1]/status",
            "https://100.64.0.1/status",
            "http://queue.fal.run/fal-ai/flux/requests/1/status",
            "https://user:pass@queue.fal.run/status",
            "https://metadata.google.internal/computeMetadata/v1/",
        ] {
            assert_eq!(
                upstream_supplied_url_class(blocked, target),
                UpstreamUrlClass::Blocked,
                "{blocked}"
            );
        }
        // Operator-configured loopback base (mock/private provider):
        // same origin stays fetchable.
        assert_eq!(
            upstream_supplied_url_class(
                "http://127.0.0.1:9999/status",
                "http://127.0.0.1:9999/fal-ai/flux"
            ),
            UpstreamUrlClass::SameOrigin
        );
    }

    #[test]
    fn models_list_body_shapes_and_dedupes() {
        let rows = vec![
            json!({"provider": "openai", "model": "gpt-4o"}),
            json!({"provider": "openai", "model": "gpt-4o"}),
            json!({"provider": "deepseek", "model": "deepseek-chat"}),
            json!({"provider": "x", "model": ""}),
            json!({"provider": "", "model": "m"}),
        ];
        let body = models_list_body(&rows);
        assert_eq!(body["object"], "list");
        let data = body["data"].as_array().unwrap();
        assert_eq!(data.len(), 2);
        assert_eq!(data[0]["id"], "deepseek/deepseek-chat");
        assert_eq!(data[0]["owned_by"], "deepseek");
        assert_eq!(data[1]["id"], "openai/gpt-4o");
        assert_eq!(data[1]["object"], "model");
    }

    fn test_chat_target() -> ResolvedChatTarget {
        ResolvedChatTarget {
            provider: "test".to_string(),
            model: "m".to_string(),
            url: String::new(),
            api_key: String::new(),
            access_token: String::new(),
            api_type: String::new(),
            native_format: String::new(),
            headers: Vec::new(),
            auth: V1Auth::None,
            force_stream: false,
            base_override: false,
            connection: None,
            deployment: false,
            combo_member: None,
        }
    }

    #[tokio::test]
    async fn sse_translators_cap_oversize_line_and_binary_body() {
        use futures_util::StreamExt as _;
        use openproxy_core::upstream_body::MAX_SSE_LINE_BYTES;
        let oversize = "x".repeat(MAX_SSE_LINE_BYTES + 1);
        let store =
            std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
        // Anthropic -> OpenAI: frames before the oversize line are
        // emitted, then the stream errors (no clean [DONE]).
        let upstream = futures_util::stream::iter(vec![Ok::<_, reqwest::Error>(
            bytes::Bytes::from(format!(
                "data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"msg_1\",\"model\":\"claude\",\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n{oversize}"
            )),
        )]);
        let mut stream = Box::pin(anthropic_stream_to_openai_sse(
            upstream,
            test_chat_target(),
            store.clone(),
        ));
        let mut saw_ok = false;
        let mut saw_err = false;
        while let Some(item) = stream.next().await {
            match item {
                Ok(_) => saw_ok = true,
                Err(e) => {
                    saw_err = true;
                    assert!(e.to_string().contains("stream line larger than"), "{e}");
                }
            }
        }
        assert!(saw_ok && saw_err);
        // Translated text kind (ollama NDJSON): oversize line errors.
        let upstream = futures_util::stream::iter(vec![Ok::<_, reqwest::Error>(
            bytes::Bytes::from(oversize.clone()),
        )]);
        let mut stream = Box::pin(translated_stream_to_openai_sse(
            upstream,
            TranslatedKind::Ollama,
            test_chat_target(),
            store.clone(),
        ));
        let item = stream.next().await.unwrap();
        assert!(item
            .unwrap_err()
            .to_string()
            .contains("stream line larger than"));
        // Translated binary kind (kiro): whole-body buffer is capped.
        let upstream = futures_util::stream::iter(vec![Ok::<_, reqwest::Error>(
            bytes::Bytes::from(vec![0u8; MAX_UPSTREAM_BODY_BYTES + 1]),
        )]);
        let mut stream = Box::pin(translated_stream_to_openai_sse(
            upstream,
            TranslatedKind::Kiro,
            test_chat_target(),
            store,
        ));
        let item = stream.next().await.unwrap();
        assert!(item
            .unwrap_err()
            .to_string()
            .contains("response body larger than"));
        // Chat -> Responses: oversize line errors; under-cap [DONE]
        // stream ends cleanly with no error item.
        let mut stream = Box::pin(chat_sse_to_responses_sse(axum::body::Body::from(oversize)));
        let item = stream.next().await.unwrap();
        assert!(item
            .unwrap_err()
            .to_string()
            .contains("stream line larger than"));
        let mut stream = Box::pin(chat_sse_to_responses_sse(axum::body::Body::from(
            "data: [DONE]\n\n",
        )));
        assert!(stream.next().await.is_none());
    }

    #[test]
    fn anthropic_sse_translator_emits_openai_chunks_and_done() {
        // Mirrors oracle `translator/response/claude-to-openai.js` staged
        // contract: Claude `content_block_delta` text -> OpenAI delta.content,
        // `message_delta` stop_reason -> finish_reason, and we terminate with
        // the OpenAI sentinel.
        let mut st = json!({});
        let chunks = vec![
            json!({"type":"message_start","message":{"id":"msg_1","model":"claude-3-haiku-20240307","usage":{"input_tokens":3,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
            json!({"type":"message_stop"}),
        ];
        let mut emitted: Vec<String> = Vec::new();
        for c in &chunks {
            let translated =
                openproxy_translate::claude::claude_to_openai_response::claude_to_open_ai_response(
                    c,
                    &st,
                    &json!({"now": 1700000000000i64}),
                )
                .expect("translate");
            st = translated.get("state").cloned().unwrap_or(Value::Null);
            let response = translated.get("response").cloned().unwrap_or(Value::Null);
            let items: Vec<Value> = match response {
                Value::Array(a) => a,
                Value::Null => Vec::new(),
                other => vec![other],
            };
            for item in items {
                emitted.push(serde_json::to_string(&item).unwrap());
            }
        }
        let joined = emitted.join("\n");
        assert!(joined.contains("\"role\":\"assistant\""), "joined={joined}");
        assert!(joined.contains("\"content\":\"hi\""), "joined={joined}");
        assert!(
            joined.contains("\"finish_reason\":\"stop\""),
            "joined={joined}"
        );
    }

    #[test]
    fn shared_http_client_builds_for_each_budget() {
        for secs in [120, 180, 300] {
            assert!(shared_http_client(secs).is_ok(), "budget {secs}");
            // Second call hits the cached slot.
            assert!(shared_http_client(secs).is_ok(), "budget {secs} cached");
        }
        assert!(shared_http_client(7).is_ok(), "unknown budget builds fresh");
    }

    #[test]
    fn video_default_and_bare_xai() {
        // bare model defaults to xai; explicit provider/model preserved
        let store = openproxy_db::sqlite_store::SqliteStore::open_in_memory().expect("store");
        let (p1, m1) = resolve_video_model_for_create(&store, None).expect("no model");
        assert_eq!(p1, "xai");
        assert!(m1.is_none());
        let (p2, m2) =
            resolve_video_model_for_create(&store, Some("grok-imagine-video")).expect("bare");
        assert_eq!(p2, "xai");
        assert_eq!(m2.as_deref(), Some("grok-imagine-video"));
        let (p3, m3) =
            resolve_video_model_for_create(&store, Some("xai/grok-video")).expect("explicit");
        assert_eq!(p3, "xai");
        assert_eq!(m3.as_deref(), Some("grok-video"));
    }

    #[test]
    fn video_rejects_non_video_provider_explicit() {
        let store = openproxy_db::sqlite_store::SqliteStore::open_in_memory().expect("store");
        let err = resolve_video_model_for_create(&store, Some("openai/gpt-4o"))
            .expect_err("should reject");
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(err.1.contains("does not support video generation"));
    }

    #[test]
    fn video_poll_url_encoding() {
        assert_eq!(urlencoding_like_video("a/b"), "a%2Fb");
        assert_eq!(urlencoding_like_video("req-123_~."), "req-123_~.");
        // Registry base the poll/create handlers join the encoded
        // id onto (via `video_connection_base`).
        assert_eq!(
            openproxy_media::video::video_config("xai")
                .and_then(|cfg| cfg.base_url)
                .as_deref(),
            Some("https://api.x.ai/v1/videos")
        );
    }
    // ---- account locks + browser pool + live models ----

    fn lock_test_store(tag: &str) -> (std::path::PathBuf, openproxy_db::sqlite_store::SqliteStore) {
        let dir = std::env::temp_dir().join(format!(
            "openproxy-lock-wire-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("test.db");
        let store = openproxy_db::sqlite_store::SqliteStore::open(&db).unwrap();
        (db, store)
    }

    fn lock_test_conn(
        store: &openproxy_db::sqlite_store::SqliteStore,
        provider: &str,
        name: &str,
        api_key: &str,
    ) -> Value {
        store
            .create_provider_connection(&json!({
                "provider": provider,
                "authType": "apikey",
                "name": name,
                "apiKey": api_key,
                "isActive": true,
            }))
            .unwrap()
    }

    #[test]
    fn locked_account_skipped_then_all_locked_oracle_error() {
        let (_db, store) = lock_test_store("skip");
        let c1 = lock_test_conn(&store, "openai", "one", "key-one");
        let c2 = lock_test_conn(&store, "openai", "two", "key-two");
        // 429 on the first account: table lock + legacy mirror.
        record_account_outcome_for(
            &store,
            "openai",
            Some("gpt-test"),
            Some(&c1),
            429,
            "rate limit exceeded",
        );
        let rows = store.account_locks_for(c1["id"].as_str().unwrap()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].model, "gpt-test");
        assert!(rows[0].locked_until_ms > now_epoch_ms());
        assert_eq!(rows[0].backoff_level, 1);
        let fresh1 = store
            .get_provider_connection_by_id(c1["id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(fresh1["testStatus"], "unavailable");
        assert!(fresh1["modelLock_gpt-test"].as_str().is_some());
        // Selection skips the locked account.
        let target = resolve_chat_target(&store, "openai/gpt-test").unwrap();
        assert_eq!(target.api_key, "key-two");
        // Lock the second too: all-locked oracle 503 shape.
        record_account_outcome_for(
            &store,
            "openai",
            Some("gpt-test"),
            Some(&c2),
            401,
            "bad key",
        );
        let err = match resolve_v1_target_excluding_members(
            &store,
            "openai/gpt-test",
            V1TargetKind::Chat,
            &[],
            &[],
        ) {
            Ok(_) => panic!("all locked"),
            Err(TargetError::AllLocked(locked)) => locked,
            Err(TargetError::Plain(status, message)) => {
                panic!("expected all-locked, got {status} {message}")
            }
        };
        let resp =
            err.into_response_with_status(StatusCode::SERVICE_UNAVAILABLE, v1::cors_headers_chat());
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let retry_after: i64 = resp
            .headers()
            .get("retry-after")
            .unwrap()
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(retry_after >= 1, "retry-after {retry_after}");
        let body = futures_util::FutureExt::now_or_never(axum::body::to_bytes(
            resp.into_body(),
            usize::MAX,
        ))
        .expect("body ready")
        .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        let msg = body["error"]["message"].as_str().unwrap();
        assert!(msg.starts_with("[openai/gpt-test] "), "{msg}");
        assert!(msg.contains("(reset after "), "{msg}");
        // Other models are unaffected by the per-model locks.
        assert!(resolve_chat_target(&store, "openai/gpt-other").is_ok());
        // Request-scoped 400 does not lock.
        let (_db2, store2) = lock_test_store("req400");
        let c = lock_test_conn(&store2, "openai", "solo", "key-solo");
        record_account_outcome_for(
            &store2,
            "openai",
            Some("gpt-test"),
            Some(&c),
            400,
            "bad request",
        );
        assert!(store2
            .account_locks_for(c["id"].as_str().unwrap())
            .unwrap()
            .is_empty());
    }

    #[test]
    fn failure_lock_persists_restart_and_success_clears() {
        let (db, store) = lock_test_store("restart");
        let c1 = lock_test_conn(&store, "openai", "one", "key-one");
        let id = c1["id"].as_str().unwrap().to_string();
        record_account_outcome_for(
            &store,
            "openai",
            Some("gpt-test"),
            Some(&c1),
            429,
            "slow down",
        );
        drop(store);
        // Restart: lock still governs selection.
        let store = openproxy_db::sqlite_store::SqliteStore::open(&db).unwrap();
        assert_eq!(store.account_locks_for(&id).unwrap().len(), 1);
        assert!(resolve_chat_target(&store, "openai/gpt-test").is_err());
        // Success clears table + legacy mirror + error state.
        let fresh = store.get_provider_connection_by_id(&id).unwrap().unwrap();
        record_account_outcome_for(&store, "openai", Some("gpt-test"), Some(&fresh), 200, "");
        assert!(store.account_locks_for(&id).unwrap().is_empty());
        let fresh = store.get_provider_connection_by_id(&id).unwrap().unwrap();
        assert_eq!(fresh["testStatus"], "active");
        assert!(fresh["modelLock_gpt-test"].is_null());
        assert_eq!(fresh["backoffLevel"], json!(0));
        let target = resolve_chat_target(&store, "openai/gpt-test").unwrap();
        assert_eq!(target.api_key, "key-one");
    }

    #[test]
    fn success_clears_only_governing_model_lock_oracle() {
        // Oracle clearAccountError (auth.js:306-345): success on one
        // model clears that model's lock + __all + expired locks,
        // retains other models' active locks, and resets error
        // state only when no active lock remains.
        let (_db, store) = lock_test_store("clear-scope");
        let c1 = lock_test_conn(&store, "openai", "one", "key-one");
        let id = c1["id"].as_str().unwrap().to_string();
        // Lock model-a (429) and model-b (429), plus account-level.
        record_account_outcome_for(&store, "openai", Some("model-a"), Some(&c1), 429, "slow");
        let fresh = store.get_provider_connection_by_id(&id).unwrap().unwrap();
        record_account_outcome_for(&store, "openai", Some("model-b"), Some(&fresh), 429, "slow");
        let fresh = store.get_provider_connection_by_id(&id).unwrap().unwrap();
        record_account_outcome_for(&store, "openai", None, Some(&fresh), 401, "bad key");
        // An expired legacy-only lock for model-old.
        store
            .update_provider_connection(
                &id,
                &json!({"modelLock_model-old": iso_now_ms(now_epoch_ms() - 60_000)}),
            )
            .unwrap();
        let models: Vec<String> = store
            .account_locks_for(&id)
            .unwrap()
            .iter()
            .map(|l| l.model.clone())
            .collect();
        assert_eq!(models.len(), 3, "{models:?}");

        // Success on model-a: clears model-a + __all + expired
        // model-old, retains model-b; error state NOT reset.
        let fresh = store.get_provider_connection_by_id(&id).unwrap().unwrap();
        assert!(!record_account_outcome_for(
            &store,
            "openai",
            Some("model-a"),
            Some(&fresh),
            200,
            ""
        ));
        let rows = store.account_locks_for(&id).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].model, "model-b");
        let fresh = store.get_provider_connection_by_id(&id).unwrap().unwrap();
        assert!(fresh["modelLock_model-a"].is_null(), "{fresh}");
        assert!(fresh["modelLock___all"].is_null(), "{fresh}");
        assert!(fresh["modelLock_model-old"].is_null(), "{fresh}");
        assert!(fresh["modelLock_model-b"].as_str().is_some(), "{fresh}");
        assert_eq!(fresh["testStatus"], "unavailable", "{fresh}");
        assert!(fresh["lastError"].as_str().is_some(), "{fresh}");
        // Selection: model-a free again, model-b still locked.
        assert!(resolve_chat_target(&store, "openai/model-a").is_ok());
        assert!(resolve_chat_target(&store, "openai/model-b").is_err());

        // Success on model-b: last lock gone, error state resets.
        let fresh = store.get_provider_connection_by_id(&id).unwrap().unwrap();
        record_account_outcome_for(&store, "openai", Some("model-b"), Some(&fresh), 200, "");
        assert!(store.account_locks_for(&id).unwrap().is_empty());
        let fresh = store.get_provider_connection_by_id(&id).unwrap().unwrap();
        assert!(fresh["modelLock_model-b"].is_null(), "{fresh}");
        assert_eq!(fresh["testStatus"], "active", "{fresh}");
        assert!(fresh["lastError"].is_null(), "{fresh}");
        assert_eq!(fresh["backoffLevel"], json!(0), "{fresh}");

        // No-model success clears only expired locks (oracle):
        // an active model lock survives it.
        let fresh = store.get_provider_connection_by_id(&id).unwrap().unwrap();
        record_account_outcome_for(&store, "openai", Some("model-c"), Some(&fresh), 429, "slow");
        let fresh = store.get_provider_connection_by_id(&id).unwrap().unwrap();
        record_account_outcome_for(&store, "openai", None, Some(&fresh), 200, "");
        let rows = store.account_locks_for(&id).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].model, "model-c");
    }

    #[test]
    fn legacy_model_lock_filters_selection() {
        let (_db, store) = lock_test_store("legacy");
        let c1 = lock_test_conn(&store, "openai", "one", "key-one");
        let until = iso_now_ms(now_epoch_ms() + 600_000);
        store
            .update_provider_connection(
                c1["id"].as_str().unwrap(),
                &json!({ "modelLock_gpt-test": until }),
            )
            .unwrap();
        // No table row (written after open/backfill): legacy alone locks.
        assert!(store
            .account_locks_for(c1["id"].as_str().unwrap())
            .unwrap()
            .is_empty());
        let err = resolve_chat_target(&store, "openai/gpt-test").unwrap_err();
        assert_eq!(err.0, StatusCode::SERVICE_UNAVAILABLE);
        assert!(err.1.contains("reset after"), "{}", err.1);
        assert!(resolve_chat_target(&store, "openai/gpt-other").is_ok());
    }

    #[test]
    fn combo_skips_locked_member() {
        let (_db, store) = lock_test_store("combo");
        let c1 = lock_test_conn(&store, "openai", "one", "key-one");
        let _c2 = lock_test_conn(&store, "deepseek", "two", "key-two");
        record_account_outcome_for(
            &store,
            "openai",
            Some("gpt-a"),
            Some(&c1),
            429,
            "rate limit",
        );
        store
            .create_combo(
                &openproxy_db::sqlite_store::new_uuid_v4(),
                "lock-combo",
                None,
                &json!(["openai/gpt-a", "deepseek/deepseek-chat"]),
                &openproxy_db::sqlite_store::now_iso_ms(),
            )
            .unwrap();
        let target = resolve_chat_target(&store, "lock-combo").unwrap();
        assert_eq!(target.provider, "deepseek");
        assert_eq!(target.api_key, "key-two");
    }

    // ---- in-request account rotation ----

    /// Loopback mock upstream answering per Bearer key:
    /// `key -> (status, content_type, body)`. Records keys seen.
    fn rotation_mock(
        responses: Vec<(&'static str, u16, &'static str, String)>,
    ) -> (u16, Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_thread = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut raw: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let (head, body_len) = loop {
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some(hend) = text.find("\r\n\r\n") {
                        let len = text[..hend]
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if raw.len() >= hend + 4 + len {
                            break (text[..hend].to_string(), len);
                        }
                    }
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break (String::new(), 0),
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                };
                let _ = body_len;
                let key = head
                    .lines()
                    .find_map(|l| {
                        let (name, value) = l.split_once(':')?;
                        name.eq_ignore_ascii_case("authorization")
                            .then(|| value.trim().trim_start_matches("Bearer ").to_string())
                    })
                    .unwrap_or_default();
                seen_thread.lock().unwrap().push(key.clone());
                let (status, content_type, payload) = responses
                    .iter()
                    .find(|(k, _, _, _)| *k == key)
                    .map(|(_, s, c, b)| (*s, *c, b.clone()))
                    .unwrap_or((500, "application/json", "{\"error\":\"no mock\"}".into()));
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (port, seen)
    }

    fn rotation_state(tag: &str, port: u16, keys: &[&str]) -> AppState {
        let (_db, store) = lock_test_store(tag);
        for (i, key) in keys.iter().enumerate() {
            store
                .create_provider_connection(&json!({
                    "provider": "openai-compatible-rotation",
                    "authType": "apikey",
                    "name": format!("acct-{i}"),
                    "apiKey": key,
                    "isActive": true,
                    "priority": i + 1,
                    "providerSpecificData": {
                        "baseUrl": format!("http://127.0.0.1:{port}/v1"),
                        "apiType": "chat",
                    },
                }))
                .unwrap();
        }
        AppState {
            store: Arc::new(store),
            data_dir: None,
        }
    }

    fn rotation_ok_body(content: &str) -> String {
        json!({
            "id": "chatcmpl-rot", "object": "chat.completion", "model": "gpt-test",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": content},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
        })
        .to_string()
    }

    async fn rotation_chat(state: AppState, stream: bool) -> (StatusCode, String, HeaderMap) {
        let resp = v1_post_chat(
            axum::extract::State(state),
            HeaderMap::new(),
            axum::http::Uri::from_static("/v1/chat/completions"),
            Json(json!({
                "model": "openai-compatible-rotation/gpt-test",
                "stream": stream,
                "messages": [{"role": "user", "content": "hi"}],
            })),
        )
        .await;
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            String::from_utf8_lossy(&bytes).into_owned(),
            headers,
        )
    }

    #[tokio::test]
    async fn rotation_first_account_429_second_succeeds() {
        let (port, seen) = rotation_mock(vec![
            (
                "key-one",
                429,
                "application/json",
                json!({"error": {"message": "rate limit exceeded"}}).to_string(),
            ),
            (
                "key-two",
                200,
                "application/json",
                rotation_ok_body("from second"),
            ),
        ]);
        let state = rotation_state("rot-429", port, &["key-one", "key-two"]);
        let (status, text, _) = rotation_chat(state.clone(), false).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(text.contains("from second"), "{text}");
        assert_eq!(
            seen.lock().unwrap().clone(),
            vec!["key-one".to_string(), "key-two".to_string()]
        );
        // First account marked unavailable for this model.
        let conns = state
            .store
            .get_connections_by_provider("openai-compatible-rotation")
            .unwrap();
        let first = conns.iter().find(|c| c["apiKey"] == "key-one").unwrap();
        assert_eq!(first["testStatus"], "unavailable");
        assert_eq!(
            state
                .store
                .account_locks_for(first["id"].as_str().unwrap())
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn rotation_first_account_401_second_succeeds_streaming() {
        // Streaming: rotation happens on the error status before
        // any SSE byte is committed; second account streams.
        let sse = "data: {\"id\":\"chatcmpl-rot\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"streamed second\"},\"finish_reason\":null}]}\n\ndata: [DONE]\n\n";
        let (port, seen) = rotation_mock(vec![
            (
                "key-one",
                401,
                "application/json",
                json!({"error": {"message": "invalid api key"}}).to_string(),
            ),
            ("key-two", 200, "text/event-stream", sse.to_string()),
        ]);
        let state = rotation_state("rot-401-stream", port, &["key-one", "key-two"]);
        let (status, text, _) = rotation_chat(state, true).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(text.contains("streamed second"), "{text}");
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn rotation_all_fail_all_locked_503() {
        let (port, seen) = rotation_mock(vec![
            (
                "key-one",
                429,
                "application/json",
                json!({"error": {"message": "rate limit one"}}).to_string(),
            ),
            (
                "key-two",
                401,
                "application/json",
                json!({"error": {"message": "bad key two"}}).to_string(),
            ),
        ]);
        let state = rotation_state("rot-all-fail", port, &["key-one", "key-two"]);
        let (status, text, headers) = rotation_chat(state, false).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
        assert!(headers.get("retry-after").is_some(), "{headers:?}");
        let v: Value = serde_json::from_str(&text).unwrap();
        let msg = v["error"]["message"].as_str().unwrap();
        assert!(
            msg.starts_with("[openai-compatible-rotation/gpt-test] "),
            "{msg}"
        );
        assert!(msg.contains("bad key two"), "{msg}");
        assert!(msg.contains("(reset after "), "{msg}");
        // Each account tried exactly once (bounded, exclude-tried).
        assert_eq!(
            seen.lock().unwrap().clone(),
            vec!["key-one".to_string(), "key-two".to_string()]
        );
    }

    #[tokio::test]
    async fn rotation_non_fallback_400_no_rotation() {
        let (port, seen) = rotation_mock(vec![
            (
                "key-one",
                400,
                "application/json",
                json!({"error": {"message": "bad request shape"}}).to_string(),
            ),
            (
                "key-two",
                200,
                "application/json",
                rotation_ok_body("unreached"),
            ),
        ]);
        let state = rotation_state("rot-400", port, &["key-one", "key-two"]);
        let (status, text, _) = rotation_chat(state.clone(), false).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(text.contains("bad request shape"), "{text}");
        assert_eq!(seen.lock().unwrap().clone(), vec!["key-one".to_string()]);
        // Request-scoped failure does not lock the account.
        let conns = state
            .store
            .get_connections_by_provider("openai-compatible-rotation")
            .unwrap();
        let first = conns.iter().find(|c| c["apiKey"] == "key-one").unwrap();
        assert!(state
            .store
            .account_locks_for(first["id"].as_str().unwrap())
            .unwrap()
            .is_empty());
    }

    // ---- round 22 load/soak: concurrent chat, rotation, streaming ----
    use std::time::Duration;

    struct LoadMock {
        port: u16,
        seen: Arc<std::sync::Mutex<Vec<String>>>,
        max_inflight: Arc<std::sync::atomic::AtomicUsize>,
        bytes_written: Arc<std::sync::atomic::AtomicUsize>,
        writers_done: Arc<std::sync::atomic::AtomicUsize>,
    }

    /// Thread-per-connection mock upstream (the sequential
    /// `rotation_mock` would serialize concurrent requests in its
    /// accept loop and mask server-side serialization). Answers
    /// per Bearer key after `delay`; a request whose body contains
    /// `other-probe` always gets a small 200 (liveness probe while
    /// a big stream is paused/aborted). Payloads are written in
    /// 64 KiB chunks with progress counters so backpressure and
    /// disconnect behaviour are observable.
    fn load_mock(
        responses: Vec<(&'static str, u16, &'static str, String)>,
        delay: Duration,
    ) -> LoadMock {
        use std::io::{Read as _, Write as _};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let inflight = Arc::new(AtomicUsize::new(0));
        let max_inflight = Arc::new(AtomicUsize::new(0));
        let bytes_written = Arc::new(AtomicUsize::new(0));
        let writers_done = Arc::new(AtomicUsize::new(0));
        let responses = Arc::new(responses);
        let (seen_t, inflight_t, max_t, bytes_t, done_t) = (
            seen.clone(),
            inflight.clone(),
            max_inflight.clone(),
            bytes_written.clone(),
            writers_done.clone(),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let (seen, inflight, max_inflight, bytes_written, writers_done, responses) = (
                    seen_t.clone(),
                    inflight_t.clone(),
                    max_t.clone(),
                    bytes_t.clone(),
                    done_t.clone(),
                    responses.clone(),
                );
                std::thread::spawn(move || {
                    let mut raw: Vec<u8> = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let (head, body) = loop {
                        let text = String::from_utf8_lossy(&raw).into_owned();
                        if let Some(hend) = text.find("\r\n\r\n") {
                            let len = text[..hend]
                                .lines()
                                .find_map(|l| {
                                    l.to_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if raw.len() >= hend + 4 + len {
                                break (
                                    text[..hend].to_string(),
                                    text[hend + 4..hend + 4 + len].to_string(),
                                );
                            }
                        }
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => break (String::new(), String::new()),
                            Ok(n) => raw.extend_from_slice(&chunk[..n]),
                        }
                    };
                    let key = head
                        .lines()
                        .find_map(|l| {
                            let (name, value) = l.split_once(':')?;
                            name.eq_ignore_ascii_case("authorization")
                                .then(|| value.trim().trim_start_matches("Bearer ").to_string())
                        })
                        .unwrap_or_default();
                    seen.lock().unwrap().push(key.clone());
                    let now = inflight.fetch_add(1, Ordering::SeqCst) + 1;
                    max_inflight.fetch_max(now, Ordering::SeqCst);
                    if !delay.is_zero() {
                        std::thread::sleep(delay);
                    }
                    let (status, content_type, payload) = if body.contains("other-probe") {
                        (200, "application/json", rotation_ok_body("other ok"))
                    } else {
                        responses
                            .iter()
                            .find(|(k, _, _, _)| *k == key)
                            .map(|(_, s, c, b)| (*s, *c, b.clone()))
                            .unwrap_or((500, "application/json", "{\"error\":\"no mock\"}".into()))
                    };
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let mut ok = stream.write_all(head.as_bytes()).is_ok();
                    if ok {
                        for part in payload.as_bytes().chunks(64 * 1024) {
                            match stream.write_all(part) {
                                Ok(()) => {
                                    bytes_written.fetch_add(part.len(), Ordering::SeqCst);
                                }
                                Err(_) => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                    }
                    let _ = ok;
                    inflight.fetch_sub(1, Ordering::SeqCst);
                    writers_done.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        LoadMock {
            port,
            seen,
            max_inflight,
            bytes_written,
            writers_done,
        }
    }

    async fn rotation_chat_response(state: AppState, stream: bool, msg: &str) -> Response {
        v1_post_chat(
            axum::extract::State(state),
            HeaderMap::new(),
            axum::http::Uri::from_static("/v1/chat/completions"),
            Json(json!({
                "model": "openai-compatible-rotation/gpt-test",
                "stream": stream,
                "messages": [{"role": "user", "content": msg}],
            })),
        )
        .await
    }

    /// ~16 MiB SSE payload: far beyond socket/channel buffers, so
    /// a paused or disconnected client is observable upstream.
    fn big_sse_payload() -> String {
        let frame = format!(
            "data: {{\"id\":\"chatcmpl-big\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{}\"}},\"finish_reason\":null}}]}}\n\n",
            "y".repeat(4096)
        );
        let mut payload = frame.repeat(4096);
        payload.push_str("data: [DONE]\n\n");
        payload
    }

    #[tokio::test]
    async fn concurrent_chat_all_succeed_in_parallel() {
        use std::sync::atomic::Ordering;
        // 48 concurrent chats, 150 ms upstream delay each: a
        // serialized path (store lock held across upstream, single
        // pooled connection, ...) would take >= 7.2 s and show
        // upstream in-flight == 1.
        let mock = load_mock(
            vec![(
                "key-one",
                200,
                "application/json",
                rotation_ok_body("concurrent ok"),
            )],
            Duration::from_millis(150),
        );
        let state = rotation_state("load-concurrent", mock.port, &["key-one"]);
        let started = std::time::Instant::now();
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..48 {
            let state = state.clone();
            set.spawn(async move {
                let t = std::time::Instant::now();
                let (status, text, _) = rotation_chat(state, false).await;
                (status, text, t.elapsed())
            });
        }
        let mut latencies = Vec::new();
        tokio::time::timeout(Duration::from_secs(20), async {
            while let Some(joined) = set.join_next().await {
                let (status, text, latency) = joined.expect("chat task panicked");
                assert_eq!(status, StatusCode::OK, "{text}");
                assert!(text.contains("concurrent ok"), "{text}");
                latencies.push(latency);
            }
        })
        .await
        .expect("concurrent chat deadlocked/timed out");
        let elapsed = started.elapsed();
        latencies.sort();
        eprintln!(
            "load: 48 concurrent chat (150ms upstream) in {elapsed:?} = {:.0} req/s, \
             p50 {:?} p95 {:?}, upstream max in-flight {}",
            48.0 / elapsed.as_secs_f64(),
            latencies[latencies.len() / 2],
            latencies[latencies.len() * 95 / 100],
            mock.max_inflight.load(Ordering::SeqCst)
        );
        assert_eq!(mock.seen.lock().unwrap().len(), 48);
        assert!(
            mock.max_inflight.load(Ordering::SeqCst) >= 8,
            "upstream requests were serialized: max in-flight {}",
            mock.max_inflight.load(Ordering::SeqCst)
        );
        assert!(
            elapsed < Duration::from_secs(4),
            "concurrent chat looks serialized: {elapsed:?}"
        );
        // No usage write lost under concurrency (kv rows; the
        // compat mirror may add history rows on top).
        let usage_rows = state.store.kv_get_all("usageDetails").unwrap().len();
        eprintln!("load: usageDetails rows after 48 concurrent chats: {usage_rows}");
        assert!(usage_rows >= 48, "usage rows lost: {usage_rows} < 48");
    }

    #[tokio::test]
    async fn concurrent_rotation_first_account_429_all_land_on_second() {
        // 32 concurrent chats race the first account's 429: some
        // select it before the lock lands and rotate in-request,
        // the rest select the second account directly. Every
        // request must succeed on the second account, the first
        // must end with exactly one lock row, and a later request
        // must not touch the locked account again.
        let mock = load_mock(
            vec![
                (
                    "key-one",
                    429,
                    "application/json",
                    json!({"error": {"message": "rate limit exceeded"}}).to_string(),
                ),
                (
                    "key-two",
                    200,
                    "application/json",
                    rotation_ok_body("from second"),
                ),
            ],
            Duration::from_millis(50),
        );
        let state = rotation_state("load-rotation", mock.port, &["key-one", "key-two"]);
        let started = std::time::Instant::now();
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..32 {
            let state = state.clone();
            set.spawn(async move { rotation_chat(state, false).await });
        }
        tokio::time::timeout(Duration::from_secs(20), async {
            while let Some(joined) = set.join_next().await {
                let (status, text, _) = joined.expect("chat task panicked");
                assert_eq!(status, StatusCode::OK, "{text}");
                assert!(text.contains("from second"), "{text}");
            }
        })
        .await
        .expect("concurrent rotation deadlocked/timed out");
        let seen = mock.seen.lock().unwrap().clone();
        let first_hits = seen.iter().filter(|k| *k == "key-one").count();
        let second_hits = seen.iter().filter(|k| *k == "key-two").count();
        eprintln!(
            "load: 32 concurrent rotation in {:?}: key-one hits {first_hits}, key-two hits {second_hits}",
            started.elapsed()
        );
        assert_eq!(second_hits, 32, "every request lands on second: {seen:?}");
        assert!(
            (1..=32).contains(&first_hits),
            "first account hit count out of race bounds: {first_hits}"
        );
        let conns = state
            .store
            .get_connections_by_provider("openai-compatible-rotation")
            .unwrap();
        let first = conns.iter().find(|c| c["apiKey"] == "key-one").unwrap();
        assert_eq!(first["testStatus"], "unavailable");
        assert_eq!(
            state
                .store
                .account_locks_for(first["id"].as_str().unwrap())
                .unwrap()
                .len(),
            1,
            "concurrent failure marks must converge on one lock row"
        );
        // Locked account is skipped afterwards.
        let (status, text, _) = rotation_chat(state, false).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let seen_after = mock.seen.lock().unwrap().clone();
        assert_eq!(
            seen_after.iter().filter(|k| *k == "key-one").count(),
            first_hits,
            "locked account retried after concurrent rotation"
        );
    }

    #[tokio::test]
    async fn streaming_slow_client_backpressures_upstream_and_drains_intact() {
        use futures_util::stream::StreamExt as _;
        use std::sync::atomic::Ordering;
        // Client does not poll the response body: the upstream
        // writer must stall well short of the ~16 MiB payload
        // (no unbounded in-process buffering of the stream), an
        // unrelated chat must still complete, and a slow drain
        // afterwards must deliver the exact payload.
        let payload = big_sse_payload();
        let payload_len = payload.len();
        let mock = load_mock(
            vec![("key-one", 200, "text/event-stream", payload)],
            Duration::ZERO,
        );
        let state = rotation_state("load-stream-slow", mock.port, &["key-one"]);
        let resp = rotation_chat_response(state.clone(), true, "hi").await;
        assert_eq!(resp.status(), StatusCode::OK);
        tokio::time::sleep(Duration::from_millis(700)).await;
        let written_paused = mock.bytes_written.load(Ordering::SeqCst);
        eprintln!(
            "load: paused stream client, upstream wrote {written_paused}/{payload_len} bytes, writers_done {}",
            mock.writers_done.load(Ordering::SeqCst)
        );
        assert!(
            written_paused < payload_len / 2,
            "upstream fully drained into the server for a paused client: \
             {written_paused}/{payload_len} bytes (unbounded buffering?)"
        );
        assert_eq!(
            mock.writers_done.load(Ordering::SeqCst),
            0,
            "upstream writer finished while client paused"
        );
        // Unrelated chat unaffected by the stalled stream.
        let probe = tokio::time::timeout(
            Duration::from_secs(5),
            rotation_chat_response(state, false, "other-probe"),
        )
        .await
        .expect("unrelated chat blocked by stalled stream");
        assert_eq!(probe.status(), StatusCode::OK);
        let probe_bytes = axum::body::to_bytes(probe.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(
            String::from_utf8_lossy(&probe_bytes).contains("other ok"),
            "{}",
            String::from_utf8_lossy(&probe_bytes)
        );
        // Slow drain: exact payload, [DONE] tail.
        let mut stream = resp.into_body().into_data_stream();
        let mut received = 0usize;
        let mut tail: Vec<u8> = Vec::new();
        tokio::time::timeout(Duration::from_secs(20), async {
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.expect("stream chunk error");
                received += chunk.len();
                tail.extend_from_slice(&chunk);
                if tail.len() > 64 {
                    tail.drain(..tail.len() - 64);
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("slow drain deadlocked/timed out");
        assert_eq!(received, payload_len);
        assert!(
            String::from_utf8_lossy(&tail).contains("[DONE]"),
            "stream tail missing [DONE]: {}",
            String::from_utf8_lossy(&tail)
        );
    }

    #[tokio::test]
    async fn streaming_client_disconnect_stops_upstream_writer() {
        use futures_util::stream::StreamExt as _;
        use std::sync::atomic::Ordering;
        // Dropping the response body mid-stream must propagate to
        // the upstream connection (writer errors/stops, no leaked
        // task draining 16 MiB into the void), and the server
        // stays responsive.
        let payload = big_sse_payload();
        let payload_len = payload.len();
        let mock = load_mock(
            vec![("key-one", 200, "text/event-stream", payload)],
            Duration::ZERO,
        );
        let state = rotation_state("load-stream-drop", mock.port, &["key-one"]);
        let resp = rotation_chat_response(state.clone(), true, "hi").await;
        assert_eq!(resp.status(), StatusCode::OK);
        let mut stream = resp.into_body().into_data_stream();
        let first = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("first stream chunk timed out")
            .expect("stream ended before first chunk")
            .expect("first chunk error");
        assert!(!first.is_empty());
        drop(stream);
        // Upstream writer must observe the disconnect promptly.
        let mut stopped = false;
        for _ in 0..100 {
            if mock.writers_done.load(Ordering::SeqCst) >= 1 {
                stopped = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        eprintln!(
            "load: disconnect after first chunk, upstream wrote {}/{payload_len} bytes, writers_done {}",
            mock.bytes_written.load(Ordering::SeqCst),
            mock.writers_done.load(Ordering::SeqCst)
        );
        assert!(stopped, "upstream writer leaked after client disconnect");
        assert!(
            mock.bytes_written.load(Ordering::SeqCst) < payload_len,
            "upstream wrote the whole payload after disconnect"
        );
        let resp = rotation_chat_response(state, false, "other-probe").await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(
            String::from_utf8_lossy(&bytes).contains("other ok"),
            "{}",
            String::from_utf8_lossy(&bytes)
        );
    }

    #[test]
    fn browser_pool_singleton_and_unavailable_honesty() {
        // Singleton: same Arc every call, no spawn on access.
        assert!(Arc::ptr_eq(&browser_pool(), &browser_pool()));
        let stats = browser_pool_stats_json();
        for key in [
            "total",
            "idle",
            "launched",
            "reused",
            "evicted",
            "maxSessions",
        ] {
            assert!(stats.get(key).is_some(), "stats missing {key}: {stats}");
        }
        // Env pointing at a nonexistent binary is authoritative:
        // config carries it and a fresh pool honestly reports
        // Unavailable instead of fabricating a session.
        unsafe {
            std::env::set_var("OPENPROXY_BROWSER_BIN", "/nonexistent/openproxy-chrome-xyz");
        }
        let config = browser_pool_config_from_env();
        unsafe {
            std::env::remove_var("OPENPROXY_BROWSER_BIN");
        }
        assert_eq!(
            config.browser_bin.as_deref(),
            Some(std::path::Path::new("/nonexistent/openproxy-chrome-xyz"))
        );
        let pool = openproxy_providers::browser_pool::CdpBrowserPool::new_cdp(config);
        let err = match pool.acquire(&openproxy_providers::browser_pool::browser_pool_key(
            "grok-web", "acct-1",
        )) {
            Ok(_) => panic!("unavailable"),
            Err(e) => e,
        };
        assert!(err.is_unavailable(), "{err}");
        assert_eq!(pool.stats().total, 0);
    }

    #[test]
    fn live_catalog_merge_flattens_ids_caps_kinds() {
        use openproxy_providers::live_models::{LiveCatalog, LiveModel, LiveModelCaps};
        let live_model = |id: &str| LiveModel {
            id: id.into(),
            name: id.into(),
            kind: None,
            capabilities: None,
            context_length: None,
            max_output_tokens: None,
            raw: json!({}),
        };
        let mut m1 = live_model("live-1");
        m1.kind = Some("llm".into());
        m1.capabilities = Some(LiveModelCaps {
            reasoning: Some(true),
            ..Default::default()
        });
        let m2 = live_model("live-1");
        let m3 = live_model("  ");
        let catalog = LiveCatalog {
            provider: "kimchi".into(),
            models: vec![m1, m2, m3],
            fetched_at_ms: 0,
            stale: false,
        };
        let merge = merge_live_catalog(&catalog);
        assert_eq!(merge.model_ids, vec!["live-1".to_string()]);
        assert_eq!(
            merge.kind_by_id.get("live-1").map(String::as_str),
            Some("llm")
        );
        assert_eq!(merge.caps_by_id["live-1"]["reasoning"], json!(true));
    }

    #[tokio::test]
    async fn live_models_wired_into_v1_models_with_enabled_gate() {
        use std::io::{Read as _, Write as _};
        // Loopback mock for the kimchi live catalog.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_thread = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                hits_thread.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = r#"{"models":[{"id":"live-kimchi-1","reasoning":true,"input_modalities":["text"],"limits":{"context_window":123456,"max_output_tokens":4096}}]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        unsafe {
            std::env::set_var("OPENPROXY_LIVE_MODELS_BASE_URL", format!("http://{addr}"));
        }
        // No enabledModels: live catalog replaces static base ids,
        // caps flow into the entry.
        let (_db, store) = lock_test_store("live");
        lock_test_conn(&store, "kimchi", "live", "kimchi-key");
        let state = AppState {
            store: Arc::new(store),
            data_dir: None,
        };
        let (data, _, _, _) = build_v1_llm_models(&state, false).await;
        let entry = data
            .iter()
            .find(|e| {
                e.get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.ends_with("/live-kimchi-1"))
            })
            .expect("live model in /v1/models list");
        assert_eq!(entry["capabilities"]["reasoning"], json!(true));
        assert_eq!(entry["context_length"], json!(123456));
        let hits_after_live = hits.load(std::sync::atomic::Ordering::SeqCst);
        assert!(hits_after_live >= 1);
        // Explicit enabledModels: live resolver must not run
        // (different token, so a cache hit cannot mask a fetch).
        let (_db2, store2) = lock_test_store("live-gate");
        let conn = lock_test_conn(&store2, "kimchi", "gated", "other-key");
        store2
            .update_provider_connection(
                conn["id"].as_str().unwrap(),
                &json!({"providerSpecificData": {"enabledModels": ["explicit-1"]}}),
            )
            .unwrap();
        let state2 = AppState {
            store: Arc::new(store2),
            data_dir: None,
        };
        let (data2, _, _, _) = build_v1_llm_models(&state2, false).await;
        unsafe {
            std::env::remove_var("OPENPROXY_LIVE_MODELS_BASE_URL");
        }
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            hits_after_live,
            "enabledModels gate must skip live fetch"
        );
        assert!(data2.iter().any(|e| {
            e.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.ends_with("/explicit-1"))
        }));
        assert!(!data2.iter().any(|e| {
            e.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.ends_with("/live-kimchi-1"))
        }));
    }

    /// Repeatable local benchmark: `cargo test --release
    /// -p openproxy-server bench_v1_models -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "benchmark; run explicitly in release mode"]
    async fn bench_v1_models_build() {
        let (_db, store) = lock_test_store("bench-models");
        let state = AppState {
            store: Arc::new(store),
            data_dir: None,
        };
        let (data, _, _, _) = build_v1_llm_models(&state, false).await;
        eprintln!("bench: {} models", data.len());
        let n = 20;
        let t = std::time::Instant::now();
        let mut total = 0usize;
        for _ in 0..n {
            let (d, _, _, _) = build_v1_llm_models(&state, false).await;
            total += d.len();
        }
        eprintln!(
            "bench: build_v1_llm_models {:.2} ms/call (n={n}, total={total})",
            t.elapsed().as_secs_f64() * 1000.0 / n as f64
        );
        let t = std::time::Instant::now();
        let mut bytes = 0usize;
        for _ in 0..n {
            bytes += serde_json::to_vec(&*data).unwrap().len();
        }
        eprintln!(
            "bench: serialize {:.2} ms/call ({} bytes)",
            t.elapsed().as_secs_f64() * 1000.0 / n as f64,
            bytes / n
        );
        let snapshot = v1_models_cache::ModelsSnapshot::read(&state.store);
        let t = std::time::Instant::now();
        for _ in 0..n {
            let (d, _, _, _) = build_v1_llm_models_uncached(&snapshot, false).await;
            total += d.len();
        }
        eprintln!(
            "bench: uncached rebuild (warm memos) {:.2} ms/call (total={total})",
            t.elapsed().as_secs_f64() * 1000.0 / n as f64
        );
        let rows = openproxy_http_api::catalog::ai_models();
        let t = std::time::Instant::now();
        for _ in 0..n {
            std::hint::black_box(openproxy_http_api::catalog::ai_models());
        }
        eprintln!(
            "bench: ai_models ({} rows) {:.2} ms/call",
            rows.len(),
            t.elapsed().as_secs_f64() * 1000.0 / n as f64
        );
        let t = std::time::Instant::now();
        for _ in 0..n {
            for r in &rows {
                std::hint::black_box(models_routes::full_capabilities(
                    r.get("provider").and_then(Value::as_str),
                    r.get("model").and_then(Value::as_str).unwrap_or_default(),
                ));
            }
        }
        eprintln!(
            "bench: full_capabilities x{} {:.2} ms/pass",
            rows.len(),
            t.elapsed().as_secs_f64() * 1000.0 / n as f64
        );
        let t = std::time::Instant::now();
        for _ in 0..n {
            for r in &rows {
                std::hint::black_box(v1_models_subroutes::registry_first_kind(
                    r.get("provider")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    r.get("model").and_then(Value::as_str).unwrap_or_default(),
                ));
            }
        }
        eprintln!(
            "bench: registry_first_kind x{} {:.2} ms/pass",
            rows.len(),
            t.elapsed().as_secs_f64() * 1000.0 / n as f64
        );
        let t = std::time::Instant::now();
        for _ in 0..n {
            std::hint::black_box(data.clone());
        }
        eprintln!(
            "bench: clone data {:.2} ms/call",
            t.elapsed().as_secs_f64() * 1000.0 / n as f64
        );
        let t = std::time::Instant::now();
        for _ in 0..n {
            for r in &rows {
                let provider = r
                    .get("provider")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let model = r.get("model").and_then(Value::as_str).unwrap_or_default();
                let caps = models_routes::full_capabilities(Some(provider), model);
                let _ = std::hint::black_box(openproxy_core::thinking_levels::get_thinking_levels(
                    &json!(provider),
                    &json!(model),
                    &caps,
                ));
            }
        }
        eprintln!(
            "bench: full_capabilities+thinking_levels x{} {:.2} ms/pass",
            rows.len(),
            t.elapsed().as_secs_f64() * 1000.0 / n as f64
        );
        let t = std::time::Instant::now();
        for _ in 0..n {
            for r in &rows {
                let _ = std::hint::black_box(openproxy_core::constants::resolve_provider_id_value(
                    json!(r
                        .get("provider")
                        .and_then(Value::as_str)
                        .unwrap_or_default()),
                ));
            }
        }
        eprintln!(
            "bench: resolve_provider_id x{} {:.2} ms/pass",
            rows.len(),
            t.elapsed().as_secs_f64() * 1000.0 / n as f64
        );
    }
}
