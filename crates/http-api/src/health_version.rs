// ===== `rust/api-health` (micro-crate `api-health`) =====
//! Pure helpers ported from `src/app/api/health/route.js` (the CORS
//! header set, the `{ ok: true }` body and the OPTIONS status), the
//! version-route npm fetch with its 1h cache, and the shutdown POST
//! handlers behind the `ProcessRunner` seam. The oracle Node
//! updater spawn (`spawnUpdaterAndExit`) is deliberately NOT ported:
//! the live update path is the in-process Rust updater
//! (`misc_routes::apply_update`), and no Node runtime may remain in
//! the product (GOAL DoD clause 5). Only the update gate/body parity
//! helpers below are kept.

use serde_json::{Map, Value, json};

/// `CORS_HEADERS` (`route.js:3-7`).
pub fn cors_headers() -> Map<String, Value> {
    let mut h = Map::new();
    h.insert("Access-Control-Allow-Origin".into(), json!("*"));
    h.insert("Access-Control-Allow-Methods".into(), json!("GET, OPTIONS"));
    h.insert("Access-Control-Allow-Headers".into(), json!("*"));
    h
}

/// GET body (`route.js:10`).
pub fn health_body() -> Value {
    json!({ "ok": true })
}

/// OPTIONS status (`route.js:14`).
pub fn options_status() -> u16 {
    204
}

/// GET handler (`route.js:9-11`).
pub async fn get() -> Result<Value, String> {
    let mut headers = cors_headers();
    headers.insert("Content-Type".into(), json!("application/json"));
    Ok(json!({
        "status": 200,
        "headers": Value::Object(headers),
        "body": health_body(),
    }))
}

/// OPTIONS handler (`route.js:13-15`).
pub async fn options() -> Result<Value, String> {
    Ok(json!({
        "status": options_status(),
        "headers": Value::Object(cors_headers()),
    }))
}

// ===== `rust/api-init` (micro-crate `api-init`) =====
// Pure helpers ported from `src/app/api/init/route.js` (the literal
// response body and status); the response shaping is in Rust.
// The route has no body validation — `GET` ignores the request.

/// Response body (`route.js:3`).
pub fn initialized_body() -> &'static str {
    "Initialized"
}

/// Response status (`route.js:3`).
pub fn initialized_status() -> u16 {
    200
}

/// GET handler (`route.js:3`).
pub async fn get_init() -> Result<Value, String> {
    Ok(json!({
        "status": 200,
        "headers": {},
        "body": initialized_body(),
    }))
}

// ===== `rust/version-route` (micro-crate `version-route`) =====
// The Rust port of `src/app/api/version/`.
//
// `GET` performs a network
// fetch to the npm registry, keeps a mutable module-level cache, and returns
// a `Response`. The pure `compareVersions` helper below is ported for future
// use by the JS wrapper.

/// npm registry package for the latest-version lookup (`route.js:6`).
pub const NPM_PACKAGE_NAME: &str = "9router";

/// Latest-version cache TTL (`route.js:7`): one hour.
pub const VERSION_CACHE_TTL_MS: u64 = 3_600_000;

/// Fetch the `version` field of `<registry>/<package>/latest`
/// (`route.js:14-38`): 4s timeout, any error / unparsable body / missing
/// `version` → `None` (JS resolves `null` on error/timeout/parse
/// failure). `fetch_latest_npm_version` is the registry-URL entry
/// point; `fetch_latest_version_from_url` is the injectable one tests
/// point at a local server.
pub async fn fetch_latest_version_from_url(client: &reqwest::Client, url: &str) -> Option<String> {
    let res = client
        .get(url)
        .timeout(std::time::Duration::from_millis(4000))
        .send()
        .await
        .ok()?;
    let data: Value = res.json().await.ok()?;
    data.get("version")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// `fetchLatestVersion` against the npm registry (`route.js:14`).
pub async fn fetch_latest_npm_version(client: &reqwest::Client, package: &str) -> Option<String> {
    fetch_latest_version_from_url(
        client,
        &format!("https://registry.npmjs.org/{package}/latest"),
    )
    .await
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The process-wide latest-version cache (`route.js:10`): one entry
/// per process, `(url, value, fetchedAtMs)`, surviving reloads.
static VERSION_CACHE: std::sync::OnceLock<std::sync::Mutex<(String, Option<String>, u64)>> =
    std::sync::OnceLock::new();

fn version_cache() -> &'static std::sync::Mutex<(String, Option<String>, u64)> {
    VERSION_CACHE.get_or_init(|| std::sync::Mutex::new((String::new(), None, 0)))
}

/// `getLatestVersionCached` (`route.js:51-60`): serve the cached
/// value while it is fresh (same URL, within TTL); otherwise fetch,
/// caching only successful lookups.
pub async fn get_latest_version_cached_from_url(
    client: &reqwest::Client,
    url: &str,
) -> Option<String> {
    {
        let cache = version_cache().lock().unwrap_or_else(|p| p.into_inner());
        if cache.0 == url
            && let Some(v) = &cache.1
            && now_ms().saturating_sub(cache.2) < VERSION_CACHE_TTL_MS
        {
            return Some(v.clone());
        }
    }
    let latest = fetch_latest_version_from_url(client, url).await;
    if let Some(v) = &latest {
        let mut cache = version_cache().lock().unwrap_or_else(|p| p.into_inner());
        *cache = (url.to_string(), Some(v.clone()), now_ms());
    }
    latest
}

/// GET handler (`route.js:62-69`): `{ currentVersion, latestVersion,
/// hasUpdate }` — `hasUpdate` is `compareVersions(latest, current)
/// > 0`, false when the lookup fails.
pub async fn get_version_with(
    client: &reqwest::Client,
    package: &str,
    current_version: &str,
) -> Value {
    let latest = get_latest_version_cached_from_url(
        client,
        &format!("https://registry.npmjs.org/{package}/latest"),
    )
    .await;
    let has_update = latest
        .as_ref()
        .is_some_and(|l| compare_versions(l.clone(), current_version.to_string()) > 0);
    json!({
        "currentVersion": current_version,
        "latestVersion": latest,
        "hasUpdate": has_update,
    })
}

/// GET handler with a default client (npm registry, `9router`).
pub async fn get_version(current_version: &str) -> Value {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    get_version_with(&client, NPM_PACKAGE_NAME, current_version).await
}

/// Port of `compareVersions` (`src/app/api/version/route.js:33`).
///
/// Compares two dot-separated version strings numerically, component by
/// component, over the first three components. Returns 1, -1, or 0.
/// `undefined`/`NaN` components behave like JS `Number()` + comparisons:
/// `NaN > x` and `NaN < x` are both false, so the loop continues.
/// Bound as the extra native export `compareVersions` (not part of the
/// original module's public API — `route.js` keeps it private). Verified by
/// reading only; `record` cannot reach it because it is not exported.
pub fn compare_versions(a: String, b: String) -> i32 {
    let pa: Vec<f64> = a.split('.').map(js_number).collect();
    let pb: Vec<f64> = b.split('.').map(js_number).collect();
    for i in 0..3 {
        let (x, y) = (
            pa.get(i).copied().unwrap_or(f64::NAN),
            pb.get(i).copied().unwrap_or(f64::NAN),
        );
        if x > y {
            return 1;
        }
        if x < y {
            return -1;
        }
    }
    0
}

/// JS `Number(str)`: trims whitespace, empty → 0, parses a leading numeric
/// prefix like `Number.parseFloat` would NOT — `Number("1abc")` is NaN.
/// For version strings produced by semver this is plain `f64` parsing.
fn js_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    // JS Number is case-sensitive about the infinity literals; Rust's
    // f64 parse accepts "inf"/"infinity" in any case — reject the
    // non-JS spellings (exact "Infinity"/"±Infinity" still parse below).
    let is_js_inf = matches!(t, "Infinity" | "+Infinity" | "-Infinity");
    if !is_js_inf && (t.eq_ignore_ascii_case("inf") || t.eq_ignore_ascii_case("infinity")) {
        return f64::NAN;
    }
    // Number() accepts "0x..", "1e3", "Infinity", signs; fall back to NaN.
    if let Ok(v) = t.parse::<f64>() {
        return v;
    }
    // JS Number also accepts hex integers.
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X"))
        && let Ok(v) = i64::from_str_radix(hex, 16)
    {
        return v as f64;
    }
    f64::NAN
}

// ===== process control seam (`rust/version-shutdown`,
// `rust/api-shutdown`) =====
// The shutdown routes kill sibling processes and exit the server
// (the routes' `setTimeout(() => process.exit(0), 500)`). That IO
// lives behind the `ProcessRunner` trait: the real implementation
// shells out only to fixed system binaries (`kill`/`taskkill`,
// `ps` on unix) with
// validated numeric PIDs — never to caller-supplied commands, and
// never to Node. Tests inject a fake; the no-arg handlers use the
// real runner.

/// Process control behind the shutdown handlers.
pub trait ProcessRunner {
    /// Kill sibling app processes (`killAppProcesses`), best effort.
    /// Returns the PIDs signalled.
    fn kill_app_processes(&self) -> Vec<i64>;
    /// Schedule this process's exit after `delay_ms` (detached
    /// thread, like `setTimeout(() => process.exit(0), ms)`).
    fn schedule_exit(&self, delay_ms: u64);
}

/// `DATA_DIR` for the MITM pid file (`appUpdater.js` `getDataDir`):
/// `DATA_DIR` env, else `~/.9router` (`%USERPROFILE%\.9router` on
/// Windows, where HOME is usually unset).
fn pid_data_dir() -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("DATA_DIR")
        && !dir.is_empty()
    {
        return std::path::PathBuf::from(dir);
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

fn parse_pid(s: &str) -> Option<i64> {
    let t = s.trim();
    if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
        t.parse().ok()
    } else {
        None
    }
}

fn kill_pid(pid: i64) {
    // Fixed binary, validated numeric arg only. Windows has no
    // `kill`; mirror `cli::utils::kill_pid_core` (`taskkill /F /T
    // /PID`, tree-kill like the oracle) vs unix `kill -9`.
    #[cfg(windows)]
    let mut cmd = {
        let mut c = std::process::Command::new("taskkill");
        c.args(["/F", "/T", "/PID", &pid.to_string()]);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = std::process::Command::new("kill");
        c.args(["-9", &pid.to_string()]);
        c
    };
    let _ = cmd
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// The real `ProcessRunner`. The MITM pid-file kill works on every
/// platform (`kill` / `taskkill`); the sibling-process scan is
/// unix-only (`ps aux`, skipped on Windows).
pub struct RealProcessRunner;

impl ProcessRunner for RealProcessRunner {
    fn kill_app_processes(&self) -> Vec<i64> {
        let mut killed: Vec<i64> = Vec::new();
        // MITM server by pid file (may run as admin/sudo).
        let pid_file = pid_data_dir().join("mitm").join(".mitm.pid");
        if let Ok(text) = std::fs::read_to_string(&pid_file)
            && let Some(pid) = parse_pid(&text)
        {
            kill_pid(pid);
            killed.push(pid);
            let _ = std::fs::remove_file(&pid_file);
        }
        // Sibling app processes via `ps aux` (JS `collectAppPids`).
        if !cfg!(windows) {
            let out = std::process::Command::new("ps").arg("aux").output();
            if let Ok(out) = out {
                let text = String::from_utf8_lossy(&out.stdout);
                let self_pid = std::process::id() as i64;
                for line in text.lines() {
                    let lower = line.to_lowercase();
                    let is_app = lower.contains("9router")
                        || lower.contains("next-server")
                        || lower.contains("cloudflared")
                        || lower.contains("/bin/app/")
                        || lower.contains("tray_darwin")
                        || lower.contains("tray_linux");
                    if !is_app {
                        continue;
                    }
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    if let Some(pid) = parts.get(1).and_then(|p| parse_pid(p))
                        && pid != self_pid
                        && !killed.contains(&pid)
                    {
                        kill_pid(pid);
                        killed.push(pid);
                    }
                }
            }
        }
        if !killed.is_empty() {
            // JS `PROCESS_WAIT_MS` (1500ms) after killing.
            std::thread::sleep(std::time::Duration::from_millis(1500));
        }
        killed
    }

    fn schedule_exit(&self, delay_ms: u64) {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            std::process::exit(0);
        });
    }
}

/// Fake `ProcessRunner` for tests: records calls, never kills
/// or exits.
#[derive(Default)]
pub struct FakeProcessRunner {
    pub kills: std::sync::Mutex<Vec<i64>>,
    pub exits: std::sync::Mutex<Vec<u64>>,
}

impl ProcessRunner for FakeProcessRunner {
    fn kill_app_processes(&self) -> Vec<i64> {
        self.kills
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(-1);
        vec![-1]
    }

    fn schedule_exit(&self, delay_ms: u64) {
        self.exits
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(delay_ms);
    }
}

// ===== `rust/version-shutdown` (micro-crate `version-shutdown`) =====
// Core ported from `src/app/api/version/shutdown/route.js`
// (success body); the POST handler kills sibling processes and
// schedules the exit behind the `ProcessRunner` seam.

/// Success body (`route.js:10`).
pub fn version_shutdown_success_body() -> Value {
    json!({"success": true, "message": "Shutting down for manual update..."})
}

/// POST handler (`route.js:9-14`) with an injected runner: kill
/// sibling processes (best effort), schedule exit in 500ms, return
/// the success body.
pub async fn post_version_shutdown_with(runner: &dyn ProcessRunner) -> Result<Value, String> {
    let _ = runner.kill_app_processes();
    runner.schedule_exit(500);
    Ok(json!({
        "status": 200,
        "headers": {},
        "body": version_shutdown_success_body(),
    }))
}

/// POST handler with the real runner.
pub async fn post_version_shutdown() -> Result<Value, String> {
    post_version_shutdown_with(&RealProcessRunner).await
}

// ===== `rust/version-update` (micro-crate `version-update`) =====
// Gate + bodies ported from `src/app/api/version/update/route.js`
// (production-only check), kept as oracle parity helpers. The POST
// handler itself is NOT ported: it spawned the Node updater, which
// the in-process Rust updater (`misc_routes::apply_update` in the
// server crate) replaces; the live `/api/version/update` route
// never calls into this module.

/// Gate (`route.js:5`): only `"production"` may update.
pub fn update_gate(node_env: &str) -> Result<(), (u16, Value)> {
    if node_env != "production" {
        return Err((
            403,
            json!({"success": false, "message": "Update is only available in production build (9router CLI)"}),
        ));
    }
    Ok(())
}

/// Success body (`route.js:17`).
pub fn update_success_body() -> Value {
    json!({"success": true, "message": "Updater started. This app will exit shortly."})
}

// ===== `rust/api-shutdown` (micro-crate `api-shutdown`) =====
// Gate + bodies ported from `src/app/api/shutdown/route.js`
// (production ban + Bearer secret check); the POST handler schedules
// the exit behind the `ProcessRunner` seam.

/// Gate verdict: `Ok(())` may shut down; `Err((status, body))` is
/// the rejection (`route.js:5-14`). Env/headers are parameters.
pub fn shutdown_gate(
    node_env: &str,
    secret: Option<&str>,
    authorization: Option<&str>,
) -> Result<(), (u16, Value)> {
    if node_env == "production" {
        return Err((
            403,
            json!({"success": false, "message": "Not allowed in production"}),
        ));
    }
    match secret {
        None => Err((401, json!({"success": false, "message": "Unauthorized"}))),
        Some(s) => {
            let expected = format!("Bearer {s}");
            if authorization == Some(expected.as_str()) {
                Ok(())
            } else {
                Err((401, json!({"success": false, "message": "Unauthorized"})))
            }
        }
    }
}

/// Success body (`route.js:15`).
pub fn shutdown_success_body() -> Value {
    json!({"success": true, "message": "Shutting down..."})
}

/// POST handler (`route.js:5-19`) with an injected runner: the
/// production ban + Bearer-secret gate, then schedule exit in 500ms
/// and return the success body. Gate failures return the rejection
/// envelope as the `Ok` value.
pub async fn post_shutdown_with(
    runner: &dyn ProcessRunner,
    node_env: &str,
    secret: Option<&str>,
    authorization: Option<&str>,
) -> Result<Value, String> {
    if let Err((status, body)) = shutdown_gate(node_env, secret, authorization) {
        return Ok(json!({ "status": status, "body": body }));
    }
    runner.schedule_exit(500);
    Ok(json!({
        "status": 200,
        "headers": {},
        "body": shutdown_success_body(),
    }))
}

/// POST handler with the real runner. Without a request there is no
/// `Authorization` header to check, so this always answers the
/// gate's 401 (or 403 in production) — the live route must call
/// `post_shutdown_with` with the request's header.
pub async fn post_shutdown() -> Result<Value, String> {
    let node_env = std::env::var("NODE_ENV").unwrap_or_default();
    let secret = std::env::var("SHUTDOWN_SECRET")
        .ok()
        .filter(|v| !v.is_empty());
    post_shutdown_with(&RealProcessRunner, &node_env, secret.as_deref(), None).await
}
