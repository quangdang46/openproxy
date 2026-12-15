//! Misc/simple endpoints with stats aggregation from persisted usage rows.
//!
//! Stats endpoints (`/api/cache/stats`, `/api/compression/stats`,
//! `/api/usage/daily`) aggregate request-detail rows persisted in kv scope
//! `usageDetails` (written by `/v1` handlers) — same source as
//! `/api/usage/stats`. Version update check/apply and shutdown
//! follow the oracle gates (`version/*`, `shutdown/route.js`);
//! the updater itself is in-process Rust;
//! `OPENPROXY_*_DRY_RUN=1` exercises them in
//! tests without exiting or spawning.

use openproxy_core::upstream_body::{
    read_body_capped, read_json_capped, MAX_UPSTREAM_BODY_BYTES, MAX_UPSTREAM_DOWNLOAD_BYTES,
};
use std::collections::HashMap;

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};

use crate::{usage_routes, AppState};

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

fn parse_period(query: &HashMap<String, String>, default: &str) -> Result<String, Response> {
    let period = query
        .get("period")
        .map(String::as_str)
        .unwrap_or(default)
        .to_string();
    const VALID: [&str; 6] = ["today", "24h", "7d", "30d", "60d", "all"];
    if VALID.contains(&period.as_str()) {
        Ok(period)
    } else {
        Err(err(
            StatusCode::BAD_REQUEST,
            "Invalid period. Use one of: today, 24h, 7d, 30d, 60d, all",
        ))
    }
}

fn period_cutoff(period: &str, now_ms: i64) -> Option<i64> {
    let day_ms = 86_400_000_i64;
    match period {
        "today" => Some(now_ms - now_ms.rem_euclid(day_ms)),
        "24h" => Some(now_ms - day_ms),
        "7d" => Some(now_ms - 7 * day_ms),
        "30d" => Some(now_ms - 30 * day_ms),
        "60d" => Some(now_ms - 60 * day_ms),
        _ => None, // "all"
    }
}

fn load_rows_filtered(state: &AppState, period: &str) -> Result<Vec<Value>, Response> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let rows = usage_routes::load_usage_rows_pub(state).map_err(|_| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch usage stats",
        )
    })?;
    let cutoff = period_cutoff(period, now_ms);
    let filtered: Vec<Value> = rows
        .into_iter()
        .map(|(_, v)| v)
        .filter(|d| match cutoff {
            None => true,
            Some(c) => usage_routes::detail_timestamp_ms_pub(d) >= c,
        })
        .collect();
    Ok(filtered)
}

/// GET /api/cache/stats — response-cache counters derived honestly from
/// persisted usage rows: a request with cachedTokens > 0 counts as a hit;
/// entries = distinct (provider,model) pairs with >0 cached tokens.
/// There is no live response-cache store in the Rust server (no hits/misses
/// counters exist to fake), so counts are derived from the recorded rows
/// and are zero when no rows exist.
pub async fn cache_stats_get(State(state): State<AppState>) -> Response {
    let rows = match usage_routes::load_usage_rows_pub(&state) {
        Ok(r) => r.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch cache stats",
            );
        }
    };
    let mut hits: i64 = 0;
    let mut entries_set = std::collections::HashSet::new();
    for d in &rows {
        let cached = d.get("cachedTokens").and_then(Value::as_f64).unwrap_or(0.0);
        if cached > 0.0 {
            hits += 1;
            let p = d.get("provider").and_then(Value::as_str).unwrap_or("");
            let m = d.get("model").and_then(Value::as_str).unwrap_or("");
            entries_set.insert((p.to_string(), m.to_string()));
        }
    }
    let misses = (rows.len() as i64 - hits).max(0);
    let total = hits + misses;
    let hit_rate = if total > 0 {
        hits as f64 / total as f64
    } else {
        0.0
    };
    Json(json!({
        "hits": hits,
        "misses": misses,
        "sets": hits,
        "entries": entries_set.len(),
        "hit_rate": hit_rate,
    }))
    .into_response()
}

/// GET /api/compression/stats?period=... — mirrors OpenProxy reference shape
/// (`reference/openproxy/src/server/api/usage.rs:compression_stats`) but
/// aggregates from `usageDetails` rows (Rust server has no `usageHistory`
/// table / bytesSaved column). `tokensSaved` is derived from cached tokens
/// (the only savings signal recorded); `imagePrompts`/`fallbacks` stay 0
/// because those are not recorded — honest zero, not faked.
pub async fn compression_stats_get(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let period = match parse_period(&query, "today") {
        Ok(p) => p,
        Err(r) => return r,
    };
    let rows = match load_rows_filtered(&state, &period) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let mut prompt: i64 = 0;
    let mut completion: i64 = 0;
    let mut cached: i64 = 0;
    for d in &rows {
        prompt += d.get("promptTokens").and_then(Value::as_f64).unwrap_or(0.0) as i64;
        completion += d
            .get("completionTokens")
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as i64;
        cached += d.get("cachedTokens").and_then(Value::as_f64).unwrap_or(0.0) as i64;
    }
    let total = rows.len() as i64;
    let before = prompt + completion + cached;
    let avg_savings_pct = if before > 0 {
        cached as f64 / before as f64 * 100.0
    } else {
        0.0
    };
    // Receipt-level metrics from the recorded rows themselves: each
    // usage row is one receipt; duration averages the rows that carry
    // a recorded duration (`durationMs`/`latencyMs`) and stays an
    // honest 0 when none do (the v1 recorder does not stamp one yet).
    let mut duration_sum = 0.0_f64;
    let mut duration_count = 0_i64;
    for d in &rows {
        if let Some(ms) = d
            .get("durationMs")
            .or_else(|| d.get("latencyMs"))
            .and_then(Value::as_f64)
            .filter(|v| *v > 0.0)
        {
            duration_sum += ms;
            duration_count += 1;
        }
    }
    let avg_duration_ms = if duration_count > 0 {
        duration_sum / duration_count as f64
    } else {
        0.0
    };
    Json(json!({
        "totalRequests": total,
        "tokensSaved": cached,
        "avgSavingsPct": avg_savings_pct,
        "avgDurationMs": avg_duration_ms,
        "receipts": total,
        "fallbacks": 0,
        "imagePrompts": 0,
        "realUsage": {
            "promptTokens": prompt,
            "completionTokens": completion,
            "totalTokens": prompt + completion,
            "cacheTokens": cached,
            "sources": {
                "provider": total,
                "stream": 0
            }
        },
        "modeBreakdown": [
            {
                "mode": "Standard",
                "requests": total,
                "tokensSaved": cached
            }
        ]
    }))
    .into_response()
}

/// GET /api/usage/daily — compat for JS usageDaily shape (object by dateKey).
/// Oracle source: usageDaily SQL rows in js/9router/src/lib/db/repos/usageRepo.js.
/// Prefer persisted compat table; fall back to aggregating usageDetails rows.
pub async fn usage_daily_get(State(state): State<AppState>) -> Response {
    if let Ok(rows) = state.store.list_usage_daily() {
        if !rows.is_empty() {
            let mut out = serde_json::Map::new();
            for (k, v) in rows {
                out.insert(k, v);
            }
            return Json(Value::Object(out)).into_response();
        }
    }
    let rows = match usage_routes::load_usage_rows_pub(&state) {
        Ok(r) => r.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch usage stats",
            );
        }
    };
    use std::collections::BTreeMap;
    let mut by_day: BTreeMap<String, Value> = BTreeMap::new();
    for d in &rows {
        let ts = usage_routes::detail_timestamp_ms_pub(d);
        if ts <= 0 {
            continue;
        }
        let (y, m, dd) = usage_routes::civil_from_days_pub(ts.div_euclid(86_400_000));
        let date = format!("{y:04}-{m:02}-{dd:02}");
        let day = by_day.entry(date).or_insert_with(|| json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0,"byProvider":{},"byModel":{},"byAccount":{},"byApiKey":{},"byEndpoint":{}}));
        if let Some(obj) = day.as_object_mut() {
            let prompt = d.get("promptTokens").and_then(Value::as_f64).unwrap_or(0.0);
            let completion = d
                .get("completionTokens")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let cached = d.get("cachedTokens").and_then(Value::as_f64).unwrap_or(0.0);
            let cost = d.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
            let req = obj.get("requests").and_then(Value::as_f64).unwrap_or(0.0) + 1.0;
            obj.insert("requests".into(), json!(req as i64));
            for (k, delta) in [
                ("promptTokens", prompt),
                ("completionTokens", completion),
                ("cachedTokens", cached),
                ("cost", cost),
            ] {
                let cur = obj.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                obj.insert(k.into(), json!(cur + delta));
            }
            let provider = d
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !provider.is_empty() {
                let byp = obj.entry("byProvider").or_insert_with(|| json!({}));
                if let Some(m) = byp.as_object_mut() {
                    let e=m.entry(provider.clone()).or_insert_with(|| json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0}));
                    if let Some(eo) = e.as_object_mut() {
                        let r = eo.get("requests").and_then(Value::as_f64).unwrap_or(0.0) + 1.0;
                        eo.insert("requests".into(), json!(r as i64));
                        for (k, delta) in [
                            ("promptTokens", prompt),
                            ("completionTokens", completion),
                            ("cachedTokens", cached),
                            ("cost", cost),
                        ] {
                            let cur = eo.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                            eo.insert(k.into(), json!(cur + delta));
                        }
                    }
                }
            }
        }
    }
    let mut out = serde_json::Map::new();
    for (k, v) in by_day {
        out.insert(k, v);
    }
    Json(Value::Object(out)).into_response()
}

// ===========================================================================
// Version update / shutdown (oracle `src/app/api/version/{route,
// update/route,shutdown/route}.js`, `src/app/api/shutdown/route.js`,
// `src/lib/appUpdater.js`)
// ===========================================================================

fn is_production() -> bool {
    std::env::var("NODE_ENV").ok().as_deref() == Some("production")
}

/// Tests set this to exercise gates/plans without exiting/spawning.
fn dry_run() -> bool {
    std::env::var("OPENPROXY_SHUTDOWN_DRY_RUN").is_ok_and(|v| v == "1")
        || std::env::var("OPENPROXY_UPDATE_DRY_RUN").is_ok_and(|v| v == "1")
}

fn parse_semver(v: &str) -> Vec<u64> {
    v.trim()
        .trim_start_matches('v')
        .split(['.', '-'])
        .filter_map(|p| p.parse::<u64>().ok())
        .collect()
}

fn has_update(current: &str, latest: &str) -> bool {
    let (c, l) = (parse_semver(current), parse_semver(latest));
    for i in 0..3 {
        let (cv, lv) = (
            c.get(i).copied().unwrap_or(0),
            l.get(i).copied().unwrap_or(0),
        );
        if lv != cv {
            return lv > cv;
        }
    }
    false
}

/// Product version: the workspace version (`[workspace.package]` in
/// the root `Cargo.toml`, inherited by every crate), injected at
/// build time. This is the one version `/api/version`, the update
/// check, `--version`, and the dashboard display all report.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Default update feed: this product's own GitHub releases (the
/// release workflow publishes `v<version>` tags with per-platform
/// `openproxy-server-<os>-<arch>` binary assets). Comparing against
/// the oracle's npm `9router` package instead would report a
/// permanent false update, since the version lines differ.
pub const DEFAULT_UPDATE_CHECK_URL: &str =
    "https://api.github.com/repos/quangdang46/openproxy/releases/latest";

/// How long a successful update check is reused before a
/// background refresh is triggered.
const UPDATE_CHECK_SUCCESS_TTL_MS: i64 = 3_600_000;
/// How long a failed update check suppresses the next background
/// refresh (negative caching, public-routes audit R2):
/// `GET /api/version` is unauthenticated, so without this every
/// call while the feed is unreachable would trigger a fresh
/// outbound fetch. Shorter than the success TTL so recovery is
/// noticed promptly.
const UPDATE_CHECK_FAILURE_TTL_MS: i64 = 300_000;
/// Bound on one background refresh. The request path never waits
/// for it (see [`check_for_update_swr`]); this only caps how long
/// the spawned task may hold the single-flight slot. Explicit
/// checks (`POST /api/version/update`, CLI `--check`) keep the
/// longer client timeout in [`check_for_update_from_url`].
const UPDATE_CHECK_REFRESH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);

/// Stale-while-revalidate state for the update check shared by
/// `GET /api/version` and `GET /api/version/update`.
#[derive(Default)]
struct UpdateCheckCache {
    /// Last completed outcome, served as-is (fresh or stale).
    entry: Option<Result<UpdateInfo, String>>,
    /// A background refresh is in flight (single-flight: a burst
    /// on the public route cannot stampede the feed).
    refreshing: bool,
    /// Earliest `now_ms` at which another refresh may start:
    /// start-of-refresh + success/failure TTL.
    next_refresh_at_ms: i64,
}

/// Process-wide update-check cache, shared by the GET routes and
/// the startup warm-up ([`warm_update_check`]) so a check started
/// at boot is the one the first dashboard load reads.
fn update_check_cache() -> &'static std::sync::Arc<std::sync::Mutex<UpdateCheckCache>> {
    static CACHE: std::sync::OnceLock<std::sync::Arc<std::sync::Mutex<UpdateCheckCache>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Arc::new(std::sync::Mutex::new(UpdateCheckCache::default())))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Opt-out for the background update check (`OPENPROXY_UPDATE_CHECK`
/// = `0`/`false`/`off`/`no`, mirroring `OPENPROXY_CATALOG_AUTO_SYNC`):
/// disables the startup warm-up and the GET routes' background
/// refresh, so the server never phones the update feed on its own.
/// Explicit user-initiated checks (`POST /api/version/update`, CLI
/// `settings update --check`) still run.
fn update_check_disabled_from(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

fn update_check_disabled() -> bool {
    update_check_disabled_from(std::env::var("OPENPROXY_UPDATE_CHECK").ok().as_deref())
}

/// Warm the update-check cache at server startup (called by `main`
/// after bind, next to the catalog auto-sync spawn): kicks off the
/// same single-flight background refresh the GET routes use, so by
/// the time the dashboard first loads, `GET /api/version` already
/// knows `latestVersion`/`hasUpdate` and the update banner can show
/// on first load instead of after a reload. Non-blocking — returns
/// immediately, never waits on the network, and offline/feed errors
/// land in the cache as the usual negative-cached failure (no
/// panic, nothing surfaced). No-op when opted out via
/// `OPENPROXY_UPDATE_CHECK=0`.
pub fn warm_update_check() {
    if update_check_disabled() {
        eprintln!(
            "openproxy-server: update check disabled (OPENPROXY_UPDATE_CHECK=0); \
             explicit POST /api/version/update / CLI checks still work"
        );
        return;
    }
    let _refresh = warm_update_check_with(update_check_cache(), now_ms(), false, check_for_update);
}

/// Cache core of [`warm_update_check`], split out so tests can
/// inject the clock, opt-out, and fetch. Returns the refresh task
/// handle when one was spawned (production drops it; tests await
/// it). When `disabled`, the fetch is never called.
fn warm_update_check_with<F, Fut>(
    cache: &std::sync::Arc<std::sync::Mutex<UpdateCheckCache>>,
    now_ms: i64,
    disabled: bool,
    fetch: F,
) -> Option<tokio::task::JoinHandle<()>>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<UpdateInfo, String>> + Send + 'static,
{
    if disabled {
        return None;
    }
    check_for_update_swr_with(cache, now_ms, UPDATE_CHECK_REFRESH_TIMEOUT, fetch).1
}

/// Non-blocking update check for the GET routes: returns the
/// cached outcome immediately (`None` before the first refresh
/// completes, i.e. `latestVersion: null` on the very first call)
/// and, when the entry is absent/stale and no refresh is running,
/// spawns one bounded background refresh. The request never waits
/// on the network — first-call latency used to be the full
/// upstream fetch (measured 0.46-9.46s against the 10s client
/// timeout). The startup warm-up ([`warm_update_check`]) normally
/// completes that first refresh before any dashboard load; when
/// opted out (`OPENPROXY_UPDATE_CHECK=0`) no refresh is ever
/// spawned and the cached (empty) entry is served as-is.
fn check_for_update_swr() -> Option<Result<UpdateInfo, String>> {
    let cache = update_check_cache();
    if update_check_disabled() {
        return cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry
            .clone();
    }
    let (outcome, _refresh) = check_for_update_swr_with(
        cache,
        now_ms(),
        UPDATE_CHECK_REFRESH_TIMEOUT,
        check_for_update,
    );
    outcome
}

/// Cache core of [`check_for_update_swr`], split out so tests can
/// inject the clock, timeout, and fetch (no network, no global
/// state). Returns the snapshot to serve now plus the refresh
/// task handle when one was spawned (production drops it; tests
/// await it). A failed refresh keeps a previous success as the
/// served entry (stale-while-error) and only throttles the next
/// attempt by the failure TTL.
fn check_for_update_swr_with<F, Fut>(
    cache: &std::sync::Arc<std::sync::Mutex<UpdateCheckCache>>,
    now_ms: i64,
    timeout: std::time::Duration,
    fetch: F,
) -> (
    Option<Result<UpdateInfo, String>>,
    Option<tokio::task::JoinHandle<()>>,
)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<UpdateInfo, String>> + Send + 'static,
{
    let snapshot = {
        let mut state = cache.lock().unwrap_or_else(|p| p.into_inner());
        let snapshot = state.entry.clone();
        if state.refreshing || now_ms < state.next_refresh_at_ms {
            return (snapshot, None);
        }
        state.refreshing = true;
        snapshot
    };
    // No runtime (should not happen on the request path): serve
    // the snapshot rather than panicking in `tokio::spawn`.
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        cache.lock().unwrap_or_else(|p| p.into_inner()).refreshing = false;
        return (snapshot, None);
    };
    let task_cache = cache.clone();
    let refresh = runtime.spawn(async move {
        // Release the single-flight slot even if the fetch panics
        // (and throttle the retry like a failure); on normal
        // completion the outcome below already set the throttle.
        struct RefreshSlotGuard {
            cache: std::sync::Arc<std::sync::Mutex<UpdateCheckCache>>,
            started_ms: i64,
        }
        impl Drop for RefreshSlotGuard {
            fn drop(&mut self) {
                let mut state = self.cache.lock().unwrap_or_else(|p| p.into_inner());
                state.refreshing = false;
                if state.next_refresh_at_ms <= self.started_ms {
                    state.next_refresh_at_ms =
                        self.started_ms.saturating_add(UPDATE_CHECK_FAILURE_TTL_MS);
                }
            }
        }
        let _slot = RefreshSlotGuard {
            cache: task_cache.clone(),
            started_ms: now_ms,
        };
        let outcome = match tokio::time::timeout(timeout, fetch()).await {
            Ok(outcome) => outcome,
            Err(_) => Err(format!(
                "update check timed out after {}ms",
                timeout.as_millis()
            )),
        };
        let mut state = task_cache.lock().unwrap_or_else(|p| p.into_inner());
        match outcome {
            Ok(info) => {
                state.entry = Some(Ok(info));
                state.next_refresh_at_ms = now_ms.saturating_add(UPDATE_CHECK_SUCCESS_TTL_MS);
            }
            Err(e) => {
                state.next_refresh_at_ms = now_ms.saturating_add(UPDATE_CHECK_FAILURE_TTL_MS);
                if !matches!(state.entry, Some(Ok(_))) {
                    state.entry = Some(Err(e));
                }
            }
        }
    });
    (snapshot, Some(refresh))
}

/// GET /api/version — oracle response shape (`version/route.js:62-69`:
/// `{ currentVersion, latestVersion, hasUpdate }`), but
/// `currentVersion` is the workspace product version and
/// `latestVersion` comes from the product update feed above, not
/// the oracle npm package. Served stale-while-revalidate (see
/// [`check_for_update_swr`]): before the first background refresh
/// lands (the startup warm-up normally lands it before the first
/// dashboard load), and on lookup failure (offline, opted out, or
/// no release published yet → GitHub 404), `latestVersion: null`,
/// `hasUpdate: false`.
pub async fn version_get() -> Response {
    match check_for_update_swr() {
        Some(Ok(info)) => Json(json!({
            "currentVersion": info.current,
            "latestVersion": info.latest,
            "hasUpdate": info.has_update,
        }))
        .into_response(),
        Some(Err(_)) | None => Json(json!({
            "currentVersion": CURRENT_VERSION,
            "latestVersion": Value::Null,
            "hasUpdate": false,
        }))
        .into_response(),
    }
}

/// GET /api/version/update — update *check* (stale-while-revalidate,
/// shared with `/api/version`: successes 1h, failures 5m; the first
/// call before any refresh completes reports `latest: null` with
/// the error body and refreshes in the background). Check URL
/// configurable via `OPENPROXY_UPDATE_CHECK_URL` (legacy
/// `OPENPROXY_NPM_REGISTRY_URL` still honored as an override);
/// payload may carry `downloadUrl`+`sha256` for the Rust binary
/// artifact.
pub async fn version_update_get() -> Response {
    match check_for_update_swr() {
        Some(Ok(info)) => Json(update_info_json(&info)).into_response(),
        Some(Err(_)) | None => Json(json!({
            "current": CURRENT_VERSION, "latest": Value::Null,
            "hasUpdate": false, "error": "Failed to check for updates",
        }))
        .into_response(),
    }
}

fn update_info_json(info: &UpdateInfo) -> Value {
    json!({
        "current": info.current,
        "latest": info.latest,
        "hasUpdate": info.has_update,
        "downloadConfigured": info.download_url.is_some(),
    })
}

type UpdatePlan = (
    std::path::PathBuf,
    std::path::PathBuf,
    Vec<(String, String)>,
);

/// Update-check endpoint: `OPENPROXY_UPDATE_CHECK_URL`, else legacy
/// `OPENPROXY_NPM_REGISTRY_URL` (deprecated override, kept so
/// existing deployments/tests pointing at a mock keep working), else
/// this product's GitHub `releases/latest`.
pub fn update_check_url() -> String {
    std::env::var("OPENPROXY_UPDATE_CHECK_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("OPENPROXY_NPM_REGISTRY_URL")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_else(|| DEFAULT_UPDATE_CHECK_URL.to_string())
}

/// Release-asset name for this platform, as published by
/// `.github/workflows/release.yml`: raw `openproxy-server` binary
/// (the updater replaces the running exe with the downloaded bytes,
/// so the asset must not be an archive). `None` on platforms the
/// release workflow does not build.
pub fn update_asset_name() -> Option<String> {
    let os = match std::env::consts::OS {
        "linux" => "linux",
        "macos" => "macos",
        "windows" => "windows",
        _ => return None,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        _ => return None,
    };
    let exe = if os == "windows" { ".exe" } else { "" };
    Some(format!("openproxy-server-{os}-{arch}{exe}"))
}

/// Parsed update-check payload. `latest` comes from `version` /
/// `latest` (custom check endpoints) or `tag_name` (GitHub
/// releases, leading `v` stripped). `download_url`/`sha256` come
/// from, in order: `OPENPROXY_UPDATE_DOWNLOAD_URL` /
/// `OPENPROXY_UPDATE_SHA256` env, `downloadUrl`/`download_url` +
/// `sha256` payload fields, or the GitHub release asset matching
/// [`update_asset_name`] (`browser_download_url`, and its
/// `digest: "sha256:<hex>"` when the API provides one). An npm
/// tarball (`dist.tarball`) is deliberately NOT treated as a binary
/// artifact — replacing the exe with a tarball would corrupt the
/// install.
#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: Option<String>,
    pub has_update: bool,
    pub download_url: Option<String>,
    pub sha256: Option<String>,
}

pub fn parse_update_payload(current: &str, body: &Value) -> UpdateInfo {
    let latest = body
        .get("version")
        .or_else(|| body.get("latest"))
        .or_else(|| body.get("tag_name"))
        .and_then(Value::as_str)
        .map(|v| v.trim().trim_start_matches('v').to_string())
        .filter(|v| !v.is_empty());
    // GitHub release asset for this platform, if the payload is a
    // GitHub `releases/latest` response.
    let asset = update_asset_name().and_then(|name| {
        body.get("assets")?
            .as_array()?
            .iter()
            .find(|a| a.get("name").and_then(Value::as_str) == Some(name.as_str()))
    });
    let download_url = std::env::var("OPENPROXY_UPDATE_DOWNLOAD_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            body.get("downloadUrl")
                .or_else(|| body.get("download_url"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            asset
                .and_then(|a| a.get("browser_download_url"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    let sha256 = std::env::var("OPENPROXY_UPDATE_SHA256")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            body.get("sha256")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            asset
                .and_then(|a| a.get("digest"))
                .and_then(Value::as_str)
                .and_then(|d| d.strip_prefix("sha256:"))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    UpdateInfo {
        current: current.to_string(),
        has_update: latest.as_deref().is_some_and(|l| has_update(current, l)),
        latest,
        download_url,
        sha256,
    }
}

/// Fetch + parse the update check (no cache; GET routes go
/// through the stale-while-revalidate cache, explicit
/// apply/CLI checks call this directly and wait for the result).
pub async fn check_for_update() -> Result<UpdateInfo, String> {
    check_for_update_from_url(update_check_url()).await
}

/// [`check_for_update`] against an explicit URL (mock-feed tests).
pub async fn check_for_update_from_url(url: String) -> Result<UpdateInfo, String> {
    let current = CURRENT_VERSION;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        // The GitHub API rejects requests without a User-Agent.
        .user_agent(format!("OpenProxy/{CURRENT_VERSION}"))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("update check {url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("update check {url}: HTTP {}", resp.status()));
    }
    let body: Value = read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| format!("update check payload: {e}"))?;
    Ok(parse_update_payload(current, &body))
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Download `download_url`, verify SHA-256 when given, and atomically
/// replace `target_exe`, keeping `target_exe.bak` as backup.
/// On any failure the original binary is left untouched.
pub async fn apply_update_to(
    target_exe: &std::path::Path,
    download_url: &str,
    expected_sha256: Option<&str>,
) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(download_url)
        .send()
        .await
        .map_err(|e| format!("download update from {download_url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "download update from {download_url}: HTTP {}",
            resp.status()
        ));
    }
    let bytes = read_body_capped(resp, MAX_UPSTREAM_DOWNLOAD_BYTES)
        .await
        .map_err(|e| format!("download update body: {e}"))?;
    if bytes.is_empty() {
        return Err("downloaded update artifact is empty".to_string());
    }
    let actual = sha256_hex(&bytes);
    if let Some(expected) = expected_sha256 {
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(format!(
                "update checksum mismatch: expected {expected}, got {actual}; binary not replaced"
            ));
        }
    }
    let dir = target_exe
        .parent()
        .ok_or_else(|| "target exe has no parent directory".to_string())?;
    let tmp = dir.join(format!(".openproxy-update-{}", std::process::id()));
    std::fs::write(&tmp, &bytes).map_err(|e| format!("write update temp file: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
    }
    let backup = target_exe.with_extension("bak");
    if target_exe.is_file() {
        std::fs::copy(target_exe, &backup).map_err(|e| format!("backup current binary: {e}"))?;
    }
    // Atomic replace: rename over the target (unix allows replacing
    // a running exe; windows needs the old file moved aside first).
    #[cfg(windows)]
    {
        let old = target_exe.with_extension("old");
        let _ = std::fs::remove_file(&old);
        if target_exe.is_file() {
            std::fs::rename(target_exe, &old)
                .map_err(|e| format!("move current binary aside: {e}"))?;
        }
    }
    if let Err(e) = std::fs::rename(&tmp, target_exe) {
        let _ = std::fs::remove_file(&tmp);
        // Roll back from backup if the target vanished (windows path).
        if !target_exe.is_file() && backup.is_file() {
            let _ = std::fs::copy(&backup, target_exe);
        }
        return Err(format!("atomically replace binary: {e}"));
    }
    Ok(json!({
        "success": true,
        "replaced": target_exe.to_string_lossy(),
        "backup": backup.to_string_lossy(),
        "sha256": actual,
        "bytes": bytes.len(),
        "restartRequired": true,
    }))
}

/// Full apply flow for the route + CLI: check, require a configured
/// binary artifact, replace the current exe. No Node, no npm, no
/// detached updater script (oracle `appUpdater.js` replacement).
pub async fn apply_update() -> Result<Value, String> {
    let info = check_for_update().await?;
    let download_url = info.download_url.clone().ok_or_else(|| {
        "no update artifact configured: the update feed provided no \
         binary asset for this platform; set OPENPROXY_UPDATE_DOWNLOAD_URL \
         (and OPENPROXY_UPDATE_SHA256) or serve downloadUrl+sha256 from \
         OPENPROXY_UPDATE_CHECK_URL"
            .to_string()
    })?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut out = apply_update_to(&exe, &download_url, info.sha256.as_deref()).await?;
    out["current"] = json!(info.current);
    out["latest"] = json!(info.latest);
    out["hasUpdate"] = json!(info.has_update);
    Ok(out)
}

/// Back-compat shim for `main.rs` settings-update CLI (coordinator
/// rewires it to [`apply_update`]/[`check_for_update`] per
/// C3-routes.txt). The Node updater script plan no longer exists.
#[deprecated(note = "Node updater removed; use apply_update()/check_for_update()")]
pub fn update_plan(_data_dir: &std::path::Path) -> Result<UpdatePlan, String> {
    Err(
        "updater is now in-process Rust (misc_routes::apply_update); \
         the Node updater script plan was removed"
            .to_string(),
    )
}

/// Kill sibling processes this server owns via pid files
/// (appUpdater.js `killAppProcesses`, scoped to our own children
/// instead of a broad ps scan): MITM, tunnel, pxpipe.
fn kill_siblings(data_dir: &std::path::Path) {
    for rel in ["mitm/.mitm.pid", "tunnel.pid", "pxpipe/pxpipe.pid"] {
        let path = data_dir.join(rel);
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(pid) = text.trim().parse::<i64>() {
                if pid > 0 {
                    #[cfg(windows)]
                    let _ = std::process::Command::new("taskkill")
                        .args(["/PID", &pid.to_string(), "/T", "/F"])
                        .output();
                    #[cfg(not(windows))]
                    let _ = std::process::Command::new("kill")
                        .args(["-TERM", &pid.to_string()])
                        .output();
                }
            }
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn schedule_exit() {
    if dry_run() {
        return;
    }
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        std::process::exit(0);
    });
}

/// POST /api/version/update — Rust updater (replaces
/// oracle `appUpdater.js` Node script): production gate (or
/// `OPENPROXY_UPDATE_ALLOW=1`), check, download + SHA-256 verify +
/// atomic replace with backup, then exit for restart. Dry-run
/// reports the plan without downloading/replacing/exiting.
pub async fn version_update_post(State(state): State<AppState>) -> Response {
    let allowed =
        is_production() || std::env::var("OPENPROXY_UPDATE_ALLOW").is_ok_and(|v| v == "1");
    if !allowed {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "success": false,
                "message": "Update is only available in production build (9router CLI)",
            })),
        )
            .into_response();
    }
    if dry_run() {
        return match check_for_update().await {
            Ok(info) => Json(json!({
                "success": true, "dryRun": true,
                "message": "Update started. Server will restart shortly.",
                "current": info.current, "latest": info.latest,
                "hasUpdate": info.has_update,
                "downloadConfigured": info.download_url.is_some(),
                "updater": "rust-in-process",
            }))
            .into_response(),
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"success": false, "message": e})),
            )
                .into_response(),
        };
    }
    match apply_update().await {
        Ok(mut out) => {
            kill_siblings(&state.data_dir_or_default());
            out["message"] = json!("Update applied. Server will restart shortly.");
            schedule_exit();
            Json(out).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"success": false, "message": e})),
        )
            .into_response(),
    }
}

/// POST /api/dashboard/shutdown — oracle `shutdown/route.js`: dev
/// only, `SHUTDOWN_SECRET` Bearer required, exit after 500ms.
pub async fn dashboard_shutdown_post(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Response {
    if is_production() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "success": false, "message": "Not allowed in production",
            })),
        )
            .into_response();
    }
    let secret = std::env::var("SHUTDOWN_SECRET")
        .ok()
        .filter(|v| !v.is_empty());
    let auth = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let authorized = secret
        .as_ref()
        .is_some_and(|s| auth == format!("Bearer {s}"));
    if !authorized {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "success": false, "message": "Unauthorized",
            })),
        )
            .into_response();
    }
    if !dry_run() {
        kill_siblings(&state.data_dir_or_default());
    }
    schedule_exit();
    Json(json!({"success": true, "message": "Shutting down..."})).into_response()
}

/// POST /api/shutdown — oracle `shutdown/route.js` verbatim: 403 in
/// production, else `SHUTDOWN_SECRET` Bearer required (401), exit(0)
/// after 500 ms. The dashboard guard additionally lists `/api/shutdown`
/// in ALWAYS_PROTECTED (JWT/CLI token), so the secret check is a
/// second gate, never the only one. `OPENPROXY_SHUTDOWN_DRY_RUN=1`
/// exercises the gates without exiting (tests).
pub async fn shutdown_post(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Response {
    dashboard_shutdown_post(State(state), headers).await
}

/// POST /api/version/shutdown — oracle `version/shutdown/route.js`:
/// ungated; kill app processes, exit after 500ms. (Parity with the
/// oracle; the dashboard route above keeps the secret gate.)
pub async fn version_shutdown_post(State(state): State<AppState>) -> Response {
    if !dry_run() {
        kill_siblings(&state.data_dir_or_default());
    }
    schedule_exit();
    Json(json!({"success": true, "message": "Shutting down..."})).into_response()
}

#[cfg(test)]
mod version_tests {
    use super::*;

    #[test]
    fn current_version_is_workspace_version() {
        // Root Cargo.toml [workspace.package] is the source of
        // truth (0.3.0, aligned to web/package.json);
        // .github/scripts/check-version.mjs enforces web parity.
        assert_eq!(CURRENT_VERSION, env!("CARGO_PKG_VERSION"));
        assert_eq!(parse_semver(CURRENT_VERSION).len(), 3);
    }

    #[test]
    fn parse_github_release_payload() {
        let asset_name = update_asset_name().expect("test platform has a release asset");
        let body = json!({
            "tag_name": "v0.4.0",
            "assets": [
                {"name": "openproxy-web-dist-0.4.0.tar.gz",
                 "browser_download_url": "https://example.com/web.tar.gz"},
                {"name": asset_name,
                 "browser_download_url": "https://example.com/openproxy-server",
                 "digest": "sha256:abc123"},
            ]
        });
        let info = parse_update_payload("0.3.0", &body);
        assert_eq!(info.latest.as_deref(), Some("0.4.0"));
        assert!(info.has_update);
        // Env overrides may be set in the test environment; the
        // asset is the fallback when they are not.
        if std::env::var_os("OPENPROXY_UPDATE_DOWNLOAD_URL").is_none() {
            assert_eq!(
                info.download_url.as_deref(),
                Some("https://example.com/openproxy-server")
            );
        }
        if std::env::var_os("OPENPROXY_UPDATE_SHA256").is_none() {
            assert_eq!(info.sha256.as_deref(), Some("abc123"));
        }
        // Same version as current: no update.
        let body = json!({"tag_name": "v0.3.0", "assets": []});
        let info = parse_update_payload("0.3.0", &body);
        assert_eq!(info.latest.as_deref(), Some("0.3.0"));
        assert!(!info.has_update);
    }

    #[test]
    fn semver_compare() {
        assert!(has_update("0.1.0", "0.2.0"));
        assert!(has_update("1.0.0", "v1.0.1"));
        assert!(!has_update("1.0.0", "1.0.0"));
        assert!(!has_update("2.0.0", "1.9.9"));
    }

    #[test]
    fn parse_payload_ignores_npm_tarball_as_artifact() {
        let body = json!({
            "version": "9.9.9",
            "dist": {"tarball": "https://registry.npmjs.org/9router/-/9router-9.9.9.tgz"}
        });
        let info = parse_update_payload("0.1.0", &body);
        assert!(info.has_update);
        // Env may configure a URL in the test environment; the npm
        // tarball itself must never become the download URL.
        assert_ne!(
            info.download_url.as_deref(),
            Some("https://registry.npmjs.org/9router/-/9router-9.9.9.tgz")
        );
        let body2 = json!({"version": "9.9.9", "downloadUrl": "https://example.com/openproxy", "sha256": "abc"});
        let info2 = parse_update_payload("0.1.0", &body2);
        assert!(info2.download_url.is_some());
    }

    fn cached_info(latest: &str) -> UpdateInfo {
        UpdateInfo {
            current: "0.3.0".to_string(),
            latest: Some(latest.to_string()),
            has_update: true,
            download_url: None,
            sha256: None,
        }
    }

    fn swr_cache() -> std::sync::Arc<std::sync::Mutex<UpdateCheckCache>> {
        std::sync::Arc::new(std::sync::Mutex::new(UpdateCheckCache::default()))
    }

    #[test]
    fn update_check_opt_out_values() {
        for v in ["0", "false", "off", "no", " OFF ", "False"] {
            assert!(update_check_disabled_from(Some(v)), "{v:?} disables");
        }
        for v in [None, Some(""), Some("1"), Some("true"), Some("on")] {
            assert!(!update_check_disabled_from(v), "{v:?} stays enabled");
        }
    }

    #[tokio::test]
    async fn warm_update_check_populates_cache_for_first_read() {
        // Startup warm-up: one background fetch lands in the shared
        // cache, so the first /api/version read afterwards serves
        // the update immediately and spawns no second fetch while
        // fresh. A second warm-up while fresh is also a no-op.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = swr_cache();
        let fetches = std::sync::Arc::new(AtomicUsize::new(0));
        let fetch = |outcome: Result<UpdateInfo, String>| {
            let fetches = fetches.clone();
            move || async move {
                fetches.fetch_add(1, Ordering::SeqCst);
                outcome
            }
        };
        let refresh = warm_update_check_with(&cache, 0, false, fetch(Ok(cached_info("9.9.9"))))
            .expect("warm-up spawns the first refresh");
        refresh.await.expect("refresh task");
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        let (out, second) = check_for_update_swr_with(
            &cache,
            1,
            UPDATE_CHECK_REFRESH_TIMEOUT,
            fetch(Err("must not run".to_string())),
        );
        assert!(second.is_none(), "fresh entry: no refetch on first read");
        assert_eq!(
            out.expect("warmed entry")
                .expect("success")
                .latest
                .as_deref(),
            Some("9.9.9")
        );
        assert!(
            warm_update_check_with(&cache, 2, false, fetch(Ok(cached_info("10.0.0")))).is_none(),
            "warm-up while fresh spawns nothing"
        );
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn warm_update_check_disabled_never_fetches() {
        // Opt-out: warm-up is a no-op and the cache stays empty, so
        // /api/version keeps serving latestVersion: null offline.
        let cache = swr_cache();
        let refresh = warm_update_check_with(&cache, 0, true, || async {
            panic!("disabled warm-up must not fetch")
        });
        assert!(refresh.is_none());
        assert!(cache.lock().unwrap().entry.is_none());
    }

    #[tokio::test]
    async fn warm_update_check_offline_failure_is_cached_not_surfaced() {
        // Offline at boot: the failure is negative-cached (the GET
        // routes serve latestVersion: null and do not re-fetch
        // until the failure TTL), never panics or blocks startup.
        let cache = swr_cache();
        let refresh =
            warm_update_check_with(&cache, 0, false, || async { Err("offline".to_string()) })
                .expect("warm-up spawns the first refresh");
        refresh.await.expect("refresh task");
        let (out, second) = check_for_update_swr_with(
            &cache,
            UPDATE_CHECK_FAILURE_TTL_MS - 1,
            UPDATE_CHECK_REFRESH_TIMEOUT,
            || async { panic!("negative cache must suppress refetch") },
        );
        assert!(second.is_none());
        assert!(matches!(out, Some(Err(_))));
    }

    #[tokio::test]
    async fn update_check_swr_negative_caches_and_keeps_stale_success() {
        // Audit R2 + SWR: the first call serves nothing yet and
        // refreshes in the background; a failed check is then
        // reused for the failure TTL instead of re-fetching on
        // every unauthenticated /api/version call; successes keep
        // the 1h TTL, are served stale past it while refreshing,
        // and survive a failed refresh (retry throttled 5m).
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = swr_cache();
        let fetches = std::sync::Arc::new(AtomicUsize::new(0));
        let fetch = |outcome: Result<UpdateInfo, String>| {
            let fetches = fetches.clone();
            move || async move {
                fetches.fetch_add(1, Ordering::SeqCst);
                outcome
            }
        };
        let timeout = std::time::Duration::from_secs(4);

        // t=0: nothing cached yet -> serve None now, refresh async.
        let (out, refresh) =
            check_for_update_swr_with(&cache, 0, timeout, fetch(Err("offline".to_string())));
        assert!(out.is_none());
        refresh.expect("refresh spawned").await.unwrap();
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        // Within the failure TTL: cached error, no new fetch even
        // though the feed would now succeed.
        let (out, refresh) = check_for_update_swr_with(
            &cache,
            UPDATE_CHECK_FAILURE_TTL_MS - 1,
            timeout,
            fetch(Ok(cached_info("9.9.9"))),
        );
        assert_eq!(out.unwrap().unwrap_err(), "offline");
        assert!(refresh.is_none());
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        // At the failure TTL boundary: stale error served now,
        // background refresh lands the success.
        let t_ok = UPDATE_CHECK_FAILURE_TTL_MS;
        let (out, refresh) =
            check_for_update_swr_with(&cache, t_ok, timeout, fetch(Ok(cached_info("9.9.9"))));
        assert_eq!(out.unwrap().unwrap_err(), "offline");
        refresh.expect("refresh spawned").await.unwrap();
        assert_eq!(fetches.load(Ordering::SeqCst), 2);

        // Within the success TTL: cache hit, no new fetch.
        let (out, refresh) = check_for_update_swr_with(
            &cache,
            t_ok + UPDATE_CHECK_SUCCESS_TTL_MS - 1,
            timeout,
            fetch(Err("down".to_string())),
        );
        assert_eq!(out.unwrap().unwrap().latest.as_deref(), Some("9.9.9"));
        assert!(refresh.is_none());
        assert_eq!(fetches.load(Ordering::SeqCst), 2);

        // At the success TTL boundary: stale success served now;
        // the refresh fails but must not evict it.
        let t_stale = t_ok + UPDATE_CHECK_SUCCESS_TTL_MS;
        let (out, refresh) =
            check_for_update_swr_with(&cache, t_stale, timeout, fetch(Err("down".to_string())));
        assert_eq!(out.unwrap().unwrap().latest.as_deref(), Some("9.9.9"));
        refresh.expect("refresh spawned").await.unwrap();
        assert_eq!(fetches.load(Ordering::SeqCst), 3);

        // Retry is throttled by the failure TTL: stale success,
        // no immediate re-refresh.
        let (out, refresh) = check_for_update_swr_with(
            &cache,
            t_stale + UPDATE_CHECK_FAILURE_TTL_MS - 1,
            timeout,
            fetch(Ok(cached_info("10.0.0"))),
        );
        assert_eq!(out.unwrap().unwrap().latest.as_deref(), Some("9.9.9"));
        assert!(refresh.is_none());
        assert_eq!(fetches.load(Ordering::SeqCst), 3);

        // After the throttle: refresh again, then the new version
        // is the cache hit.
        let t_retry = t_stale + UPDATE_CHECK_FAILURE_TTL_MS;
        let (out, refresh) =
            check_for_update_swr_with(&cache, t_retry, timeout, fetch(Ok(cached_info("10.0.0"))));
        assert_eq!(out.unwrap().unwrap().latest.as_deref(), Some("9.9.9"));
        refresh.expect("refresh spawned").await.unwrap();
        let (out, refresh) =
            check_for_update_swr_with(&cache, t_retry, timeout, fetch(Err("down".to_string())));
        assert_eq!(out.unwrap().unwrap().latest.as_deref(), Some("10.0.0"));
        assert!(refresh.is_none());
        assert_eq!(fetches.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn update_check_swr_slow_upstream_never_blocks_and_single_flight() {
        // A 250ms upstream must not delay the request path, on
        // the cold call or when serving stale; concurrent callers
        // share the one in-flight refresh.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = swr_cache();
        let fetches = std::sync::Arc::new(AtomicUsize::new(0));
        let slow_fetch = |latest: &'static str| {
            let fetches = fetches.clone();
            move || async move {
                fetches.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                Ok(cached_info(latest))
            }
        };
        let timeout = std::time::Duration::from_secs(4);

        let started = std::time::Instant::now();
        let (out, refresh) = check_for_update_swr_with(&cache, 0, timeout, slow_fetch("9.9.9"));
        assert!(out.is_none(), "cold call serves current-only");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(100),
            "cold call blocked on upstream: {:?}",
            started.elapsed()
        );
        // Concurrent caller: same snapshot, no second fetch.
        let (out, second) = check_for_update_swr_with(&cache, 0, timeout, slow_fetch("0.0.1"));
        assert!(out.is_none());
        assert!(second.is_none(), "single-flight: no second refresh");
        refresh.expect("refresh spawned").await.unwrap();
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        let (out, refresh) = check_for_update_swr_with(&cache, 0, timeout, slow_fetch("0.0.1"));
        assert_eq!(out.unwrap().unwrap().latest.as_deref(), Some("9.9.9"));
        assert!(refresh.is_none(), "fresh cache hit");

        // Stale + slow refresh: stale value immediately.
        let started = std::time::Instant::now();
        let (out, refresh) = check_for_update_swr_with(
            &cache,
            UPDATE_CHECK_SUCCESS_TTL_MS,
            timeout,
            slow_fetch("10.0.0"),
        );
        assert_eq!(out.unwrap().unwrap().latest.as_deref(), Some("9.9.9"));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(100),
            "stale call blocked on upstream: {:?}",
            started.elapsed()
        );
        refresh.expect("refresh spawned").await.unwrap();
        let (out, _) = check_for_update_swr_with(
            &cache,
            UPDATE_CHECK_SUCCESS_TTL_MS,
            timeout,
            slow_fetch("0.0.1"),
        );
        assert_eq!(out.unwrap().unwrap().latest.as_deref(), Some("10.0.0"));
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn update_check_swr_refresh_timeout_is_bounded_and_negative_cached() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cache = swr_cache();
        let fetches = std::sync::Arc::new(AtomicUsize::new(0));
        let hanging_fetch = {
            let fetches = fetches.clone();
            move || async move {
                fetches.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                Ok(cached_info("9.9.9"))
            }
        };
        let started = std::time::Instant::now();
        let (out, refresh) = check_for_update_swr_with(
            &cache,
            0,
            std::time::Duration::from_millis(20),
            hanging_fetch,
        );
        assert!(out.is_none());
        // The refresh task itself is cut off at the timeout, not
        // left holding the single-flight slot for 30s.
        refresh.expect("refresh spawned").await.unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "refresh not bounded: {:?}",
            started.elapsed()
        );
        let (out, refresh) =
            check_for_update_swr_with(&cache, 1, std::time::Duration::from_millis(20), || async {
                Ok(cached_info("10.0.0"))
            });
        let err = out.unwrap().unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(refresh.is_none(), "timeout negative-cached");
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn update_check_swr_slow_mock_feed_over_http() {
        // Real HTTP mock feed that answers after 300ms: cold call
        // returns immediately, the refreshed value is then cached.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read, Write};
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                std::thread::sleep(std::time::Duration::from_millis(300));
                let body = r#"{"tag_name":"v9.9.9","assets":[]}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let cache = swr_cache();
        let url = format!("http://127.0.0.1:{port}/releases/latest");
        let started = std::time::Instant::now();
        let (out, refresh) =
            check_for_update_swr_with(&cache, 0, UPDATE_CHECK_REFRESH_TIMEOUT, move || {
                check_for_update_from_url(url)
            });
        assert!(out.is_none());
        assert!(
            started.elapsed() < std::time::Duration::from_millis(150),
            "cold call blocked on mock feed: {:?}",
            started.elapsed()
        );
        refresh.expect("refresh spawned").await.unwrap();
        let (out, refresh) =
            check_for_update_swr_with(&cache, 0, UPDATE_CHECK_REFRESH_TIMEOUT, || async {
                Err("must not fetch on cache hit".to_string())
            });
        let info = out.unwrap().unwrap();
        assert_eq!(info.latest.as_deref(), Some("9.9.9"));
        assert!(info.has_update);
        assert!(refresh.is_none());
    }

    #[tokio::test]
    async fn update_check_swr_panicking_refresh_releases_slot() {
        let cache = swr_cache();
        let timeout = std::time::Duration::from_secs(4);
        let (out, refresh) = check_for_update_swr_with(&cache, 0, timeout, || async {
            panic!("feed exploded");
            #[allow(unreachable_code)]
            Ok(cached_info("9.9.9"))
        });
        assert!(out.is_none());
        assert!(refresh.expect("refresh spawned").await.is_err());
        // Slot released but retry throttled like a failure.
        let (out, refresh) =
            check_for_update_swr_with(&cache, 1, timeout, || async { Ok(cached_info("9.9.9")) });
        assert!(out.is_none());
        assert!(refresh.is_none());
        let (out, refresh) =
            check_for_update_swr_with(&cache, UPDATE_CHECK_FAILURE_TTL_MS, timeout, || async {
                Ok(cached_info("9.9.9"))
            });
        assert!(out.is_none());
        refresh.expect("refresh spawned").await.unwrap();
        let (out, _) =
            check_for_update_swr_with(&cache, UPDATE_CHECK_FAILURE_TTL_MS, timeout, || async {
                Err("must not fetch".to_string())
            });
        assert_eq!(out.unwrap().unwrap().latest.as_deref(), Some("9.9.9"));
    }

    #[tokio::test]
    async fn apply_update_to_mocked_download_checksum_backup() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let payload = b"new-openproxy-binary".to_vec();
        let expected = sha256_hex(&payload);
        std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut stream, _)) = listener.accept() {
                    use std::io::{Read, Write};
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(&payload);
                }
            }
        });
        let dir = std::env::temp_dir().join(format!(
            "op-updater-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("openproxy");
        std::fs::write(&exe, b"old-binary").unwrap();
        let url = format!("http://127.0.0.1:{port}/openproxy");
        // Checksum mismatch: original untouched, no backup churn.
        assert!(apply_update_to(&exe, &url, Some("00")).await.is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old-binary");
        // Correct checksum: replaced + backup of old.
        let out = apply_update_to(&exe, &url, Some(&expected)).await.unwrap();
        assert_eq!(out["success"], true);
        assert_eq!(std::fs::read(&exe).unwrap(), b"new-openproxy-binary");
        assert_eq!(
            std::fs::read(dir.join("openproxy.bak")).unwrap(),
            b"old-binary"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
