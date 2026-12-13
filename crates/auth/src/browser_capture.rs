//! Headed/headless browser web-login capture over CDP — the Rust
//! equivalent of oracle `open-sse/services/webLogin.js` (Playwright
//! `launchPersistentContext` + poll `harvest()`) without a Node /
//! Playwright runtime dependency.
//!
//! How it works:
//! 1. Discover a Chrome/Chromium binary (explicit config →
//!    `OPENPROXY_BROWSER_BIN` / `NINEROUTER_BROWSER_BIN` /
//!    `CHROME_PATH` env → `PATH` → well-known install paths →
//!    Playwright/Puppeteer browser caches). The oracle resolves the
//!    same env vars in `browserExecutableCheck.js:17-33`
//!    (`resolveSystemChromeExecutable`); the cache scan additionally
//!    finds a Playwright/Puppeteer-downloaded Chromium, which is what
//!    `lazyRuntime.js` installs for the JS build.
//! 2. Launch it with a persistent `--user-data-dir` profile (oracle:
//!    `<DATA_DIR>/browser-profiles/<profile>`, `webLogin.js:24-26`),
//!    `--remote-debugging-port=0`, headed when a display exists
//!    (oracle is always headed, `webLogin.js:175-196`), headless
//!    otherwise or when forced. A forced-headed launch on a
//!    display-less Linux host starts a private Xvfb, mirroring
//!    `virtualDisplay.js`.
//! 3. Drive the page over the Chrome DevTools Protocol with a minimal
//!    in-tree WebSocket client (no websocket crate in the offline
//!    registry): `Page.navigate` to the login URL, then poll
//!    `Network.getAllCookies` + `Runtime.evaluate` localStorage every
//!    1.5 s and run the
//!    same ready-check as supplied-material harvest
//!    ([`crate::web_login::harvest_with_target`], oracle
//!    `harvest()` `webLogin.js:64-101`) until ready, cancelled, or
//!    the 5-minute login timeout.
//! 4. Close the browser, clear stale Singleton locks (oracle
//!    `clearStaleSingletonLocks`, `webLogin.js:166-172`), prune
//!    rebuildable profile caches.
//!
//! Pooled capture: [`capture_web_login_on_cdp`] attaches to an
//! already-running browser's CDP endpoint (the server crate's
//! browser pool lease) and runs the same navigate + harvest poll
//! without launching or killing anything — the pool owns the
//! browser/profile lifecycle.
//!
//! Honest failure: when no browser binary exists the error says so
//! and names the env vars / manual-capture alternative — capture is
//! never faked. This module is synchronous (std threads/processes);
//! async callers run it on a blocking thread.

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::web_login::{HarvestResult, SuppliedCookie, TokenSource, harvest_with_target};

pub const POLL_INTERVAL: Duration = Duration::from_millis(1500);
pub const LOGIN_TIMEOUT: Duration = Duration::from_millis(300_000);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadlessMode {
    /// Headed when a display is available, headless otherwise.
    Auto,
    /// Always headed (Xvfb on display-less Linux, like the oracle pool).
    Headed,
    /// Always headless (`--headless=new`).
    Headless,
}

impl HeadlessMode {
    /// `OPENPROXY_WEB_LOGIN_HEADLESS=1|true` → Headless,
    /// `=0|false` → Headed, unset/other → Auto.
    pub fn from_env() -> Self {
        match std::env::var("OPENPROXY_WEB_LOGIN_HEADLESS")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "1" | "true" | "yes" => Self::Headless,
            "0" | "false" | "no" => Self::Headed,
            _ => Self::Auto,
        }
    }
}

/// What to capture: one provider's login page + token sources.
/// Built from the catalog by the caller, with operator overrides
/// (login URL / cookie domain) applied before construction.
#[derive(Debug, Clone)]
pub struct CaptureTarget {
    pub provider: String,
    pub login_url: String,
    pub cookie_domain: String,
    pub token_sources: Vec<TokenSource>,
    pub credential_from: Option<String>,
}

#[derive(Debug, Clone)]
pub struct BrowserCaptureConfig {
    pub target: CaptureTarget,
    /// Persistent profile dir (`<DATA_DIR>/browser-profiles/<profile>`).
    pub profile_dir: PathBuf,
    pub headless: HeadlessMode,
    pub timeout: Duration,
    pub poll_interval: Duration,
    /// Cooperative cancellation.
    pub cancel: Arc<AtomicBool>,
    /// Explicit browser binary; `None` = discover.
    pub browser_binary: Option<PathBuf>,
}

impl BrowserCaptureConfig {
    pub fn new(target: CaptureTarget, profile_dir: PathBuf) -> Self {
        Self {
            target,
            profile_dir,
            headless: HeadlessMode::from_env(),
            timeout: LOGIN_TIMEOUT,
            poll_interval: POLL_INTERVAL,
            cancel: Arc::new(AtomicBool::new(false)),
            browser_binary: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    /// No Chrome/Chromium binary could be found on this host.
    BrowserUnavailable(String),
    /// Browser exited / CDP failed before capture completed.
    LaunchFailed(String),
    /// Login window timed out.
    Timeout,
    /// Cancelled via the cancel flag.
    Cancelled,
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BrowserUnavailable(m) | Self::LaunchFailed(m) => write!(f, "{m}"),
            Self::Timeout => {
                write!(f, "Login window timed out after 5 minutes — try again")
            }
            Self::Cancelled => write!(f, "Login cancelled"),
        }
    }
}

impl std::error::Error for CaptureError {}

// ---------------------------------------------------------------------------
// Browser discovery
// ---------------------------------------------------------------------------

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn scan_browser_cache(root: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            scan_browser_cache(&path, depth - 1, out);
        } else if matches!(
            name.as_str(),
            "chrome"
                | "chrome-headless-shell"
                | "chromium"
                | "headless_shell"
                | "chrome.exe"
                | "chrome-headless-shell.exe"
                | "chromium.exe"
                | "headless_shell.exe"
        ) && is_executable_file(&path)
        {
            out.push(path);
        }
    }
}

/// Discover a Chrome/Chromium binary. Order: explicit path, env
/// (`OPENPROXY_BROWSER_BIN`, `NINEROUTER_BROWSER_BIN`, `CHROME_PATH`
/// — oracle `browserExecutableCheck.js:20-21` plus the OpenProxy
/// name), `PATH`, well-known install locations, then
/// Playwright/Puppeteer download caches under `$HOME/.cache`
/// (`%USERPROFILE%\.cache` / `%LOCALAPPDATA%\ms-playwright` on
/// Windows) and `$OPENPROXY_BROWSER_CACHE` /
/// `$PLAYWRIGHT_BROWSERS_PATH`. Mirrors
/// `providers::browser_pool::discover_browser_binary`.
pub fn discover_browser_binary(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return is_executable_file(path).then(|| path.to_path_buf());
    }
    for var in [
        "OPENPROXY_BROWSER_BIN",
        "NINEROUTER_BROWSER_BIN",
        "CHROME_PATH",
    ] {
        if let Ok(value) = std::env::var(var) {
            let value = value.trim();
            if !value.is_empty() && is_executable_file(Path::new(value)) {
                return Some(PathBuf::from(value));
            }
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in [
                "google-chrome",
                "google-chrome-stable",
                "chromium",
                "chromium-browser",
                "chrome",
                "chrome-headless-shell",
            ] {
                // Windows executables carry .exe; a bare name never
                // matches a real file there.
                let candidate = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    let mut well_known: Vec<PathBuf> = vec![
        PathBuf::from("/usr/bin/google-chrome"),
        PathBuf::from("/usr/bin/google-chrome-stable"),
        PathBuf::from("/usr/bin/chromium"),
        PathBuf::from("/usr/bin/chromium-browser"),
        PathBuf::from("/snap/bin/chromium"),
        PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
        PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
    ];
    for var in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
        if let Ok(base) = std::env::var(var) {
            well_known.push(
                PathBuf::from(base)
                    .join("Google")
                    .join("Chrome")
                    .join("Application")
                    .join("chrome.exe"),
            );
        }
    }
    for candidate in well_known {
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    // Playwright / Puppeteer caches (what a lazy runtime install or
    // `npx @puppeteer/browsers install` leaves behind).
    let mut cache_roots: Vec<PathBuf> = Vec::new();
    for var in ["OPENPROXY_BROWSER_CACHE", "PLAYWRIGHT_BROWSERS_PATH"] {
        if let Ok(value) = std::env::var(var)
            && !value.trim().is_empty()
        {
            cache_roots.push(PathBuf::from(value.trim()));
        }
    }
    // Windows usually has no HOME; the profile dir is USERPROFILE,
    // and Playwright's default cache there is
    // %LOCALAPPDATA%\ms-playwright.
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(home) = std::env::var(var)
            && !home.is_empty()
        {
            cache_roots.push(PathBuf::from(&home).join(".cache/ms-playwright"));
            cache_roots.push(PathBuf::from(home).join(".cache/puppeteer"));
            break;
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.is_empty()
    {
        cache_roots.push(PathBuf::from(local).join("ms-playwright"));
    }
    let mut found = Vec::new();
    for root in &cache_roots {
        scan_browser_cache(root, 5, &mut found);
    }
    // Prefer a full chrome over headless-shell when both are cached
    // (headed capture needs the full build), newest path last-sorted.
    found.sort();
    found
        .iter()
        .rev()
        .find(|p| {
            p.file_name()
                .map(|n| {
                    matches!(
                        n.to_str(),
                        Some("chrome" | "chromium" | "chrome.exe" | "chromium.exe")
                    )
                })
                .unwrap_or(false)
        })
        .cloned()
        .or_else(|| found.into_iter().next_back())
}

/// Precise no-browser message (oracle `webLogin.js:205-207` wording,
/// extended with the manual-capture alternative).
pub fn browser_unavailable_message() -> String {
    "No Chrome/Chromium executable found — set OPENPROXY_BROWSER_BIN or CHROME_PATH, \
     install Google Chrome/Chromium, or supply cookieHeader/cookies/localStorage \
     in this request for manual capture"
        .to_string()
}

fn has_display() -> bool {
    // Windows/macOS have native windowing with no DISPLAY /
    // WAYLAND_DISPLAY env; without this `HeadlessMode::Auto` was
    // always headless there, so headed capture (the oracle mode)
    // never happened. Linux: X11/Wayland env as before (Xvfb
    // fallback covers the no-display case).
    if cfg!(any(windows, target_os = "macos")) {
        return true;
    }
    ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|v| std::env::var(v).is_ok_and(|s| !s.trim().is_empty()))
}

/// Start a private Xvfb: `-displayfd`
/// would need fd plumbing; instead probe display numbers 99..=120 for
/// a free lock and wait for the X socket. Returns (child, ":NN").
fn start_xvfb() -> Option<(Child, String)> {
    let xvfb = discover_on_path("Xvfb")?;
    for n in 99..=120 {
        if Path::new(&format!("/tmp/.X{n}-lock")).exists() {
            continue;
        }
        let display = format!(":{n}");
        let mut command = Command::new(&xvfb);
        command
            .args([&display, "-screen", "0", "1280x1024x24", "-nolisten", "tcp"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // Own process group: shutdown tree-kills, never orphans.
        openproxy_core::proc_util::own_process_group(&mut command);
        let mut child = command.spawn().ok()?;
        let socket = format!("/tmp/.X11-unix/X{n}");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if Path::new(&socket).exists() {
                return Some((child, display));
            }
            if child.try_wait().ok().flatten().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        openproxy_core::proc_util::terminate_child_tree(&mut child, Duration::from_millis(500));
    }
    None
}

fn discover_on_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var("PATH").ok()?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
        .find(|p| is_executable_file(p))
}

/// Sandbox policy mirroring `providers::browser_pool`: explicit
/// `OPENPROXY_BROWSER_NO_SANDBOX` wins; root and CI disable;
/// normal desktop keeps the sandbox.
fn should_disable_sandbox() -> bool {
    fn truthy(v: &str) -> Option<bool> {
        match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        }
    }
    if let Ok(v) = std::env::var("OPENPROXY_BROWSER_NO_SANDBOX")
        && let Some(b) = truthy(&v)
    {
        return b;
    }
    if running_as_root() {
        return true;
    }
    ["CI", "GITHUB_ACTIONS"]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| truthy(&v) == Some(true)))
}

fn running_as_root() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("Uid:"))
                    .and_then(|l| l.split_whitespace().nth(1).map(str::to_string))
            })
            .is_some_and(|uid| uid == "0")
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

fn clear_stale_singleton_locks(dir: &Path) {
    for name in ["SingletonLock", "SingletonSocket", "SingletonCookie"] {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// Oracle `browserProfileCache.js` CACHE_DIRS.
const CACHE_DIRS: &[&str] = &[
    "Default/Cache",
    "Default/Code Cache",
    "Default/GPUCache",
    "Default/DawnWebGPUCache",
    "Default/DawnGraphiteCache",
    "Default/GrShaderCache",
    "Default/ShaderCache",
    "Default/Service Worker/CacheStorage",
    "Default/Service Worker/ScriptCache",
    "GraphiteDawnCache",
];

fn prune_profile_caches(dir: &Path) {
    for relative in CACHE_DIRS {
        let _ = std::fs::remove_dir_all(dir.join(relative));
    }
}

// ---------------------------------------------------------------------------
// Minimal HTTP + WebSocket client for CDP (loopback only)
// ---------------------------------------------------------------------------

fn http_request(port: u16, method: &str, path: &str) -> Result<String, String> {
    // Total deadline, not just per-read: a slow-drip response
    // (one byte per read-timeout) must not extend this forever.
    let deadline = Instant::now() + Duration::from_secs(10);
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .map_err(|e| format!("CDP HTTP connect failed: {e}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("CDP HTTP write failed: {e}"))?;
    // Read headers first, then exactly Content-Length body bytes
    // (Chrome's DevTools HTTP server may keep the socket open).
    let mut raw: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        if let Some(idx) = find_subslice(&raw, b"\r\n\r\n") {
            break idx + 4;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("CDP HTTP response timed out".into());
        }
        stream.set_read_timeout(Some(remaining)).ok();
        let n = stream
            .read(&mut chunk)
            .map_err(|e| format!("CDP HTTP read failed: {e}"))?;
        if n == 0 {
            return Err("CDP HTTP response closed before headers".into());
        }
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > 1_048_576 {
            return Err("CDP HTTP headers too large".into());
        }
    };
    let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
    let head_lower = head.to_ascii_lowercase();
    let content_length: Option<usize> = head_lower.lines().find_map(|line| {
        line.strip_prefix("content-length:")
            .and_then(|v| v.trim().parse().ok())
    });
    let chunked = head_lower.contains("transfer-encoding: chunked");
    loop {
        let body = &raw[header_end..];
        if let Some(len) = content_length {
            if body.len() >= len {
                return Ok(String::from_utf8_lossy(&body[..len]).into_owned());
            }
        } else if chunked {
            let text = String::from_utf8_lossy(body).into_owned();
            if text.contains("\r\n0\r\n\r\n") || text.starts_with("0\r\n\r\n") {
                return Ok(decode_chunked(&text));
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("CDP HTTP response timed out".into());
        }
        stream.set_read_timeout(Some(remaining)).ok();
        let n = stream
            .read(&mut chunk)
            .map_err(|e| format!("CDP HTTP read failed: {e}"))?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if raw.len() > 16 * 1_048_576 {
            return Err("CDP HTTP response too large".into());
        }
    }
    let body = String::from_utf8_lossy(&raw[header_end..]).into_owned();
    if chunked {
        Ok(decode_chunked(&body))
    } else {
        Ok(body)
    }
}

fn decode_chunked(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some(idx) = rest.find("\r\n") {
        let Ok(size) = usize::from_str_radix(rest[..idx].trim(), 16) else {
            break;
        };
        if size == 0 {
            break;
        }
        let start = idx + 2;
        let end = (start + size).min(rest.len());
        out.push_str(&rest[start..end]);
        rest = &rest[(end + 2).min(rest.len())..];
    }
    out
}

/// RFC 6455 client sufficient for CDP: masked text frames out,
/// (possibly fragmented) text frames in, ping→pong.
struct WsClient {
    stream: TcpStream,
    buffer: Vec<u8>,
    /// Cap on one reassembled (possibly fragmented) message;
    /// per-frame caps alone leave fragmentation unbounded.
    max_message_bytes: usize,
}

impl WsClient {
    fn connect(ws_url: &str) -> Result<Self, String> {
        // ws://127.0.0.1:PORT/path — CDP is loopback-only by design.
        let rest = ws_url
            .strip_prefix("ws://")
            .ok_or_else(|| format!("unsupported CDP websocket URL {ws_url}"))?;
        let (host_port, path) = match rest.split_once('/') {
            Some((hp, p)) => (hp, format!("/{p}")),
            None => (rest, "/".to_string()),
        };
        // Loopback only, including a ws_url handed back by the
        // CDP HTTP endpoint: CDP grants full browser control.
        if !cdp_ws_is_loopback(ws_url) {
            return Err(format!("refusing non-loopback CDP websocket URL {ws_url}"));
        }
        use std::net::ToSocketAddrs as _;
        let addr = host_port
            .to_socket_addrs()
            .map_err(|e| format!("CDP websocket resolve failed: {e}"))?
            .next()
            .ok_or_else(|| "CDP websocket resolve failed: no address".to_string())?;
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
            .map_err(|e| format!("CDP websocket connect failed: {e}"))?;
        stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(30))).ok();
        stream.set_nodelay(true).ok();
        // Sec-WebSocket-Key: 16 bytes, base64. Entropy from time+pid+
        // address — this is a handshake nonce, not a secret.
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
            ^ ((std::process::id() as u128) << 64);
        let mut key_bytes = [0u8; 16];
        key_bytes.copy_from_slice(&seed.to_le_bytes());
        use base64::Engine as _;
        let key = base64::engine::general_purpose::STANDARD.encode(key_bytes);
        let handshake = format!(
            "GET {path} HTTP/1.1\r\nHost: {host_port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream
            .write_all(handshake.as_bytes())
            .map_err(|e| format!("CDP websocket handshake write failed: {e}"))?;
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        let handshake_deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let remaining = handshake_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("CDP websocket handshake timed out".into());
            }
            stream.set_read_timeout(Some(remaining)).ok();
            let n = stream
                .read(&mut chunk)
                .map_err(|e| format!("CDP websocket handshake read failed: {e}"))?;
            if n == 0 {
                return Err("CDP websocket handshake closed early".into());
            }
            buffer.extend_from_slice(&chunk[..n]);
            if let Some(idx) = find_subslice(&buffer, b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buffer[..idx]).into_owned();
                if !head.contains("101") {
                    return Err(format!(
                        "CDP websocket handshake rejected: {}",
                        head.lines().next().unwrap_or("")
                    ));
                }
                buffer.drain(..idx + 4);
                stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
                break;
            }
            if buffer.len() > 65_536 {
                return Err("CDP websocket handshake response too large".into());
            }
        }
        Ok(Self {
            stream,
            buffer,
            max_message_bytes: 64 * 1024 * 1024,
        })
    }

    fn set_read_timeout(&mut self, timeout: Duration) {
        self.stream.set_read_timeout(Some(timeout)).ok();
    }

    fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.send_frame(0x1, text.as_bytes())
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        // Client frames must be masked (RFC 6455 §5.3).
        let mask = [0x5au8, 0x3c, 0x96, 0x69];
        let mut frame = vec![0x80 | opcode];
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | len as u8);
        } else if len <= 0xffff {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream
            .write_all(&frame)
            .map_err(|e| format!("CDP websocket write failed: {e}"))
    }

    /// Next complete text message; `Ok(None)` on close frame.
    fn recv_text(&mut self) -> Result<Option<String>, String> {
        let mut message: Vec<u8> = Vec::new();
        loop {
            let (fin, opcode, payload) = self.recv_frame()?;
            match opcode {
                0x8 => return Ok(None),                 // close
                0x9 => self.send_frame(0xA, &payload)?, // ping → pong
                0xA => {}                               // pong
                0x0..=0x2 => {
                    if message.len() + payload.len() > self.max_message_bytes {
                        return Err("CDP websocket message too large".into());
                    }
                    message.extend_from_slice(&payload);
                    if fin {
                        return Ok(Some(String::from_utf8_lossy(&message).into_owned()));
                    }
                }
                _ => {}
            }
        }
    }

    fn recv_frame(&mut self) -> Result<(bool, u8, Vec<u8>), String> {
        let header = self.read_exact(2)?;
        let fin = header[0] & 0x80 != 0;
        let opcode = header[0] & 0x0f;
        let masked = header[1] & 0x80 != 0;
        let mut len = (header[1] & 0x7f) as u64;
        if len == 126 {
            let ext = self.read_exact(2)?;
            len = u16::from_be_bytes([ext[0], ext[1]]) as u64;
        } else if len == 127 {
            let ext = self.read_exact(8)?;
            len = u64::from_be_bytes(ext.try_into().expect("8 bytes"));
        }
        if len > 64 * 1024 * 1024 {
            return Err("CDP websocket frame too large".into());
        }
        let mask = if masked {
            Some(self.read_exact(4)?)
        } else {
            None
        };
        let mut payload = self.read_exact(len as usize)?;
        if let Some(mask) = mask {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }
        Ok((fin, opcode, payload))
    }

    fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, String> {
        while self.buffer.len() < n {
            let mut chunk = [0u8; 16384];
            let read = self
                .stream
                .read(&mut chunk)
                .map_err(|e| format!("CDP websocket read failed: {e}"))?;
            if read == 0 {
                return Err("CDP websocket closed".into());
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
        Ok(self.buffer.drain(..n).collect())
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// One CDP session over a page target.
struct Cdp {
    ws: WsClient,
    next_id: u64,
}

impl Cdp {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({"id": id, "method": method, "params": params});
        self.ws.send_text(&request.to_string())?;
        // Overall deadline (oracle page.goto bound is 60s): the
        // 30s socket timeout only bounds idle gaps, so an event
        // flood or frame drip could otherwise extend a call past
        // the login poll deadline indefinitely.
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(format!("CDP {method} timed out after 60s"));
            }
            self.ws
                .set_read_timeout(remaining.min(Duration::from_secs(30)));
            let text = match self.ws.recv_text() {
                Ok(Some(text)) => text,
                Ok(None) => return Err("CDP connection closed".into()),
                Err(_) if Instant::now() >= deadline => {
                    return Err(format!("CDP {method} timed out after 60s"));
                }
                Err(e) => return Err(e),
            };
            let message: Value =
                serde_json::from_str(&text).map_err(|_| "invalid CDP message".to_string())?;
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                continue; // event notification
            }
            if let Some(error) = message.get("error") {
                return Err(format!(
                    "CDP {method} failed: {}",
                    error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error")
                ));
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }
}

// ---------------------------------------------------------------------------
// Capture
// ---------------------------------------------------------------------------

struct LaunchedBrowser {
    child: Child,
    xvfb: Option<Child>,
    stderr_tail: Arc<std::sync::Mutex<String>>,
}

impl LaunchedBrowser {
    fn shutdown(&mut self) {
        // Tree kill, not leader-only kill: Chrome's renderer/
        // zygote/GPU children (and any Xvfb helpers) must not
        // outlive the capture holding the profile/display.
        // Bounded TERM -> grace -> KILL; repeat calls probe the
        // group first and signal nothing once it is gone.
        openproxy_core::proc_util::terminate_child_tree(
            &mut self.child,
            openproxy_core::proc_util::DEFAULT_TERMINATE_GRACE,
        );
        if let Some(xvfb) = &mut self.xvfb {
            openproxy_core::proc_util::terminate_child_tree(xvfb, Duration::from_millis(500));
        }
    }

    fn stderr_tail(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }
}

fn launch_browser(
    binary: &Path,
    config: &BrowserCaptureConfig,
) -> Result<(LaunchedBrowser, u16), CaptureError> {
    std::fs::create_dir_all(&config.profile_dir).map_err(|e| {
        CaptureError::LaunchFailed(format!(
            "cannot create browser profile dir {}: {e}",
            config.profile_dir.display()
        ))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ =
            std::fs::set_permissions(&config.profile_dir, std::fs::Permissions::from_mode(0o700));
    }
    clear_stale_singleton_locks(&config.profile_dir);
    let port_file = config.profile_dir.join("DevToolsActivePort");
    let _ = std::fs::remove_file(&port_file);

    let want_headless = match config.headless {
        HeadlessMode::Headless => true,
        HeadlessMode::Headed => false,
        HeadlessMode::Auto => !has_display(),
    };
    let mut xvfb = None;
    let mut display_env: Option<String> = None;
    if !want_headless && !has_display() {
        // Forced headed on a display-less host: private Xvfb, like
        // oracle virtualDisplay.js. Without Xvfb the launch will fail
        // and surface Chrome's own missing-display error.
        if let Some((child, display)) = start_xvfb() {
            xvfb = Some(child);
            display_env = Some(display);
        }
    }

    let mut args: Vec<String> = vec![
        "--remote-debugging-port=0".into(),
        format!("--user-data-dir={}", config.profile_dir.display()),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-blink-features=AutomationControlled".into(),
        "--disable-dev-shm-usage".into(),
        "--disk-cache-size=52428800".into(),
    ];
    if want_headless {
        args.push("--headless=new".into());
        args.push("--window-size=1280,800".into());
    }
    if should_disable_sandbox() {
        // Root/container/CI launches die without this (oracle pool
        // passes --no-sandbox unconditionally, browserPool.js:170;
        // GitHub Ubuntu AppArmor blocks unprivileged user namespaces,
        // so Chrome's sandbox setup SIGABRTs there — same policy as
        // providers::browser_pool::should_disable_sandbox).
        args.push("--no-sandbox".into());
        args.push("--disable-setuid-sandbox".into());
        args.push("--no-zygote".into());
    }
    args.push("about:blank".into());

    let mut command = Command::new(binary);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(display) = &display_env {
        command.env("DISPLAY", display);
    }
    // Own process group so shutdown can tree-kill Chrome's
    // children with the leader (unix killpg; Windows taskkill
    // /T needs no spawn-time setup).
    openproxy_core::proc_util::own_process_group(&mut command);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            // Do not leak the private Xvfb we just started.
            if let Some(mut xvfb) = xvfb.take() {
                openproxy_core::proc_util::terminate_child_tree(
                    &mut xvfb,
                    Duration::from_millis(500),
                );
            }
            return Err(CaptureError::LaunchFailed(format!(
                "failed to launch browser {}: {e}",
                binary.display()
            )));
        }
    };
    let stderr_tail = Arc::new(std::sync::Mutex::new(String::new()));
    if let Some(mut stderr) = child.stderr.take() {
        let tail = stderr_tail.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match stderr.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(mut guard) = tail.lock() {
                            guard.push_str(&String::from_utf8_lossy(&buf[..n]));
                            if guard.len() > 8192 {
                                // Drain on a char boundary: an
                                // arbitrary byte cut panics on
                                // multibyte stderr output.
                                let mut cut = guard.len() - 8192;
                                while !guard.is_char_boundary(cut) {
                                    cut += 1;
                                }
                                guard.drain(..cut);
                            }
                        }
                    }
                }
            }
        });
    }
    let mut launched = LaunchedBrowser {
        child,
        xvfb,
        stderr_tail,
    };

    // DevToolsActivePort: "<port>\n/devtools/browser/<id>".
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(content) = std::fs::read_to_string(&port_file)
            && let Some(port) = content
                .lines()
                .next()
                .and_then(|l| l.trim().parse::<u16>().ok())
        {
            return Ok((launched, port));
        }
        if let Ok(Some(status)) = launched.child.try_wait() {
            let tail = launched.stderr_tail();
            launched.shutdown();
            return Err(CaptureError::LaunchFailed(format!(
                "browser exited during launch ({status}): {}",
                tail.trim().chars().take(500).collect::<String>()
            )));
        }
        if Instant::now() >= deadline {
            let tail = launched.stderr_tail();
            launched.shutdown();
            return Err(CaptureError::LaunchFailed(format!(
                "browser did not expose a DevTools port within 20s: {}",
                tail.trim().chars().take(500).collect::<String>()
            )));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn page_websocket_url(port: u16) -> Result<String, String> {
    let body = http_request(port, "GET", "/json/list")?;
    let targets: Value =
        serde_json::from_str(&body).map_err(|_| "invalid CDP /json/list".to_string())?;
    if let Some(url) = targets.as_array().and_then(|list| {
        list.iter()
            .find(|t| t.get("type").and_then(Value::as_str) == Some("page"))
            .and_then(|t| t.get("webSocketDebuggerUrl"))
            .and_then(Value::as_str)
            .map(str::to_string)
    }) {
        return Ok(url);
    }
    // No page yet: create one.
    let body = http_request(port, "PUT", "/json/new?about:blank")?;
    let target: Value =
        serde_json::from_str(&body).map_err(|_| "invalid CDP /json/new".to_string())?;
    target
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "CDP target has no webSocketDebuggerUrl".to_string())
}

fn harvest_from_cdp(cdp: &mut Cdp, config: &BrowserCaptureConfig) -> Result<HarvestResult, String> {
    // Cookies: Network.getAllCookies is deprecated but still served by
    // current Chrome; fall back to Storage.getCookies, then to
    // Network.getCookies scoped at the login URL.
    let cookies_value = match cdp.call("Network.getAllCookies", json!({})) {
        Ok(result) => result.get("cookies").cloned().unwrap_or(Value::Null),
        Err(_) => match cdp.call("Storage.getCookies", json!({})) {
            Ok(result) => result.get("cookies").cloned().unwrap_or(Value::Null),
            Err(_) => cdp
                .call(
                    "Network.getCookies",
                    json!({"urls": [config.target.login_url]}),
                )?
                .get("cookies")
                .cloned()
                .unwrap_or(Value::Null),
        },
    };
    let cookies: Vec<SuppliedCookie> = cookies_value
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|c| {
                    Some(SuppliedCookie {
                        name: c.get("name")?.as_str()?.to_string(),
                        value: c.get("value")?.as_str()?.to_string(),
                        domain: c
                            .get("domain")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    // localStorage token sources (oracle harvest page.evaluate).
    let mut local_storage: HashMap<String, String> = HashMap::new();
    let ls_names: Vec<&str> = config
        .target
        .token_sources
        .iter()
        .filter(|s| s.kind == crate::web_login::TokenSourceKind::LocalStorage)
        .map(|s| s.name)
        .collect();
    if !ls_names.is_empty() {
        let names_json = serde_json::to_string(&ls_names).unwrap_or_else(|_| "[]".into());
        let expression = format!(
            "(() => {{ const out = {{}}; for (const name of {names_json}) {{ \
             try {{ const v = window.localStorage && window.localStorage.getItem(name); \
             if (v) out[name] = v; }} catch (e) {{}} }} return JSON.stringify(out); }})()"
        );
        if let Ok(result) = cdp.call(
            "Runtime.evaluate",
            json!({"expression": expression, "returnByValue": true}),
        ) && let Some(text) = result
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            && let Ok(map) = serde_json::from_str::<HashMap<String, String>>(text)
        {
            local_storage = map;
        }
    }

    Ok(harvest_with_target(
        &config.target.provider,
        &config.target.cookie_domain,
        &config.target.token_sources,
        config.target.credential_from.as_deref(),
        &cookies,
        &local_storage,
    ))
}

/// Run one web-login capture: launch, navigate, poll harvest until
/// ready / cancelled / timeout. Synchronous; run on a blocking thread.
pub fn capture_web_login(config: &BrowserCaptureConfig) -> Result<HarvestResult, CaptureError> {
    let binary = discover_browser_binary(config.browser_binary.as_deref())
        .ok_or_else(|| CaptureError::BrowserUnavailable(browser_unavailable_message()))?;
    let (mut launched, port) = launch_browser(&binary, config)?;
    let result = capture_with_launched(&mut launched, port, config);
    launched.shutdown();
    clear_stale_singleton_locks(&config.profile_dir);
    prune_profile_caches(&config.profile_dir);
    result
}

/// Run one web-login capture on an already-running browser,
/// attaching to its CDP endpoint instead of launching (and later
/// killing) a dedicated browser — the pooled-session path. The
/// browser and its profile belong to the caller (browser pool):
/// this function never closes the browser, never prunes the
/// profile, and leaves the page where the login left it, so the
/// session can return to the pool on success. On
/// [`CaptureError::LaunchFailed`] the browser may be crashed or
/// disconnected and the caller should discard the pooled session
/// rather than reuse it.
///
/// `cdp_endpoint` is either the CDP HTTP base URL
/// (`http://127.0.0.1:<port>`, a page target is resolved via
/// `/json/list`, creating one if needed) or a page-target
/// websocket URL (`ws://127.0.0.1:<port>/devtools/page/<id>`).
/// Loopback only: CDP grants full control of the browser, so a
/// non-loopback endpoint is refused. `config.profile_dir`,
/// `config.headless` and `config.browser_binary` are ignored
/// (the pooled browser already chose them); target, timeout,
/// poll interval and cancellation behave exactly as
/// [`capture_web_login`].
pub fn capture_web_login_on_cdp(
    config: &BrowserCaptureConfig,
    cdp_endpoint: &str,
) -> Result<HarvestResult, CaptureError> {
    let endpoint = cdp_endpoint.trim();
    if let Some(port) = parse_cdp_http_port(endpoint) {
        let ws_url = page_websocket_url(port).map_err(|e| {
            CaptureError::LaunchFailed(format!(
                "pooled browser CDP endpoint {endpoint} unreachable: {e}"
            ))
        })?;
        // Liveness: the CDP HTTP endpoint answering /json/version.
        let mut alive = move || http_request(port, "GET", "/json/version").is_ok();
        capture_on_page_ws(&ws_url, config, &mut alive)
    } else if endpoint.starts_with("ws://") && cdp_ws_is_loopback(endpoint) {
        // Page-target websocket: no HTTP endpoint to probe, so a
        // dead browser surfaces as repeated CDP errors in the poll.
        let mut alive = || true;
        capture_on_page_ws(endpoint, config, &mut alive)
    } else {
        Err(CaptureError::LaunchFailed(format!(
            "unsupported CDP endpoint {endpoint:?}: expected loopback \
             http://127.0.0.1:<port> or ws://127.0.0.1:<port>/devtools/page/<id>"
        )))
    }
}

/// Port of a loopback CDP HTTP base URL, if `endpoint` is one.
fn parse_cdp_http_port(endpoint: &str) -> Option<u16> {
    let rest = endpoint.strip_prefix("http://")?;
    let host_port = rest.split('/').next()?;
    let (host, port) = host_port.rsplit_once(':')?;
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return None;
    }
    port.parse().ok()
}

fn cdp_ws_is_loopback(ws_url: &str) -> bool {
    let Some(rest) = ws_url.strip_prefix("ws://") else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or("");
    matches!(
        host_port.rsplit_once(':').map(|(host, _)| host),
        Some("127.0.0.1" | "localhost" | "[::1]")
    )
}

fn capture_with_launched(
    launched: &mut LaunchedBrowser,
    port: u16,
    config: &BrowserCaptureConfig,
) -> Result<HarvestResult, CaptureError> {
    let ws_url = page_websocket_url(port).map_err(CaptureError::LaunchFailed)?;
    let mut alive = || matches!(launched.child.try_wait(), Ok(None));
    capture_on_page_ws(&ws_url, config, &mut alive)
}

/// Navigate + poll harvest on one page target until ready,
/// cancelled, timeout, or the browser dies (`alive` false, or
/// CDP errors persist while the endpoint is unreachable).
fn capture_on_page_ws(
    ws_url: &str,
    config: &BrowserCaptureConfig,
    alive: &mut dyn FnMut() -> bool,
) -> Result<HarvestResult, CaptureError> {
    let ws = WsClient::connect(ws_url).map_err(CaptureError::LaunchFailed)?;
    let mut cdp = Cdp { ws, next_id: 0 };
    let _ = cdp.call("Page.enable", json!({}));
    let _ = cdp.call("Network.enable", json!({}));
    let _ = cdp.call("Runtime.enable", json!({}));
    // Oracle: page.goto(loginUrl, domcontentloaded, 60s).catch(() => {})
    // — navigation errors (redirect chains, challenges) do not abort
    // the poll loop.
    let _ = cdp.call("Page.navigate", json!({"url": config.target.login_url}));

    let deadline = Instant::now() + config.timeout;
    let mut consecutive_cdp_errors = 0u32;
    loop {
        if config.cancel.load(Ordering::SeqCst) {
            return Err(CaptureError::Cancelled);
        }
        if !alive() {
            return Err(CaptureError::LaunchFailed(
                "browser window closed before login completed".into(),
            ));
        }
        // Poll first, then sleep (oracle sleeps one interval first;
        // checking immediately makes warm-profile re-login resolve in
        // one poll, which the oracle comment also promises).
        match harvest_from_cdp(&mut cdp, config) {
            Ok(harvest) if harvest.ready => return Ok(harvest),
            Ok(_) => consecutive_cdp_errors = 0,
            Err(e) => {
                // Page may be mid-navigation; CDP hiccups retry
                // next poll. A crashed/disconnected browser fails
                // every poll while its endpoint is unreachable —
                // surface that promptly instead of timing out, so
                // a pooled caller can discard the session.
                consecutive_cdp_errors += 1;
                if consecutive_cdp_errors >= 3 && !alive() {
                    return Err(CaptureError::LaunchFailed(format!(
                        "browser disconnected before login completed: {e}"
                    )));
                }
                if Instant::now() >= deadline {
                    return Err(CaptureError::LaunchFailed(e));
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(CaptureError::Timeout);
        }
        // Sleep in slices so cancellation is responsive.
        let mut remaining = config.poll_interval;
        while !remaining.is_zero() {
            if config.cancel.load(Ordering::SeqCst) {
                return Err(CaptureError::Cancelled);
            }
            let slice = remaining.min(Duration::from_millis(100));
            std::thread::sleep(slice);
            remaining -= slice;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_env_and_missing() {
        // Explicit non-existent path → None (no fallback guessing).
        let missing = std::env::temp_dir().join("openproxy-nonexistent-chrome-xyz");
        assert!(discover_browser_binary(Some(&missing)).is_none());
        // Explicit executable: this test binary itself (a real
        // native executable on every OS; /bin/sh does not exist
        // on Windows).
        let exe = std::env::current_exe().unwrap();
        assert_eq!(discover_browser_binary(Some(&exe)), Some(exe));
    }

    #[test]
    fn chunked_decode() {
        assert_eq!(
            decode_chunked("4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n"),
            "Wikipedia"
        );
    }

    #[test]
    fn cdp_endpoint_parsing_loopback_only() {
        assert_eq!(parse_cdp_http_port("http://127.0.0.1:9222"), Some(9222));
        assert_eq!(parse_cdp_http_port("http://localhost:9222/"), Some(9222));
        assert_eq!(parse_cdp_http_port("http://[::1]:9222"), Some(9222));
        assert_eq!(parse_cdp_http_port("http://example.com:9222"), None);
        assert_eq!(parse_cdp_http_port("https://127.0.0.1:9222"), None);
        assert_eq!(parse_cdp_http_port("http://127.0.0.1"), None);
        assert!(cdp_ws_is_loopback("ws://127.0.0.1:9222/devtools/page/abc"));
        assert!(!cdp_ws_is_loopback(
            "ws://example.com:9222/devtools/page/abc"
        ));
        // Unsupported endpoints are an honest LaunchFailed, never a
        // silent spawn-per-login fallback inside auth.
        let config = BrowserCaptureConfig::new(
            CaptureTarget {
                provider: "grok-web".into(),
                login_url: "http://127.0.0.1/login".into(),
                cookie_domain: "127.0.0.1".into(),
                token_sources: vec![],
                credential_from: None,
            },
            std::env::temp_dir().join("openproxy-cdp-endpoint-test"),
        );
        let err = capture_web_login_on_cdp(&config, "http://example.com:9222").unwrap_err();
        assert!(matches!(err, CaptureError::LaunchFailed(_)), "{err}");
        assert!(err.to_string().contains("loopback"), "{err}");
    }

    #[test]
    fn headless_mode_env() {
        // Default in test env is Auto unless the runner sets the var.
        let _ = HeadlessMode::from_env();
    }
}
