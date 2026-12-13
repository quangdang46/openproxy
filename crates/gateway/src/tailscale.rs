//! Pure cores ported from `src/lib/tunnel/tailscale/*`
//! (`config.js` health constants, `funnel status --json` ->
//! running verdict, install error/success shaping); exec probes
//! run via `std::process::Command` (argv arrays, no shell).

use serde_json::{Value, json};
use std::io::Write;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `HEALTH_CHECK` (`config.js:2-8`).
pub const HEALTH_INTERVAL_MS: i64 = 2000;
pub const HEALTH_TIMEOUT_MS: i64 = 180_000;
pub const HEALTH_ENABLE_TIMEOUT_MS: i64 = 20_000;
pub const HEALTH_FETCH_TIMEOUT_MS: i64 = 8000;
pub const HEALTH_DNS_TIMEOUT_MS: i64 = 3000;

/// `funnel status --json` -> running (`tailscale.js:165-172`):
/// any `AllowFunnel` key; parse failure → false.
pub fn funnel_running(stdout: &str) -> bool {
    match serde_json::from_str::<Value>(stdout) {
        Ok(v) => v
            .get("AllowFunnel")
            .and_then(Value::as_object)
            .is_some_and(|o| !o.is_empty()),
        Err(_) => false,
    }
}

/// Install-route SSE framing (`tailscale-install/route.js:44`):
/// `event: {event}\ndata: {json}\n\n`.
pub fn sse_frame(event: &str, data: &Value) -> String {
    format!(
        "event: {event}\ndata: {}\n\n",
        serde_json::to_string(data).unwrap_or_else(|_| "null".to_string())
    )
}

/// Install error mapping (`tailscale-install/route.js:56-60`):
/// incorrect-password messages collapse to `"Wrong sudo password"`.
pub fn install_error_message(message: &str) -> String {
    if message.contains("incorrect password") || message.contains("Sorry") {
        "Wrong sudo password".to_string()
    } else {
        message.to_string()
    }
}

/// Missing-sudo rejection (`tailscale-install/route.js:22-27`).
pub fn sudo_required_body() -> (u16, Value) {
    (400, json!({"error": "Sudo password is required"}))
}

/// Install-done event data (`tailscale-install/route.js:52`).
pub fn install_done_data(auth_url: Option<&str>) -> Value {
    json!({"success": true, "authUrl": auth_url.map(|u| json!(u)).unwrap_or(Value::Null)})
}

// ---- exec/fs probe helpers (argv arrays; no shell interpolation) -------------

struct SvcState {
    cancelled: bool,
    spawn_in_progress: bool,
    last_restart_at: i64,
    active_local_port: Option<i64>,
}

/// Manager singleton (`manager.js:10-15`).
static SVC: Mutex<SvcState> = Mutex::new(SvcState {
    cancelled: false,
    spawn_in_progress: false,
    last_restart_at: 0,
    active_local_port: None,
});

pub(crate) fn set_cancelled(v: bool) {
    SVC.lock().unwrap().cancelled = v;
}
pub(crate) fn svc_cancelled() -> bool {
    SVC.lock().unwrap().cancelled
}
pub(crate) fn set_spawn_in_progress(v: bool) {
    SVC.lock().unwrap().spawn_in_progress = v;
}
pub(crate) fn set_active_local_port(p: i64) {
    SVC.lock().unwrap().active_local_port = Some(p);
}

/// `DATA_DIR` (`dataDir.js`): env override, else `~/.9router`
/// (Windows: `%APPDATA%\9router`). Probe path only — the JS getter
/// also mkdirs the configured dir; skipped here.
pub(crate) fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("DATA_DIR")
        && !d.is_empty()
    {
        return PathBuf::from(d);
    }
    // Windows usually has no HOME; `std::env::home_dir` falls back
    // to USERPROFILE there (settings-crate pattern). Without this
    // the %APPDATA%-missing fallback was cwd-relative on Windows.
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(std::env::home_dir);
    if cfg!(windows) {
        let base = std::env::var("APPDATA").unwrap_or_default();
        let root = if base.is_empty() {
            home.unwrap_or_default().join("AppData").join("Roaming")
        } else {
            PathBuf::from(base)
        };
        return root.join("9router");
    }
    match home {
        Some(home) => home.join(".9router"),
        None => PathBuf::from(".9router"),
    }
}

/// `os.platform()` spellings (`darwin`/`linux`/`win32`).
pub(crate) fn platform_js() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(windows) {
        "win32"
    } else {
        "linux"
    }
}

/// `EXTENDED_PATH` (`tailscale.js:288`).
fn extended_path() -> String {
    let base = std::env::var("PATH").unwrap_or_default();
    if cfg!(windows) {
        base
    } else {
        format!("/usr/local/bin:/opt/homebrew/bin:/usr/sbin:/usr/bin:/bin:/snap/bin:{base}")
    }
}

const UNIX_TAILSCALE_CANDIDATES: &[&str] = &[
    "/usr/local/bin/tailscale",
    "/opt/homebrew/bin/tailscale",
    "/usr/sbin/tailscale",
    "/usr/bin/tailscale",
    "/snap/bin/tailscale",
];
const WINDOWS_TAILSCALE_BIN: &str = "C:\\Program Files\\Tailscale\\tailscale.exe";
const SYSTEM_TAILSCALE_SOCKET: &str = "/var/run/tailscale/tailscaled.sock";

/// Sync bin probe (`fallbackBin` + `which tailscale`, `tailscale.js:48-69`).
pub(crate) fn tailscale_bin() -> Option<String> {
    let custom = data_dir().join("bin").join(if cfg!(windows) {
        "tailscale.exe"
    } else {
        "tailscale"
    });
    if custom.exists() {
        return Some(custom.to_string_lossy().into_owned());
    }
    if cfg!(windows) && Path::new(WINDOWS_TAILSCALE_BIN).exists() {
        return Some(WINDOWS_TAILSCALE_BIN.to_string());
    }
    if !cfg!(windows)
        && let Some(p) = UNIX_TAILSCALE_CANDIDATES
            .iter()
            .find(|p| Path::new(p).exists())
    {
        return Some(p.to_string());
    }
    let which = if cfg!(windows) { "where" } else { "which" };
    let out = Command::new(which)
        .arg("tailscale")
        .env("PATH", extended_path())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().next().unwrap_or("").trim();
    (!first.is_empty()).then(|| first.to_string())
}

pub(crate) fn custom_socket() -> PathBuf {
    data_dir().join("tailscale").join("tailscaled.sock")
}

/// `SOCKET_FLAG` (`tailscale.js:21`): separate argv entries, never joined
/// into a shell string.
pub(crate) fn custom_socket_args() -> Vec<String> {
    if cfg!(windows) {
        Vec::new()
    } else {
        vec![
            "--socket".to_string(),
            custom_socket().to_string_lossy().into_owned(),
        ]
    }
}

pub(crate) fn system_socket_args() -> Vec<String> {
    if cfg!(windows) {
        Vec::new()
    } else {
        vec!["--socket".to_string(), SYSTEM_TAILSCALE_SOCKET.to_string()]
    }
}

pub(crate) struct CmdOut {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
}

/// Run a command with argv arrays (no shell). ponytail: std `Command` has
/// no per-call timeout, so the JS 1.5–30s probe timeouts are dropped;
/// add a waiter thread if a hung daemon ever wedges a probe.
pub(crate) fn run_cmd(
    program: &str,
    args: &[String],
    stdin_data: Option<&str>,
) -> Result<CmdOut, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("PATH", extended_path())
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    if let Some(data) = stdin_data
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(data.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    Ok(CmdOut {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code(),
    })
}

pub(crate) fn ts_run(socket_args: &[String], args: &[&str]) -> Option<CmdOut> {
    let bin = tailscale_bin()?;
    let mut argv: Vec<String> = socket_args.to_vec();
    argv.extend(args.iter().map(|a| a.to_string()));
    run_cmd(&bin, &argv, None).ok()
}

/// `status --json` over one socket; parsed JSON or None.
pub(crate) fn ts_status_json(socket_args: &[String]) -> Option<Value> {
    let out = ts_run(socket_args, &["status", "--json"])?;
    if !out.success {
        return None;
    }
    serde_json::from_str(&out.stdout).ok()
}

fn status_logged_in(json: &Value) -> bool {
    json.get("BackendState").and_then(Value::as_str) == Some("Running")
        && json.pointer("/Self/Online").and_then(Value::as_bool) == Some(true)
}

/// Dual-socket logged-in probe (`probeStatusAsync`, `tailscale.js:138-148`):
/// custom socket first, then system socket.
pub(crate) fn logged_in_probe() -> bool {
    for socket_args in [custom_socket_args(), system_socket_args()] {
        if let Some(st) = ts_status_json(&socket_args) {
            return status_logged_in(&st);
        }
    }
    false
}

/// Authoritative single-socket probe (`isTailscaleLoggedInStrict`).
pub(crate) fn logged_in_strict() -> bool {
    ts_status_json(&custom_socket_args()).is_some_and(|st| status_logged_in(&st))
}

/// `funnel status --json` running verdict, strict (`isTailscaleRunningStrict`).
pub(crate) fn funnel_running_strict() -> bool {
    ts_run(&custom_socket_args(), &["funnel", "status", "--json"])
        .is_some_and(|o| o.success && funnel_running(&o.stdout))
}

/// Best-effort funnel reset (`stopFunnel`, `tailscale.js:838-842`).
pub(crate) fn stop_funnel_reset() {
    let _ = ts_run(&custom_socket_args(), &["funnel", "--bg", "reset"]);
}

fn auth_url_from_status() -> Option<String> {
    ts_status_json(&custom_socket_args())?
        .get("AuthURL")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn find_login_url(text: &str) -> Option<String> {
    let start = text.find("https://login.tailscale.com/")?;
    let url: String = text[start..]
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'')
        .collect();
    (!url.is_empty()).then_some(url)
}

/// `tailscale up` login capture (`startLogin` core, `tailscale.js:642-738`):
/// run once, take the auth URL from output/status. ponytail: no 15s poll
/// loop — `up` output is collected on exit; add polling if login URLs
/// start arriving after exit.
pub(crate) fn login_up(hostname: Option<&str>) -> Result<Value, String> {
    let bin = tailscale_bin().ok_or_else(|| "Tailscale not installed".to_string())?;
    if logged_in_probe() {
        return Ok(json!({"alreadyLoggedIn": true}));
    }
    let mut argv = custom_socket_args();
    argv.push("up".to_string());
    argv.push("--accept-routes".to_string());
    if let Some(h) = hostname.filter(|h| !h.is_empty()) {
        argv.push(format!("--hostname={h}"));
    }
    let out = run_cmd(&bin, &argv, None)?;
    let text = format!("{}{}", out.stdout, out.stderr);
    if let Some(url) = find_login_url(&text) {
        return Ok(json!({"authUrl": url}));
    }
    if logged_in_probe() {
        return Ok(json!({"alreadyLoggedIn": true}));
    }
    if let Some(url) = auth_url_from_status() {
        return Ok(json!({"authUrl": url}));
    }
    let trimmed = text.trim();
    Err(if trimmed.is_empty() {
        "tailscale up timed out without auth URL".to_string()
    } else {
        trimmed.to_string()
    })
}

/// `tailscale cert` provisioning (`provisionCert`, best-effort).
pub(crate) fn provision_cert(hostname: &str) {
    if hostname.is_empty() {
        return;
    }
    let Some(bin) = tailscale_bin() else { return };
    let dir = data_dir().join("tailscale").join("certs");
    let _ = std::fs::create_dir_all(&dir);
    let cert = dir.join(format!("{hostname}.crt"));
    let key = dir.join(format!("{hostname}.key"));
    let mut argv = custom_socket_args();
    argv.push("cert".to_string());
    argv.push("--cert-file".to_string());
    argv.push(cert.to_string_lossy().into_owned());
    argv.push("--key-file".to_string());
    argv.push(key.to_string_lossy().into_owned());
    argv.push(hostname.to_string());
    let _ = run_cmd(&bin, &argv, None);
}

pub(crate) fn has_brew() -> bool {
    !cfg!(windows)
        && Command::new("which")
            .arg("brew")
            .env("PATH", extended_path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
}

/// True = TUN, false = userspace-networking, None = not running
/// (`isDaemonTunMode`, `tailscale.js:514-520`).
fn daemon_tun_mode() -> Option<bool> {
    if cfg!(windows) {
        return None;
    }
    let pat = format!("tailscaled.*{}", custom_socket().display());
    let out = run_cmd("pgrep", &["-af".to_string(), pat], None).ok()?;
    if !out.success || out.stdout.trim().is_empty() {
        return None;
    }
    Some(!out.stdout.contains("--tun=userspace-networking"))
}

pub(crate) fn is_installed() -> bool {
    tailscale_bin().is_some()
}

/// `isSystemDaemonRunning` core (`tailscale.js:206-218`): system-socket
/// `status --json` with `BackendState === "Running"`.
pub(crate) fn system_daemon_running() -> bool {
    if cfg!(windows) || !Path::new(SYSTEM_TAILSCALE_SOCKET).exists() {
        return false;
    }
    ts_status_json(&system_socket_args()).and_then(|st| {
        st.get("BackendState")
            .and_then(Value::as_str)
            .map(str::to_string)
    }) == Some("Running".to_string())
}

/// Custom-daemon probe (`tailscale-check/route.js:20-34`): custom-socket
/// status succeeds, else any `tailscaled` process.
pub(crate) fn custom_daemon_running() -> bool {
    if tailscale_bin().is_none() {
        return false;
    }
    if ts_status_json(&custom_socket_args()).is_some() {
        return true;
    }
    run_cmd("pgrep", &["-x".to_string(), "tailscaled".to_string()], None).is_ok_and(|o| o.success)
}

fn value_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(_) => {
            String::from_utf16_lossy(&js_values::js::string_units(v).unwrap_or_default())
        }
        _ => String::new(),
    }
}

fn value_i64(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_f64().map(|f| f as i64))
        .or_else(|| js_values::js::as_number(v).map(|f| f as i64))
}

/// First string field among `keys` (or the value itself when a string).
fn arg_string(arg: &Value, keys: &[&str]) -> String {
    if let Value::String(_) | Value::Object(_) = arg {
        let direct = value_string(arg);
        if !direct.is_empty() {
            return direct;
        }
    }
    if let Value::Object(m) = arg {
        for k in keys {
            if let Some(v) = m.get(*k) {
                let s = value_string(v);
                if !s.is_empty() {
                    return s;
                }
            }
        }
    }
    if let Value::Array(a) = arg {
        for (i, v) in a.iter().enumerate() {
            if i < keys.len() {
                let s = value_string(v);
                if !s.is_empty() {
                    return s;
                }
            }
        }
    }
    String::new()
}

fn arg_i64(arg: &Value, keys: &[&str]) -> Option<i64> {
    if let Some(n) = value_i64(arg) {
        return Some(n);
    }
    if let Value::Object(m) = arg {
        for k in keys {
            if let Some(v) = m.get(*k)
                && let Some(n) = value_i64(v)
            {
                return Some(n);
            }
        }
    }
    if let Value::Array(a) = arg {
        for (i, v) in a.iter().enumerate() {
            if i < keys.len()
                && let Some(n) = value_i64(v)
            {
                return Some(n);
            }
        }
    }
    None
}

fn spawn_detached(program: &str, args: &[String], stdin_data: Option<&str>) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env("PATH", extended_path())
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .current_dir(std::env::temp_dir());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    if let Some(data) = stdin_data
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(data.as_bytes());
    }
    // Detached like the JS `unref`: dropping the handle does not kill it.
    Ok(())
}

fn parse_host_port(raw: &str) -> Option<(String, u16)> {
    let (https, rest) = if let Some(r) = raw.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = raw.strip_prefix("http://") {
        (false, r)
    } else if let Some(r) = raw.strip_prefix("//") {
        (false, r)
    } else {
        (false, raw)
    };
    let authority = rest.split('/').next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let default_port = if https { 443 } else { 80 };
    if let Some(stripped) = authority.strip_prefix('[') {
        let end = stripped.find(']')?;
        let host = &stripped[..end];
        if host.is_empty() {
            return None;
        }
        let port = stripped[end + 1..]
            .strip_prefix(':')
            .and_then(|p| p.parse().ok())
            .unwrap_or(default_port);
        return Some((host.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && p.parse::<u16>().is_ok() => {
            Some((h.to_string(), p.parse().unwrap()))
        }
        _ if !authority.is_empty() => Some((authority.to_string(), default_port)),
        _ => None,
    }
}

// ---- IO surface (exec / fs / network) ----------------------------------------

/// `probeUrlAlive` (`healthCheck.js:4-19`): TCP-connect probe to the URL's
/// host:port (explicit port, else 443/https, 80/http). The JS original
/// resolves DNS then fetches `/api/health`; a connect here is the std-only
/// equivalent — any response listener counts as alive.
pub async fn probe_url_alive(url: Value) -> Result<Value, String> {
    let text = value_string(&url);
    let Some((host, port)) = parse_host_port(text.trim()) else {
        return Ok(json!(false));
    };
    let alive = (host.as_str(), port)
        .to_socket_addrs()
        .ok()
        .and_then(|mut addrs| addrs.next())
        .is_some_and(|addr| {
            TcpStream::connect_timeout(
                &addr,
                Duration::from_millis(HEALTH_FETCH_TIMEOUT_MS.max(0) as u64),
            )
            .is_ok()
        });
    Ok(json!(alive))
}

/// `waitForHealth(url, cancelToken?, { timeoutMs }?)` (`healthCheck.js:21-29`).
/// Arg shapes: bare URL string, `[url, token, opts]`, or
/// `{url, timeoutMs, cancelled | cancelToken.cancelled}`. ponytail: the
/// cancel flag is a snapshot — a token flipped mid-wait is not re-read.
pub async fn wait_for_health(arg: Value) -> Result<Value, String> {
    let url = arg_string(&arg, &["url", "0", "href"]);
    let timeout_ms = arg_i64(&arg, &["timeoutMs"]).unwrap_or(HEALTH_TIMEOUT_MS);
    let cancelled = arg
        .get("cancelled")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || arg
            .get("cancelToken")
            .and_then(|t| t.get("cancelled"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
        || arg
            .as_array()
            .and_then(|a| a.get(1))
            .and_then(|t| t.get("cancelled"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(0) as u64);
    loop {
        if cancelled || svc_cancelled() {
            return Err("cancelled".to_string());
        }
        if probe_url_alive(json!(url))
            .await
            .unwrap_or(Value::Null)
            .as_bool()
            == Some(true)
        {
            return Ok(json!(true));
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(format!("Health check timeout after {timeout_ms}ms"));
        }
        let remaining = deadline - now;
        let sleep_ms = (HEALTH_INTERVAL_MS.max(0) as u64).min(remaining.as_millis() as u64);
        std::thread::sleep(Duration::from_millis(sleep_ms));
    }
}

/// `getTailscaleService` (`manager.js:17`): snapshot of the service state.
pub fn get_tailscale_service() -> Result<Value, String> {
    let svc = SVC.lock().unwrap();
    Ok(json!({
        "cancelToken": {"cancelled": svc.cancelled},
        "spawnInProgress": svc.spawn_in_progress,
        "lastRestartAt": svc.last_restart_at,
        "activeLocalPort": svc.active_local_port,
    }))
}

/// `isTailscaleReconnecting` (`manager.js:18`).
pub fn is_tailscale_reconnecting() -> Result<Value, String> {
    Ok(json!(SVC.lock().unwrap().spawn_in_progress))
}

/// `disableTailscale` core (`manager.js:108-114`): cancel + funnel reset.
/// ponytail: the settings write (`tailscaleEnabled=false`) needs the DB
/// handle this crate does not hold — the route handler owns that step.
pub async fn disable_tailscale(stdout: &mut String) -> Result<Value, String> {
    set_cancelled(true);
    if let Some(bin) = tailscale_bin() {
        let mut argv = custom_socket_args();
        argv.push("funnel".to_string());
        argv.push("--bg".to_string());
        argv.push("reset".to_string());
        if let Ok(out) = run_cmd(&bin, &argv, None) {
            stdout.push_str(&out.stdout);
            stdout.push_str(&out.stderr);
        }
    }
    Ok(json!({"success": true}))
}

/// `getTailscaleStatus` (`manager.js:116-130`) without the DB-backed
/// settings fields: `settingsEnabled`/`tunnelUrl` default to
/// false/"" (the gateway crate holds no DB handle), so `enabled` is
/// false here; `loggedIn`/`running` come from live `status --json` /
/// `funnel status --json` probes.
pub async fn get_tailscale_status() -> Result<Value, String> {
    let logged_in = logged_in_probe();
    let running = logged_in && funnel_running_strict();
    Ok(json!({
        "enabled": false,
        "settingsEnabled": false,
        "tunnelUrl": "",
        "running": running,
        "loggedIn": logged_in,
    }))
}

/// `isTailscaleInstalled` (`tailscale.js:86-88`): fs probe + `which`.
pub fn is_tailscale_installed() -> Result<Value, String> {
    Ok(json!(is_installed()))
}

/// `isSystemDaemonRunning` (`tailscale.js:206-218`).
pub fn is_system_daemon_running() -> Result<Value, String> {
    Ok(json!(system_daemon_running()))
}

/// Funnel URL (`getTailscaleFunnelUrl`/`getActualFunnelUrl`): first
/// `AllowFunnel` key from `funnel status --json` when running, else the
/// `Self.DNSName` fallback from `status --json`.
pub fn get_tailscale_funnel_url(port: Value) -> Result<Value, String> {
    let _ = &port;
    if let Some(out) = ts_run(&custom_socket_args(), &["funnel", "status", "--json"])
        && out.success
        && funnel_running(&out.stdout)
        && let Ok(v) = serde_json::from_str::<Value>(&out.stdout)
        && let Some(first) = v
            .get("AllowFunnel")
            .and_then(Value::as_object)
            .and_then(|o| o.keys().next())
    {
        let host = first
            .strip_suffix(":443")
            .unwrap_or(first)
            .trim_end_matches('/');
        if host.contains("://") {
            return Ok(json!(host));
        }
        return Ok(json!(format!("https://{host}")));
    }
    if let Some(dns) = ts_status_json(&custom_socket_args()).and_then(|st| {
        st.pointer("/Self/DNSName")
            .and_then(Value::as_str)
            .map(str::to_string)
    }) {
        let dns = dns.trim_end_matches('.');
        if !dns.is_empty() {
            return Ok(json!(format!("https://{dns}")));
        }
    }
    Ok(Value::Null)
}

/// `installTailscale` (`tailscale.js:273-286`): brew install on macOS when
/// available, then daemon start + `tailscale up` login capture.
/// ponytail: the .pkg/install.sh downloaders are omitted — without brew
/// the daemon/up steps still run and surface "Tailscale not installed"
/// when the binary is absent. Windows (MSI/UAC) stays unwired.
pub async fn install_tailscale(arg: Value) -> Result<Value, String> {
    let password = arg_string(&arg, &["sudoPassword", "password"]);
    let hostname = arg_string(&arg, &["hostname"]);
    if password.contains('\n') {
        return Err("Invalid sudo password".to_string());
    }
    if cfg!(windows) {
        // Windows: winget when present (honest error otherwise —
        // MSI/UAC elevation cannot be driven headlessly).
        match run_cmd(
            "winget",
            &[
                "install".to_string(),
                "--id".to_string(),
                "Tailscale.Tailscale".to_string(),
                "-e".to_string(),
                "--accept-source-agreements".to_string(),
                "--accept-package-agreements".to_string(),
            ],
            None,
        ) {
            Ok(out) if out.success => return login_up(Some(&hostname)),
            Ok(out) => {
                return Err(format!(
                    "winget install Tailscale failed (code {}); install manually from https://tailscale.com/download/windows",
                    out.code.unwrap_or(-1)
                ))
            }
            Err(_) => {
                return Err(
                    "winget not found on PATH; install Tailscale manually from https://tailscale.com/download/windows"
                        .to_string(),
                )
            }
        }
    }
    if cfg!(target_os = "macos") && has_brew() {
        let out = run_cmd(
            "brew",
            &["install".to_string(), "tailscale".to_string()],
            None,
        )?;
        if !out.success {
            return Err(format!(
                "brew install failed (code {})",
                out.code.unwrap_or(-1)
            ));
        }
    }
    start_daemon_with_password(json!(password)).await?;
    login_up(Some(&hostname))
}

/// `isDaemonAlive` (`tailscale.js:523-525`).
pub fn is_daemon_alive() -> Result<Value, String> {
    Ok(json!(daemon_tun_mode().is_some()))
}

/// `startDaemonWithPassword` (`tailscale.js:533-616`): TUN via
/// `sudo -S tailscaled` (password on stdin, argv only) or userspace
/// mode without sudo. ponytail: the `ensureUserOwnedDir` chown walk is
/// omitted (state dir is only created); add it if root-owned state
/// dirs recur.
pub async fn start_daemon_with_password(arg: Value) -> Result<Value, String> {
    let password = arg_string(&arg, &["sudoPassword", "password"]);
    if password.contains('\n') {
        return Err("Invalid sudo password".to_string());
    }
    if cfg!(windows) {
        let _ = run_cmd("net", &["start".to_string(), "Tailscale".to_string()], None);
        for _ in 0..20 {
            let state = ts_status_json(&custom_socket_args()).and_then(|j| {
                j.get("BackendState")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
            if state.is_some_and(|s| s != "NoState") {
                return Ok(js_values::js::undefined());
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        return Ok(js_values::js::undefined());
    }

    let current_mode = daemon_tun_mode();
    let want_tun = !password.is_empty() || current_mode == Some(true);
    if current_mode == Some(want_tun) && ts_status_json(&custom_socket_args()).is_some() {
        return Ok(js_values::js::undefined());
    }

    let pat = format!("tailscaled.*{}", custom_socket().display());
    let _ = run_cmd(
        "pkill",
        &["-9".to_string(), "-f".to_string(), pat.clone()],
        None,
    );
    if !password.is_empty() {
        let _ = run_cmd(
            "sudo",
            &[
                "-S".to_string(),
                "pkill".to_string(),
                "-9".to_string(),
                "-f".to_string(),
                pat,
            ],
            Some(&format!("{password}\n")),
        );
    } else {
        let _ = run_cmd(
            "sudo",
            &[
                "-n".to_string(),
                "pkill".to_string(),
                "-9".to_string(),
                "-f".to_string(),
                pat,
            ],
            None,
        );
    }
    std::thread::sleep(Duration::from_millis(1500));

    let state_dir = data_dir().join("tailscale");
    let _ = std::fs::create_dir_all(&state_dir);

    let tailscaled: &str = if cfg!(target_os = "macos") {
        "/usr/local/bin/tailscaled"
    } else {
        "tailscaled"
    };
    let mut daemon_args = vec![
        format!("--socket={}", custom_socket().display()),
        format!("--statedir={}", state_dir.display()),
    ];
    if !want_tun {
        daemon_args.push("--tun=userspace-networking".to_string());
    }
    if want_tun {
        let mut argv = vec!["-S".to_string(), tailscaled.to_string()];
        argv.extend(daemon_args);
        spawn_detached("sudo", &argv, Some(&format!("{password}\n")))?;
    } else {
        spawn_detached(tailscaled, &daemon_args, None)?;
    }
    std::thread::sleep(Duration::from_millis(3000));
    Ok(js_values::js::undefined())
}

/// `startFunnel` (`tailscale.js:741-816`): reset, `funnel --bg <port>`,
/// funnel URL from status; `Funnel is not enabled` in output yields the
/// enable-URL verdict. ponytail: output is collected on exit instead of
/// streaming chunks with the 30s race.
pub async fn start_funnel(arg: Value) -> Result<Value, String> {
    let port = arg_i64(&arg, &["port"]).unwrap_or(20128);
    let bin = tailscale_bin().ok_or_else(|| "Tailscale not installed".to_string())?;
    let mut reset = custom_socket_args();
    reset.push("funnel".to_string());
    reset.push("--bg".to_string());
    reset.push("reset".to_string());
    let _ = run_cmd(&bin, &reset, None);

    let mut argv = custom_socket_args();
    argv.push("funnel".to_string());
    argv.push("--bg".to_string());
    argv.push(port.to_string());
    let out = run_cmd(&bin, &argv, None)?;
    let text = format!("{}{}", out.stdout, out.stderr);
    if text.contains("Funnel is not enabled")
        && let Some(url) = find_login_url(&text)
    {
        return Ok(json!({"funnelNotEnabled": true, "enableUrl": url}));
    }
    match get_tailscale_funnel_url(json!(port))? {
        Value::String(url) if !url.is_empty() => Ok(json!({"tunnelUrl": url})),
        _ => Err(format!(
            "tailscale funnel failed (code {}): {}",
            out.code.unwrap_or(-1),
            text.trim()
        )),
    }
}
