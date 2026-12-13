//! `/api/tunnel/*` route handlers.
//!
//! Oracles (9router JS):
//! - `js/9router/src/app/api/tunnel/status/route.js`
//! - `js/9router/src/app/api/tunnel/enable/route.js`
//! - `js/9router/src/app/api/tunnel/disable/route.js`
//! - `js/9router/src/app/api/tunnel/tailscale-check/route.js`
//! - `js/9router/src/app/api/tunnel/tailscale-enable/route.js`
//! - `js/9router/src/app/api/tunnel/tailscale-disable/route.js`
//! - `js/9router/src/app/api/tunnel/tailscale-install/route.js`
//!
//! Status/disable/tailscale-check are wired to real state/probes.
//! Cloudflare `enable` spawns cloudflared (downloading it from the
//! oracle GitHub release URL when absent, `cloudflared.js
//! ensureCloudflared`), captures the trycloudflare URL from fresh
//! log output, and cleans up the child/pid on failure. Tailscale `enable`/`install` are wired
//! through `openproxy_gateway::tailscale` (daemon + funnel / install) with
//! oracle-shaped responses; install returns an SSE body (done/error frames)
//! but without intermediate progress because the gateway install has no
//! progress callback (ponytail: add a streaming install when gateway exposes
//! progress). Tailscale enable skips the JS login/provision/health-wait
//! orchestration that lacks a public gateway API and surfaces those failures
//! as 500 `{error}` instead (ponytail: wire full login+cert+health once
//! gateway exports them).

use axum::{
    extract::State,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Json, Response},
};
use openproxy_gateway::tailscale as gw_ts;
use serde_json::{json, Value};

use crate::AppState;

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error": msg}))).into_response()
}

fn settings_flag(settings: &Value, key: &str) -> bool {
    // Oracle: `settings.<key> === true`.
    settings.get(key) == Some(&Value::Bool(true))
}

fn settings_string(settings: &Value, key: &str) -> String {
    settings
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// Oracle `getTunnelStatus()` when no tunnel can be running: mirrors
/// `js/9router/src/lib/tunnel/cloudflare/manager.js` — `enabled` is
/// `settingsEnabled && running`, and the PID probe is skipped (running
/// false) whenever the settings flag is off. `running` is pid-file
/// liveness of the cloudflared this server spawned; a stale
/// settings flag says enabled; the flag itself is still reported.
fn tunnel_state_path_dir(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("tunnel").join("state.json")
}
fn load_tunnel_state_dir(data_dir: &std::path::Path) -> Value {
    std::fs::read_to_string(tunnel_state_path_dir(data_dir))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null)
}
fn save_tunnel_state_dir(data_dir: &std::path::Path, v: &Value) {
    let p = tunnel_state_path_dir(data_dir);
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&p, serde_json::to_vec_pretty(v).unwrap_or_default());
}
fn generate_short_id() -> String {
    const CHARS: &[u8] = b"abcdefghijklmnpqrstuvwxyz23456789";
    // deterministic-ish random from time+pid (no rand dep) — ponytail: use CSPRNG.
    let seed = format!(
        "{}:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        std::process::id()
    );
    let mut out = String::new();
    let mut h: u64 = 1469598103934665603;
    for b in seed.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(1099511628211);
    }
    for i in 0..6u64 {
        let mut x = h ^ (i.wrapping_mul(0x9e3779b97f4a7c15));
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51afd7ed558ccd);
        x ^= x >> 33;
        out.push(CHARS[(x as usize) % CHARS.len()] as char);
    }
    out
}

fn tunnel_status(data_dir: &std::path::Path, settings: &Value, running: bool) -> Value {
    let settings_enabled = settings_flag(settings, "tunnelEnabled");
    let url = if settings_enabled {
        settings_string(settings, "tunnelUrl")
    } else {
        String::new()
    };
    let ts = load_tunnel_state_dir(data_dir);
    let short_id = ts
        .get("shortId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let public_url = if !short_id.is_empty() {
        format!("https://r{short_id}.abc-tunnel.us")
    } else {
        String::new()
    };
    json!({
        "enabled": settings_enabled && running && !url.is_empty(),
        "settingsEnabled": settings_enabled,
        "tunnelUrl": url,
        "shortId": short_id,
        "publicUrl": public_url,
        "running": running,
    })
}

/// Oracle `getTailscaleStatus()` when no funnel can be running: mirrors
/// `js/9router/src/lib/tunnel/tailscale/manager.js` — probes are skipped
/// when disabled, and `enabled` is `settingsEnabled && running`.
fn tailscale_status(settings: &Value) -> Value {
    let settings_enabled = settings_flag(settings, "tailscaleEnabled");
    json!({
        "enabled": false,
        "settingsEnabled": settings_enabled,
        "tunnelUrl": if settings_enabled { settings_string(settings, "tailscaleUrl") } else { String::new() },
        "running": false,
        "loggedIn": false,
    })
}

// ---- handlers -----------------------------------------------------------------

/// GET /api/tunnel/status
pub async fn status_get(State(state): State<AppState>) -> Response {
    let settings = match state.store.get_settings() {
        Ok(s) => s,
        Err(_) => return err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to load settings"),
    };
    let pid_path = state.data_dir_or_default().join("tunnel.pid");
    let running = std::fs::read_to_string(&pid_path)
        .ok()
        .and_then(|t| t.trim().parse::<i64>().ok())
        .is_some_and(cf_pid_alive);
    Json(json!({
        "tunnel": tunnel_status(&state.data_dir_or_default(), &settings, running),
        "tailscale": tailscale_status(&settings),
        // Oracle `getDownloadStatus()` initial/resting shape.
        "download": {"downloading": false, "progress": 0},
    }))
    .into_response()
}

fn cloudflared_bin(state: &AppState) -> Option<std::path::PathBuf> {
    let cand = state
        .data_dir_or_default()
        .join("bin")
        .join(if cfg!(windows) {
            "cloudflared.exe"
        } else {
            "cloudflared"
        });
    if cand.is_file() {
        return Some(cand);
    }
    None
}

/// Bounded subprocess probe (which/kill/tasklist/tar): no probe
/// may wedge a handler or buffer unbounded output.
fn probe_capped(
    program: &str,
    args: &[String],
    timeout: std::time::Duration,
) -> Option<openproxy_gateway::proc_util::CmdOut> {
    openproxy_gateway::proc_util::run_capped(
        program,
        args,
        None,
        timeout,
        openproxy_gateway::proc_util::DEFAULT_OUTPUT_CAP,
        None,
    )
    .ok()
}

fn find_on_path_tunnel(name: &str) -> Option<String> {
    let out = probe_capped(
        if cfg!(windows) { "where" } else { "which" },
        &[name.to_string()],
        std::time::Duration::from_secs(10),
    )?;
    if !out.success {
        return None;
    }
    let s = &out.stdout;
    let first = s.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        None
    } else {
        Some(first.to_string())
    }
}
fn cf_pid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    #[cfg(windows)]
    {
        probe_capped(
            "tasklist",
            &[
                "/FI".to_string(),
                format!("PID eq {pid}"),
                "/FO".to_string(),
                "CSV".to_string(),
                "/NH".to_string(),
            ],
            std::time::Duration::from_secs(10),
        )
        .is_some_and(|o| o.stdout.contains(&pid.to_string()))
    }
    #[cfg(not(windows))]
    {
        probe_capped(
            "kill",
            &["-0".to_string(), pid.to_string()],
            std::time::Duration::from_secs(10),
        )
        .is_some_and(|o| o.success || o.stderr.contains("Operation not permitted"))
    }
}

/// `ensureCloudflared`: download the platform
/// asset from the oracle GitHub release URL into `{data_dir}/bin`,
/// verify >1MB, chmod +x (extract .tgz on macOS). `CLOUDFLARED_BIN`
/// env overrides discovery (tests); `TUNNEL_NO_DOWNLOAD=1` disables
/// the download for an honest error instead.
async fn ensure_cloudflared(state: &AppState) -> Result<std::path::PathBuf, String> {
    if let Ok(p) = std::env::var("CLOUDFLARED_BIN") {
        let p = std::path::PathBuf::from(p);
        if p.is_file() {
            return Ok(p);
        }
    }
    if let Some(b) = cloudflared_bin(state) {
        return Ok(b);
    }
    if let Some(p) = find_on_path_tunnel("cloudflared") {
        return Ok(std::path::PathBuf::from(p));
    }
    let url = openproxy_gateway::tunnel_cloudflare::get_download_url(platform_str(), arch_str())?;
    if std::env::var("TUNNEL_NO_DOWNLOAD").is_ok_and(|v| v == "1") {
        return Err(format!("cloudflared not installed (download: {url})"));
    }
    let bin_dir = state.data_dir_or_default().join("bin");
    std::fs::create_dir_all(&bin_dir).map_err(|e| e.to_string())?;
    let dest = bin_dir.join(if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    });
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;
    let mut resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("cloudflared download failed ({url}): {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "cloudflared download failed: HTTP {} ({url})",
            resp.status()
        ));
    }
    // Bounded body: stream chunks under a hard cap instead of
    // buffering an unbounded download into memory.
    const MAX_DOWNLOAD_BYTES: usize = 256 * 1024 * 1024;
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_DOWNLOAD_BYTES as u64)
    {
        return Err(format!(
            "cloudflared download too large (>{MAX_DOWNLOAD_BYTES} bytes) — refusing"
        ));
    }
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("cloudflared download failed: {e}"))?
    {
        if bytes.len() + chunk.len() > MAX_DOWNLOAD_BYTES {
            return Err(format!(
                "cloudflared download too large (>{MAX_DOWNLOAD_BYTES} bytes) — refusing"
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() < 1_000_000 {
        return Err(format!(
            "cloudflared download too small ({} bytes) — refusing",
            bytes.len()
        ));
    }
    if url.ends_with(".tgz") {
        let tmp = bin_dir.join("cloudflared.tgz");
        std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
        let out = probe_capped(
            "tar",
            &[
                "-xzf".to_string(),
                tmp.to_string_lossy().into_owned(),
                "-C".to_string(),
                bin_dir.to_string_lossy().into_owned(),
            ],
            std::time::Duration::from_secs(120),
        )
        .ok_or_else(|| "extract cloudflared.tgz: failed to run tar".to_string())?;
        let _ = std::fs::remove_file(&tmp);
        if !out.success || !dest.is_file() {
            return Err("extract cloudflared.tgz failed".to_string());
        }
    } else {
        let tmp = bin_dir.join("cloudflared.tmp");
        std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &dest).map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755));
    }
    Ok(dest)
}

/// POST /api/tunnel/enable — oracle enableTunnel: reuse if running+healthy,
/// else spawn cloudflared quick tunnel, register URL, persist
/// settings. Binary discovery: CLOUDFLARED_BIN, {data_dir}/bin,
/// PATH, else oracle GitHub download.
/// Serializes tunnel mutations: concurrent enable calls must not
/// double-spawn cloudflared (pid file last-writer-wins would leak
/// the other process), and disable must not race a half-started
/// enable. Tailscale mutations get their own lock so a long
/// install does not block cloudflare operations.
static CF_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));
static TS_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

pub async fn enable_post(State(state): State<AppState>) -> Response {
    let _guard = CF_LOCK.lock().await;
    let bin = match ensure_cloudflared(&state).await {
        Ok(b) => b,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    // Reuse existing tunnel if pid alive and settings enabled with url.
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let pid_path = state.data_dir_or_default().join("tunnel.pid");
    let existing_pid: Option<i64> = std::fs::read_to_string(&pid_path)
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .filter(|&p| cf_pid_alive(p));
    let existing_url = settings_string(&settings, "tunnelUrl");
    if existing_pid.is_some() && !existing_url.is_empty() {
        return Json(json!({"success": true, "tunnelUrl": existing_url, "alreadyRunning": true}))
            .into_response();
    }
    // Spawn quick tunnel on PORT env or 20128.
    let port = std::env::var("PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(20128);
    let log_path = state.data_dir_or_default().join("cloudflared.log");
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // Truncate: only this spawn's output may yield the tunnel URL.
    let log_file = match std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&log_path)
    {
        Ok(f) => f,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    drop(log_file);
    let mut cmd = std::process::Command::new(&bin);
    cmd.args([
        "tunnel",
        "--url",
        &format!("http://127.0.0.1:{port}"),
        "--no-autoupdate",
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    openproxy_gateway::proc_util::own_process_group(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Failed to spawn cloudflared: {e}"),
            );
        }
    };
    // Disk-bounded cloudflared.log: drained/truncated by
    // proc_util instead of an unbounded append fd. Chunks are
    // flushed promptly, so the URL poll below still sees them.
    openproxy_gateway::proc_util::drain_to_bounded_log(
        child.stdout.take(),
        child.stderr.take(),
        log_path.clone(),
        openproxy_gateway::proc_util::MAX_SIDECAR_LOG_BYTES,
        openproxy_gateway::proc_util::SIDECAR_LOG_KEEP_BYTES,
    );
    let pid = child.id() as i64;
    let _ = std::fs::write(&pid_path, pid.to_string());
    // Poll log for tunnel URL (trycloudflare.com) up to ~20s.
    let mut tunnel_url = String::new();
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        // Bounded head read: the URL is printed early; a spewing
        // cloudflared must not make each poll read an ever-growing
        // log into memory.
        let text = openproxy_gateway::proc_util::read_head_capped(&log_path, 1024 * 1024);
        if let Some(u) = find_trycloudflare_url(&text) {
            tunnel_url = u;
            break;
        }
        if let Some(_st) = child.try_wait().ok().flatten() {
            break;
        }
    }
    if tunnel_url.is_empty() {
        openproxy_gateway::proc_util::kill_child_tree(&mut child, true);
        let _ = child.wait();
        let _ = std::fs::remove_file(&pid_path);
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "cloudflared did not produce a tunnel URL — see cloudflared.log",
        );
    }
    // Persist shortId/state + register with worker (best-effort), then settings.
    let data_dir = state.data_dir_or_default();
    let existing = load_tunnel_state_dir(&data_dir);
    let short_id = existing
        .get("shortId")
        .and_then(Value::as_str)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .unwrap_or_else(generate_short_id);
    save_tunnel_state_dir(
        &data_dir,
        &json!({"shortId": short_id, "tunnelUrl": tunnel_url}),
    );
    let worker = std::env::var("TUNNEL_WORKER_URL")
        .ok()
        .filter(|x| !x.trim().is_empty())
        .unwrap_or_else(|| "https://abc-tunnel.us".to_string());
    if let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    {
        let payload = json!({"shortId": short_id, "tunnelUrl": tunnel_url});
        let _ = client
            .post(format!(
                "{}/api/tunnel/register",
                worker.trim_end_matches('/')
            ))
            .header("Content-Type", "application/json")
            .json(&payload)
            .send()
            .await;
    }
    let _ = state
        .store
        .update_settings(&json!({"tunnelEnabled": true, "tunnelUrl": tunnel_url}));
    // Detached daemon, reaped on exit (no zombie).
    openproxy_gateway::proc_util::reap_detached(child);
    let public_url = format!("https://r{}.abc-tunnel.us", short_id);
    Json(json!({"success": true, "tunnelUrl": tunnel_url, "shortId": short_id, "publicUrl": public_url})).into_response()
}

fn platform_str() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(windows) {
        "win32"
    } else {
        "linux"
    }
}
fn arch_str() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    }
}
fn find_trycloudflare_url(text: &str) -> Option<String> {
    for token in text.split(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '`') {
        let t = token.trim_end_matches(['.', ',', ')', ']']);
        if t.starts_with("https://") && t.contains("trycloudflare.com") {
            return Some(t.to_string());
        }
    }
    None
}

/// POST /api/tunnel/disable — oracle
/// `js/9router/src/lib/tunnel/cloudflare/manager.js:disableTunnel`:
/// cancel, kill cloudflared (pid file), persist
/// {tunnelEnabled:false, tunnelUrl:""}.
pub async fn disable_post(State(state): State<AppState>) -> Response {
    let _guard = CF_LOCK.lock().await;
    let data_dir = state.data_dir_or_default();
    let pid_path = data_dir.join("tunnel.pid");
    if let Ok(text) = std::fs::read_to_string(&pid_path) {
        if let Ok(pid) = text.trim().parse::<i64>() {
            if pid > 1 {
                // TERM the whole tree, grace, then KILL whatever
                // ignored TERM (leader or grandchild).
                openproxy_gateway::proc_util::kill_process_tree(pid as u32, false);
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                openproxy_gateway::proc_util::kill_process_tree(pid as u32, true);
            }
        }
        let _ = std::fs::remove_file(&pid_path);
    }
    // Clear tunnelUrl in state file, keep shortId (oracle disableTunnel).
    let ts = load_tunnel_state_dir(&data_dir);
    let short_id = ts
        .get("shortId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    save_tunnel_state_dir(
        &data_dir,
        &json!({"shortId": short_id, "tunnelUrl": Value::Null}),
    );
    let _ = state
        .store
        .update_settings(&json!({"tunnelEnabled": false, "tunnelUrl": ""}));
    Json(json!({"success": true})).into_response()
}

/// GET /api/tunnel/tailscale-check — oracle probes binary/daemon/login
/// via gateway tailscale module (real `which`/status probes).
pub async fn tailscale_check_get() -> Response {
    let installed = openproxy_gateway::tailscale::is_tailscale_installed()
        .unwrap_or(Value::Null)
        .as_bool()
        .unwrap_or(false);
    let platform = if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(windows) {
        "win32"
    } else {
        "linux"
    };
    let brew_available = if platform == "darwin" {
        probe_capped(
            "which",
            &["brew".to_string()],
            std::time::Duration::from_secs(10),
        )
        .is_some_and(|o| o.success)
    } else {
        false
    };
    let system_daemon = openproxy_gateway::tailscale::is_system_daemon_running()
        .unwrap_or(Value::Null)
        .as_bool()
        .unwrap_or(false);
    let alive = openproxy_gateway::tailscale::is_daemon_alive()
        .unwrap_or(Value::Null)
        .as_bool()
        .unwrap_or(false);
    // custom daemon = TUN-mode daemon alive (proxy for the JS custom-socket probe)
    let custom_daemon = alive;
    let daemon_running = custom_daemon || system_daemon;
    let logged_in = if daemon_running {
        openproxy_gateway::tailscale::get_tailscale_status()
            .await
            .ok()
            .and_then(|v| v.get("loggedIn").and_then(Value::as_bool))
            .unwrap_or(false)
    } else {
        false
    };
    Json(json!({
        "installed": installed, "loggedIn": logged_in, "platform": platform,
        "brewAvailable": brew_available, "daemonRunning": daemon_running,
        "customDaemonRunning": custom_daemon, "systemDaemonRunning": system_daemon,
        "hasCachedPassword": false,
    }))
    .into_response()
}

/// POST /api/tunnel/tailscale-enable — oracle `enableTailscale()`:
/// `startDaemonWithPassword("")`, then `startFunnel(20128)`; funnelNotEnabled
/// returns `{success:false,funnelNotEnabled:true,enableUrl}`; on tunnelUrl
/// persist `{tailscaleEnabled:true,tailscaleUrl}` and return
/// `{success:true,tunnelUrl}`; errors → 500 `{error}`. The JS login retry,
/// cert provisioning and health-wait steps have no public gateway API, so
/// they surface as the 500 error instead (ponytail: revisit once exported).
pub async fn tailscale_enable_post(State(state): State<AppState>) -> Response {
    let _guard = TS_LOCK.lock().await;
    match gw_ts::start_daemon_with_password(json!("")).await {
        Ok(_) => {}
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
    let result = match gw_ts::start_funnel(json!({"port": 20128})).await {
        Ok(v) => v,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    if result.get("funnelNotEnabled") == Some(&Value::Bool(true)) {
        return Json(json!({
            "success": false,
            "funnelNotEnabled": true,
            "enableUrl": result.get("enableUrl").and_then(Value::as_str).unwrap_or(""),
        }))
        .into_response();
    }
    let tunnel_url = result
        .get("tunnelUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if tunnel_url.is_empty() {
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Tailscale funnel did not return a tunnel URL",
        );
    }
    let _ = state
        .store
        .update_settings(&json!({"tailscaleEnabled": true, "tailscaleUrl": tunnel_url}));
    Json(json!({"success": true, "tunnelUrl": tunnel_url})).into_response()
}

/// POST /api/tunnel/tailscale-disable — oracle
/// `js/9router/src/lib/tunnel/tailscale/manager.js:disableTailscale`:
/// cancel + stop funnel + persist {tailscaleEnabled:false, tailscaleUrl:""}.
pub async fn tailscale_disable_post(State(state): State<AppState>) -> Response {
    let _guard = TS_LOCK.lock().await;
    // Best-effort funnel stop via gateway (no-op if binary/socket missing).
    let _ = openproxy_gateway::tailscale::disable_tailscale(&mut String::new()).await;
    let _ = state
        .store
        .update_settings(&json!({"tailscaleEnabled": false, "tailscaleUrl": ""}));
    Json(json!({"success": true})).into_response()
}

/// POST /api/tunnel/tailscale-install — oracle SSE install:
/// body.sudoPassword required when !windows && !brew (400 JSON). Calls
/// `installTailscale(sudoPassword, shortId, onProgress)` and streams
/// `progress`/`done`/`error` events. Rust wires the gate + gateway install
/// (no progress callback) and emits a final `done` or `error` SSE frame,
/// preserving event names and the oracle error-shape mapping (ponytail: add
/// progress streaming when gateway exposes a callback).
pub async fn tailscale_install_post(body: axum::body::Bytes) -> Response {
    let _guard = TS_LOCK.lock().await;
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let platform = if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(windows) {
        "win32"
    } else {
        "linux"
    };
    let brew_available = if platform == "darwin" {
        probe_capped(
            "which",
            &["brew".to_string()],
            std::time::Duration::from_secs(10),
        )
        .is_some_and(|o| o.success)
    } else {
        false
    };
    let needs_password = !cfg!(windows) && !brew_available;
    let sudo_password = body
        .get("sudoPassword")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if needs_password && sudo_password.trim().is_empty() {
        let (status, payload) = gw_ts::sudo_required_body();
        return (
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
            Json(payload),
        )
            .into_response();
    }

    // JS uses shortId from tunnel state as hostname; gateway takes hostname.
    // We have no shortId generator in Rust, so pass empty to let tailscale pick.
    let result = gw_ts::install_tailscale(json!({
        "sudoPassword": sudo_password,
        "hostname": "",
    }))
    .await;

    let (event, data) = match result {
        Ok(v) => {
            let auth_url = v.get("authUrl").and_then(Value::as_str);
            ("done", gw_ts::install_done_data(auth_url))
        }
        Err(e) => ("error", json!({"error": gw_ts::install_error_message(&e)})),
    };
    let frame = gw_ts::sse_frame(event, &data);
    let mut resp = frame.into_response();
    resp.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    resp.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    resp.headers_mut().insert(
        axum::http::header::CONNECTION,
        HeaderValue::from_static("keep-alive"),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_status_disabled_shape_when_settings_absent() {
        let no_state = std::env::temp_dir().join(format!("op-no-state-{}", std::process::id()));
        let s = tunnel_status(&no_state, &json!({}), false);
        assert_eq!(s["enabled"], json!(false));
        assert_eq!(s["settingsEnabled"], json!(false));
        assert_eq!(s["tunnelUrl"], json!(""));
        assert_eq!(s["shortId"], json!(""));
        assert_eq!(s["publicUrl"], json!(""));
        assert_eq!(s["running"], json!(false));
    }

    #[test]
    fn tunnel_status_stale_enabled_flag_still_not_running() {
        // Settings flag on but no process was ever spawned: honest
        // settingsEnabled:true, running/enabled false, stored URL kept.
        let no_state = std::env::temp_dir().join(format!("op-no-state-{}", std::process::id()));
        let s = tunnel_status(
            &no_state,
            &json!({"tunnelEnabled": true, "tunnelUrl": "https://x.trycloudflare.com"}),
            false,
        );
        assert_eq!(s["settingsEnabled"], json!(true));
        assert_eq!(s["enabled"], json!(false));
        assert_eq!(s["running"], json!(false));
        assert_eq!(s["tunnelUrl"], json!("https://x.trycloudflare.com"));
        // Non-true flag values are not enabled.
        let s2 = tunnel_status(&no_state, &json!({"tunnelEnabled": "yes"}), false);
        assert_eq!(s2["settingsEnabled"], json!(false));
        assert_eq!(s2["tunnelUrl"], json!(""));
    }

    #[test]
    fn tailscale_status_disabled_shape() {
        let s = tailscale_status(&json!({}));
        assert_eq!(s["enabled"], json!(false));
        assert_eq!(s["settingsEnabled"], json!(false));
        assert_eq!(s["tunnelUrl"], json!(""));
        assert_eq!(s["running"], json!(false));
        assert_eq!(s["loggedIn"], json!(false));

        let on = tailscale_status(
            &json!({"tailscaleEnabled": true, "tailscaleUrl": "https://host.ts.net"}),
        );
        assert_eq!(on["settingsEnabled"], json!(true));
        assert_eq!(on["enabled"], json!(false));
        assert_eq!(on["tunnelUrl"], json!("https://host.ts.net"));
    }
}
