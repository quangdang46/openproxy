#![forbid(unsafe_code)]

//! Pooled reusable CDP browser sessions for the web executors
//! (chatgpt-web / deepseek-web / grok-web / perplexity-web /
//! gemini-web / muse-web / uc-web / veoaifree-web).
//!
//! Previously every web-executor request that needed a real browser
//! had to spawn one per request (or fail): process startup + profile
//! warm-up dominated latency and concurrent requests stampeded the
//! host. [`BrowserPool`] keeps up to `max_sessions` live sessions
//! keyed by profile (provider + account), reuses idle ones, evicts
//! idle/expired/unhealthy ones, bounds waiting with an acquire
//! timeout, and kills everything on [`BrowserPool::shutdown`] /
//! drop. When no Chrome/Chromium binary exists the pool returns an
//! honest [`BrowserError::Unavailable`] — it never fabricates a
//! session.
//!
//! The pool logic is generic over a session factory seam
//! ([`PooledSession`]) so lifecycle behaviour is unit-tested with
//! fakes; [`CdpBrowserPool`] is the real factory: it discovers a
//! browser binary (explicit config → `OPENPROXY_BROWSER_BIN` /
//! `CHROME_PATH` → `PATH` → Playwright/Puppeteer caches under
//! `OPENPROXY_BROWSER_CACHE` / `PLAYWRIGHT_BROWSERS_PATH` /
//! `~/.cache/ms-playwright`), spawns it headless with
//! `--remote-debugging-port=0` on loopback, waits for
//! `DevToolsActivePort`, and verifies CDP over
//! `GET /json/version` before the session enters the pool.
//!
//! Sandbox: Chrome's sandbox stays on for a normal desktop launch.
//! It is disabled (`--no-sandbox`) only when it cannot work or the
//! environment is already isolated: running as root, an explicit
//! `OPENPROXY_BROWSER_NO_SANDBOX=1` (containers), or a CI runner
//! (`CI`/`GITHUB_ACTIONS` — GitHub's Ubuntu image restricts
//! unprivileged user namespaces via AppArmor, so the preinstalled
//! Chrome aborts with SIGABRT on sandbox setup; the runner is
//! ephemeral and single-tenant). `OPENPROXY_BROWSER_NO_SANDBOX=0`
//! forces the sandbox back on except as root, where Chrome refuses
//! to start sandboxed at all. The oracle pool passed `--no-sandbox`
//! unconditionally; this keeps the desktop default safer while
//! still launching in root/container/CI environments.
//!
//! Coordinator seam: hold one `Arc<CdpBrowserPool>` in server state
//! (`CdpBrowserPool::new(BrowserPoolConfig::default())`), acquire
//! per web-executor request with
//! `pool.acquire(&browser_pool_key(provider, account_id))?`, drive
//! CDP via `lease.session().ws_url` / `.cdp_http_url`, call
//! `lease.discard()` after a crashed-page error so the session is
//! not reused, and `pool.shutdown()` on server stop.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Web executors that may need a pooled browser session.
pub const WEB_EXECUTOR_PROVIDERS: &[&str] = &[
    "chatgpt-web",
    "deepseek-web",
    "grok-web",
    "perplexity-web",
    "gemini-web",
    "muse-web",
    "uc-web",
    "veoaifree-web",
];

/// Pool/profile key for one provider account. Sessions are never
/// shared across accounts (cookies/profile isolation).
pub fn browser_pool_key(provider: &str, account_id: &str) -> String {
    format!("{provider}:{account_id}")
}

#[derive(Clone, Debug)]
pub struct BrowserPoolConfig {
    /// Hard cap on live sessions (idle + leased + launching).
    pub max_sessions: usize,
    /// Idle sessions older than this are evicted on acquire.
    pub idle_ttl: Duration,
    /// Sessions older than this are never reused.
    pub max_lifetime: Duration,
    /// How long `acquire` waits for a free slot.
    pub acquire_timeout: Duration,
    /// How long a launch may take to answer CDP.
    pub launch_timeout: Duration,
    /// Explicit browser binary; `None` = discover.
    pub browser_bin: Option<PathBuf>,
    pub headless: bool,
    /// Persistent per-key profile root; `None` = temp profiles
    /// deleted with the session.
    pub profile_root: Option<PathBuf>,
}

impl Default for BrowserPoolConfig {
    fn default() -> Self {
        Self {
            max_sessions: 4,
            idle_ttl: Duration::from_secs(300),
            max_lifetime: Duration::from_secs(3600),
            acquire_timeout: Duration::from_secs(30),
            launch_timeout: Duration::from_secs(30),
            browser_bin: None,
            headless: true,
            profile_root: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowserError {
    /// No usable browser binary / CDP endpoint on this host.
    Unavailable(String),
    /// Pool exhausted for the whole acquire timeout.
    Timeout,
    /// Launch attempted and failed.
    Launch(String),
    /// Pool already shut down.
    Closed,
}

impl BrowserError {
    pub fn is_unavailable(&self) -> bool {
        matches!(self, BrowserError::Unavailable(_))
    }
}

impl std::fmt::Display for BrowserError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BrowserError::Unavailable(m) => write!(f, "browser unavailable: {m}"),
            BrowserError::Timeout => write!(f, "browser pool acquire timed out"),
            BrowserError::Launch(m) => write!(f, "browser launch failed: {m}"),
            BrowserError::Closed => write!(f, "browser pool is shut down"),
        }
    }
}

impl std::error::Error for BrowserError {}

/// One pooled session. `shutdown` must release the underlying
/// process/resources; it is called exactly once per session.
pub trait PooledSession: Send {
    fn is_alive(&mut self) -> bool;
    fn shutdown(&mut self);
}

struct Entry<S> {
    session: S,
    created_at: Instant,
    idle_since: Instant,
}

struct Inner<S> {
    idle: HashMap<String, Vec<Entry<S>>>,
    /// Live sessions: idle + leased + launching reservations.
    total: usize,
    closed: bool,
    launched: u64,
    reused: u64,
    evicted: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BrowserPoolStats {
    pub total: usize,
    pub idle: usize,
    pub launched: u64,
    pub reused: u64,
    pub evicted: u64,
}

/// Generic session pool. `F` creates a session for a key; it runs
/// outside the pool lock (slot reserved first) so a slow launch
/// does not block releases.
pub struct BrowserPool<S, F>
where
    S: PooledSession,
    F: Fn(&str) -> Result<S, BrowserError> + Send + Sync,
{
    config: BrowserPoolConfig,
    factory: F,
    inner: Mutex<Inner<S>>,
    available: Condvar,
}

impl<S, F> BrowserPool<S, F>
where
    S: PooledSession,
    F: Fn(&str) -> Result<S, BrowserError> + Send + Sync,
{
    pub fn new(config: BrowserPoolConfig, factory: F) -> Self {
        let config = BrowserPoolConfig {
            max_sessions: config.max_sessions.max(1),
            ..config
        };
        Self {
            config,
            factory,
            inner: Mutex::new(Inner {
                idle: HashMap::new(),
                total: 0,
                closed: false,
                launched: 0,
                reused: 0,
                evicted: 0,
            }),
            available: Condvar::new(),
        }
    }

    pub fn config(&self) -> &BrowserPoolConfig {
        &self.config
    }

    pub fn stats(&self) -> BrowserPoolStats {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        BrowserPoolStats {
            total: inner.total,
            idle: inner.idle.values().map(Vec::len).sum(),
            launched: inner.launched,
            reused: inner.reused,
            evicted: inner.evicted,
        }
    }

    /// Acquire a session for `key`: reuse a healthy idle one,
    /// launch a new one under the cap, or wait up to
    /// `acquire_timeout` for a release/eviction.
    pub fn acquire(self: &Arc<Self>, key: &str) -> Result<BrowserLease<S, F>, BrowserError> {
        let deadline = Instant::now() + self.config.acquire_timeout;
        loop {
            let mut to_kill: Vec<S> = Vec::new();
            let action = {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                if inner.closed {
                    return Err(BrowserError::Closed);
                }
                // Evict expired/unhealthy idle sessions for this
                // key; other keys' idle sessions are evicted only
                // when the pool is full (below).
                {
                    let now = Instant::now();
                    let mut evicted = 0usize;
                    if let Some(entries) = inner.idle.get_mut(key) {
                        let mut i = 0;
                        while i < entries.len() {
                            let expired = now.duration_since(entries[i].idle_since)
                                > self.config.idle_ttl
                                || now.duration_since(entries[i].created_at)
                                    > self.config.max_lifetime;
                            if expired || !entries[i].session.is_alive() {
                                let entry = entries.remove(i);
                                evicted += 1;
                                to_kill.push(entry.session);
                            } else {
                                i += 1;
                            }
                        }
                    }
                    inner.total -= evicted;
                    inner.evicted += evicted as u64;
                }
                if let Some(entry) = inner.idle.get_mut(key).and_then(Vec::pop) {
                    inner.reused += 1;
                    Action::Reuse(entry)
                } else if inner.total < self.config.max_sessions {
                    inner.total += 1; // reserve the launch slot
                    Action::Launch
                } else {
                    // Full: evict the longest-idle session of any
                    // other key rather than queue behind it.
                    let victim = inner
                        .idle
                        .iter()
                        .filter(|(k, v)| k.as_str() != key && !v.is_empty())
                        .min_by_key(|(_, v)| {
                            v.iter()
                                .map(|e| e.idle_since)
                                .min()
                                .unwrap_or_else(Instant::now)
                        })
                        .map(|(k, _)| k.clone());
                    match victim {
                        Some(victim_key) => {
                            let mut evicted = false;
                            if let Some(entries) = inner.idle.get_mut(&victim_key)
                                && !entries.is_empty()
                            {
                                let idx = entries
                                    .iter()
                                    .enumerate()
                                    .min_by_key(|(_, e)| e.idle_since)
                                    .map(|(i, _)| i)
                                    .unwrap_or(0);
                                let entry = entries.remove(idx);
                                evicted = true;
                                to_kill.push(entry.session);
                            }
                            if evicted {
                                inner.total -= 1;
                                inner.evicted += 1;
                            }
                            inner.total += 1;
                            Action::Launch
                        }
                        None => Action::Wait,
                    }
                }
            };
            for mut s in to_kill {
                s.shutdown();
            }
            match action {
                Action::Reuse(entry) => {
                    return Ok(BrowserLease {
                        pool: self.clone(),
                        key: key.to_string(),
                        entry: Some(entry),
                        discard: false,
                    });
                }
                Action::Launch => match (self.factory)(key) {
                    Ok(session) => {
                        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        if inner.closed {
                            inner.total -= 1;
                            drop(inner);
                            let mut session = session;
                            session.shutdown();
                            self.available.notify_all();
                            return Err(BrowserError::Closed);
                        }
                        inner.launched += 1;
                        let now = Instant::now();
                        return Ok(BrowserLease {
                            pool: self.clone(),
                            key: key.to_string(),
                            entry: Some(Entry {
                                session,
                                created_at: now,
                                idle_since: now,
                            }),
                            discard: false,
                        });
                    }
                    Err(e) => {
                        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        inner.total -= 1;
                        drop(inner);
                        self.available.notify_all();
                        return Err(e);
                    }
                },
                Action::Wait => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(BrowserError::Timeout);
                    }
                    let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let wait = (deadline - now).min(Duration::from_millis(250));
                    let _ = self
                        .available
                        .wait_timeout(inner, wait)
                        .unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }

    fn release(&self, key: &str, mut entry: Entry<S>, discard: bool) {
        let now = Instant::now();
        let expired = now.duration_since(entry.created_at) > self.config.max_lifetime;
        let mut kill = None;
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if discard || expired || inner.closed || !entry.session.is_alive() {
                inner.total -= 1;
                if discard || expired {
                    inner.evicted += 1;
                }
                kill = Some(entry.session);
            } else {
                entry.idle_since = now;
                inner.idle.entry(key.to_string()).or_default().push(entry);
            }
        }
        if let Some(mut s) = kill {
            s.shutdown();
        }
        self.available.notify_all();
    }

    /// Close the pool: idle sessions are killed now, leased ones
    /// on release. Later acquires return [`BrowserError::Closed`].
    pub fn shutdown(&self) {
        let mut to_kill: Vec<S> = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.closed = true;
            let drained: Vec<Entry<S>> = inner
                .idle
                .drain()
                .flat_map(|(_, entries)| entries)
                .collect();
            inner.total -= drained.len();
            to_kill.extend(drained.into_iter().map(|e| e.session));
        }
        for mut s in to_kill {
            s.shutdown();
        }
        self.available.notify_all();
    }
}

enum Action<S> {
    Reuse(Entry<S>),
    Launch,
    Wait,
}

impl<S, F> Drop for BrowserPool<S, F>
where
    S: PooledSession,
    F: Fn(&str) -> Result<S, BrowserError> + Send + Sync,
{
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// A leased session; returns to the pool on drop unless
/// [`BrowserLease::discard`] was called or it died/expired.
pub struct BrowserLease<S, F>
where
    S: PooledSession,
    F: Fn(&str) -> Result<S, BrowserError> + Send + Sync,
{
    pool: Arc<BrowserPool<S, F>>,
    key: String,
    entry: Option<Entry<S>>,
    discard: bool,
}

impl<S, F> BrowserLease<S, F>
where
    S: PooledSession,
    F: Fn(&str) -> Result<S, BrowserError> + Send + Sync,
{
    pub fn session(&mut self) -> &mut S {
        &mut self.entry.as_mut().expect("lease entry").session
    }
    pub fn key(&self) -> &str {
        &self.key
    }
    /// Do not reuse this session (crashed page, poisoned profile…).
    pub fn discard(&mut self) {
        self.discard = true;
    }
}

impl<S, F> Drop for BrowserLease<S, F>
where
    S: PooledSession,
    F: Fn(&str) -> Result<S, BrowserError> + Send + Sync,
{
    fn drop(&mut self) {
        if let Some(entry) = self.entry.take() {
            self.pool.release(&self.key, entry, self.discard);
        }
    }
}

// ---------------------------------------------------------------------------
// Real CDP sessions
// ---------------------------------------------------------------------------

/// A live Chrome/Chromium process driven over CDP.
pub struct CdpBrowserSession {
    child: Child,
    /// `http://127.0.0.1:<port>` CDP HTTP endpoint.
    pub cdp_http_url: String,
    /// Browser-level `webSocketDebuggerUrl` from `/json/version`.
    pub ws_url: String,
    pub pid: u32,
    profile_dir: PathBuf,
    temp_profile: bool,
    dead: bool,
}

impl PooledSession for CdpBrowserSession {
    fn is_alive(&mut self) -> bool {
        if self.dead {
            return false;
        }
        match self.child.try_wait() {
            Ok(None) => true,
            _ => {
                self.dead = true;
                false
            }
        }
    }
    fn shutdown(&mut self) {
        // Tree kill, not leader-only kill: Chrome's renderer/
        // zygote/GPU children must not outlive the session (they
        // hold the profile dir removed below). Runs even when
        // `dead` is already set — `is_alive` may have reaped a
        // crashed leader while its children linger in the group;
        // terminate_child_tree probes the group first, so the
        // repeat call from Drop signals nothing once it is gone.
        openproxy_core::proc_util::terminate_child_tree(
            &mut self.child,
            openproxy_core::proc_util::DEFAULT_TERMINATE_GRACE,
        );
        self.dead = true;
        if self.temp_profile {
            let _ = std::fs::remove_dir_all(&self.profile_dir);
        }
    }
}

impl Drop for CdpBrowserSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub type CdpBrowserPool = BrowserPool<
    CdpBrowserSession,
    Box<dyn Fn(&str) -> Result<CdpBrowserSession, BrowserError> + Send + Sync>,
>;

impl CdpBrowserPool {
    /// Pool backed by real browser processes. Binary discovery is
    /// lazy (per launch) so a browser installed later is picked up;
    /// absence yields [`BrowserError::Unavailable`] on acquire.
    pub fn new_cdp(config: BrowserPoolConfig) -> Arc<Self> {
        let launch_config = config.clone();
        Arc::new(BrowserPool::new(
            config,
            Box::new(move |key: &str| launch_cdp_session(&launch_config, key))
                as Box<dyn Fn(&str) -> Result<CdpBrowserSession, BrowserError> + Send + Sync>,
        ))
    }
}

fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(p)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

fn scan_cache(root: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    // Bounded scan: a huge cache tree must not turn discovery
    // into an unbounded walk/allocation.
    if depth == 0 || out.len() >= 256 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_cache(&path, depth - 1, out);
        } else if matches!(
            path.file_name().and_then(|n| n.to_str()),
            Some(
                "chrome"
                    | "chromium"
                    | "chrome-headless-shell"
                    | "headless_shell"
                    | "chrome.exe"
                    | "chromium.exe"
                    | "chrome-headless-shell.exe"
                    | "headless_shell.exe",
            )
        ) && is_executable(&path)
        {
            out.push(path);
        }
    }
}

/// Discover a Chrome/Chromium binary: explicit path, env
/// (`OPENPROXY_BROWSER_BIN`, `CHROME_PATH`), `PATH`, the
/// well-known Windows Chrome install, then Playwright/Puppeteer
/// caches (`OPENPROXY_BROWSER_CACHE`, `PLAYWRIGHT_BROWSERS_PATH`,
/// `~/.cache/ms-playwright`,
/// `~/.cache/puppeteer`). Full chrome is preferred over
/// headless-shell when both are cached.
pub fn discover_browser_binary(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return is_executable(p).then(|| p.to_path_buf());
    }
    for var in ["OPENPROXY_BROWSER_BIN", "CHROME_PATH"] {
        if let Ok(v) = std::env::var(var)
            && !v.trim().is_empty()
            && is_executable(Path::new(v.trim()))
        {
            return Some(PathBuf::from(v.trim()));
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in [
                "chromium",
                "chromium-browser",
                "google-chrome",
                "google-chrome-stable",
                "chrome",
                "chrome-headless-shell",
            ] {
                // Windows executables carry .exe; a bare name never
                // matches a real file there.
                let candidate = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
                if is_executable(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    for var in ["OPENPROXY_BROWSER_CACHE", "PLAYWRIGHT_BROWSERS_PATH"] {
        if let Ok(v) = std::env::var(var)
            && !v.trim().is_empty()
        {
            roots.push(PathBuf::from(v.trim()));
        }
    }
    // Windows usually has no HOME; the profile dir is USERPROFILE,
    // and Playwright's default cache there is %LOCALAPPDATA%\ms-playwright.
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(home) = std::env::var(var)
            && !home.is_empty()
        {
            roots.push(PathBuf::from(&home).join(".cache/ms-playwright"));
            roots.push(PathBuf::from(home).join(".cache/puppeteer"));
            break;
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.is_empty()
    {
        roots.push(PathBuf::from(local).join("ms-playwright"));
    }
    // Well-known Windows Chrome install (mirrors auth::browser_capture);
    // Chrome is rarely on PATH there.
    for var in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
        if let Ok(base) = std::env::var(var) {
            let candidate = PathBuf::from(base)
                .join("Google")
                .join("Chrome")
                .join("Application")
                .join("chrome.exe");
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    let mut found = Vec::new();
    for root in &roots {
        // Cache layouts nest the binary ~3 levels deep
        // (chromium-1200/chrome-linux64/chrome); allow one more
        // for a wrapping `browsers/` directory.
        scan_cache(root, 5, &mut found);
    }
    found.sort_by_key(|p| {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        // Prefer full chrome/chromium over headless shells.
        u8::from(name.contains("headless") || name == "headless_shell")
    });
    found.into_iter().next()
}

fn sanitize_key(key: &str) -> String {
    let cleaned: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    if cleaned.is_empty() {
        "default".to_string()
    } else {
        cleaned
    }
}

fn running_as_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(1).map(str::to_string))
        })
        .is_some_and(|uid| uid == "0")
}

/// Parse a boolean env value: `1/true/yes/on` → `Some(true)`,
/// `0/false/no/off` → `Some(false)`, anything else/empty → `None`
/// (unset). Case-insensitive, surrounding whitespace ignored.
fn env_flag(value: Option<&str>) -> Option<bool> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Whether to launch with `--no-sandbox`. Pure so the policy is
/// unit-tested without mutating process env:
/// - root: always (Chrome refuses a sandboxed root launch);
/// - explicit `OPENPROXY_BROWSER_NO_SANDBOX` wins over CI;
/// - CI (`CI`/`GITHUB_ACTIONS` truthy): yes — hosted runners
///   restrict unprivileged user namespaces, so sandbox setup
///   aborts (SIGABRT) on an otherwise usable Chrome;
/// - otherwise: no, keep the sandbox on a normal desktop.
fn should_disable_sandbox(is_root: bool, explicit: Option<&str>, ci: Option<&str>) -> bool {
    if is_root {
        return true;
    }
    if let Some(v) = env_flag(explicit) {
        return v;
    }
    env_flag(ci).unwrap_or(false)
}

fn browser_no_sandbox() -> bool {
    let explicit = std::env::var("OPENPROXY_BROWSER_NO_SANDBOX").ok();
    let ci = std::env::var("CI")
        .ok()
        .filter(|v| env_flag(Some(v)).is_some())
        .or_else(|| std::env::var("GITHUB_ACTIONS").ok());
    should_disable_sandbox(running_as_root(), explicit.as_deref(), ci.as_deref())
}

/// Command-line arguments for one pooled launch. Pure builder so
/// the container/CI flag set is unit-tested directly.
fn launch_args(config: &BrowserPoolConfig, profile_dir: &Path, no_sandbox: bool) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--remote-debugging-port=0".into(),
        "--remote-debugging-address=127.0.0.1".into(),
        format!("--user-data-dir={}", profile_dir.display()),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-gpu".into(),
        // Containers/CI have a tiny /dev/shm; without this Chrome
        // crashes under memory pressure instead of using /tmp.
        "--disable-dev-shm-usage".into(),
        "--disable-extensions".into(),
    ];
    if config.headless {
        args.push("--headless=new".into());
    }
    if no_sandbox {
        // --no-zygote: the zygote exists to fork sandboxed
        // renderers; with the sandbox off it is one more process
        // that can fail in restricted containers.
        args.push("--no-sandbox".into());
        args.push("--disable-setuid-sandbox".into());
        args.push("--no-zygote".into());
    }
    args.push("about:blank".into());
    args
}

/// Tail of the browser's stderr log, for launch-failure errors.
/// A bare "exited (signal: 6)" is undiagnosable; Chrome usually
/// prints the sandbox/display reason before aborting.
fn stderr_tail(profile_dir: &Path) -> String {
    // Bounded tail read: a verbose browser can grow this log
    // without limit over a session's lifetime.
    let text = read_tail_capped(&profile_dir.join("browser-stderr.log"), 64 * 1024);
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let tail: String = text
        .chars()
        .rev()
        .take(2000)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("; browser stderr: {tail}")
}

/// Read at most the last `cap` bytes of a file as lossy UTF-8.
fn read_tail_capped(path: &Path, cap: usize) -> String {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > cap as u64 {
        let _ = file.seek(SeekFrom::Start(len - cap as u64));
    }
    let mut buf = Vec::new();
    let _ = file.take(cap as u64).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn launch_error(message: String, profile_dir: &Path) -> BrowserError {
    BrowserError::Launch(format!("{message}{}", stderr_tail(profile_dir)))
}

/// Minimal loopback HTTP GET for CDP discovery endpoints.
fn http_get_json(url: &str, timeout: Duration) -> Result<serde_json::Value, String> {
    use std::io::{Read as _, Write as _};
    let rest = url.strip_prefix("http://").ok_or("not http")?;
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let addr: std::net::SocketAddr = authority
        .parse()
        .map_err(|_| "bad CDP authority".to_string())?;
    // `timeout` is a total budget, not a per-read idle timeout:
    // a slow-drip CDP response must not stall launch past it.
    let deadline = Instant::now() + timeout;
    let mut stream =
        std::net::TcpStream::connect_timeout(&addr, timeout).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| e.to_string())?;
    stream.set_write_timeout(Some(timeout)).ok();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
    )
    .map_err(|e| e.to_string())?;
    // CDP's HTTP server may keep the connection alive despite
    // `Connection: close`, so read exactly Content-Length bytes
    // rather than to EOF (which would stall until read timeout).
    let mut raw_bytes: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(header_end) = raw_bytes
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|i| i + 4)
        {
            let headers = String::from_utf8_lossy(&raw_bytes[..header_end]).to_lowercase();
            let content_length = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok());
            match content_length {
                Some(len) if raw_bytes.len() >= header_end + len => {
                    raw_bytes.truncate(header_end + len);
                    break;
                }
                Some(_) => {}
                // No length: chunked or close-delimited; a
                // complete JSON body ends the read.
                None if raw_bytes[header_end..].ends_with(b"}") => break,
                None => {}
            }
        }
        if raw_bytes.len() > 1_000_000 {
            return Err("CDP response too large".to_string());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("CDP response timed out".to_string());
        }
        stream.set_read_timeout(Some(remaining)).ok();
        let n = stream.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        raw_bytes.extend_from_slice(&chunk[..n]);
    }
    let raw = String::from_utf8_lossy(&raw_bytes).to_string();
    let body = raw
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .ok_or("CDP response had no body")?;
    // Chunked transfer: strip chunk-size lines if JSON parse fails.
    serde_json::from_str(body).or_else(|_| {
        let joined: String = body
            .lines()
            .filter(|l| {
                let l = l.trim();
                !l.is_empty() && !l.chars().all(|c| c.is_ascii_hexdigit())
            })
            .collect();
        serde_json::from_str(&joined).map_err(|e| e.to_string())
    })
}

fn launch_cdp_session(
    config: &BrowserPoolConfig,
    key: &str,
) -> Result<CdpBrowserSession, BrowserError> {
    let bin = discover_browser_binary(config.browser_bin.as_deref()).ok_or_else(|| {
        BrowserError::Unavailable(
            "no Chrome/Chromium executable found — set OPENPROXY_BROWSER_BIN or \
             CHROME_PATH, install Chrome/Chromium, or point \
             OPENPROXY_BROWSER_CACHE at a Playwright browser cache"
                .to_string(),
        )
    })?;
    let (profile_dir, temp_profile) = match &config.profile_root {
        Some(root) => {
            let dir = root.join(sanitize_key(key));
            std::fs::create_dir_all(&dir)
                .map_err(|e| BrowserError::Launch(format!("profile dir: {e}")))?;
            (dir, false)
        }
        None => {
            let unique = format!(
                "openproxy-browser-{}-{}-{}",
                sanitize_key(key),
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            );
            let dir = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(&dir)
                .map_err(|e| BrowserError::Launch(format!("profile dir: {e}")))?;
            (dir, true)
        }
    };
    // A stale DevToolsActivePort from a previous run of a
    // persistent profile must not be read as this launch's port.
    let _ = std::fs::remove_file(profile_dir.join("DevToolsActivePort"));

    // Browser stderr goes to a log in the profile dir (truncated
    // per launch) so a launch abort carries Chrome's own reason;
    // a pipe nobody drains could block a verbose browser.
    let stderr_stdio = std::fs::File::create(profile_dir.join("browser-stderr.log"))
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let mut cmd = Command::new(&bin);
    cmd.args(launch_args(config, &profile_dir, browser_no_sandbox()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr_stdio);
    // Own process group so shutdown/launch-failure can tree-kill
    // Chrome's children with the leader (unix killpg; Windows
    // taskkill /T needs no spawn-time setup).
    openproxy_core::proc_util::own_process_group(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| BrowserError::Launch(format!("spawn {}: {e}", bin.display())))?;
    let pid = child.id();

    let deadline = Instant::now() + config.launch_timeout;
    let port_file = profile_dir.join("DevToolsActivePort");
    let port = loop {
        if let Ok(Some(status)) = child.try_wait() {
            let err = launch_error(
                format!("browser exited during launch ({status})"),
                &profile_dir,
            );
            // Leader is reaped; kill any children it left in its
            // process group before dropping the profile.
            openproxy_core::proc_util::terminate_child_tree(
                &mut child,
                openproxy_core::proc_util::DEFAULT_TERMINATE_GRACE,
            );
            if temp_profile {
                let _ = std::fs::remove_dir_all(&profile_dir);
            }
            return Err(err);
        }
        if let Ok(text) = std::fs::read_to_string(&port_file)
            && let Some(first) = text.lines().next()
            && let Ok(port) = first.trim().parse::<u16>()
            && port != 0
        {
            break port;
        }
        if Instant::now() >= deadline {
            openproxy_core::proc_util::terminate_child_tree(
                &mut child,
                openproxy_core::proc_util::DEFAULT_TERMINATE_GRACE,
            );
            let err = launch_error(
                "timed out waiting for DevToolsActivePort".to_string(),
                &profile_dir,
            );
            if temp_profile {
                let _ = std::fs::remove_dir_all(&profile_dir);
            }
            return Err(err);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let cdp_http_url = format!("http://127.0.0.1:{port}");
    // Verify CDP actually answers before pooling the session.
    // DevToolsActivePort can appear a beat before the HTTP server
    // accepts (and connect can transiently EAGAIN under load), so
    // retry until the launch deadline.
    let version = loop {
        match http_get_json(
            &format!("{cdp_http_url}/json/version"),
            Duration::from_secs(5),
        ) {
            Ok(v) => break v,
            Err(e) => {
                if Instant::now() >= deadline {
                    openproxy_core::proc_util::terminate_child_tree(
                        &mut child,
                        openproxy_core::proc_util::DEFAULT_TERMINATE_GRACE,
                    );
                    let err = launch_error(format!("CDP /json/version failed: {e}"), &profile_dir);
                    if temp_profile {
                        let _ = std::fs::remove_dir_all(&profile_dir);
                    }
                    return Err(err);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    };
    let ws_url = version
        .get("webSocketDebuggerUrl")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string();
    if ws_url.is_empty() {
        openproxy_core::proc_util::terminate_child_tree(
            &mut child,
            openproxy_core::proc_util::DEFAULT_TERMINATE_GRACE,
        );
        let err = launch_error(
            "CDP /json/version had no webSocketDebuggerUrl".to_string(),
            &profile_dir,
        );
        if temp_profile {
            let _ = std::fs::remove_dir_all(&profile_dir);
        }
        return Err(err);
    }
    Ok(CdpBrowserSession {
        child,
        cdp_http_url,
        ws_url,
        pid,
        profile_dir,
        temp_profile,
        dead: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fake {
        id: usize,
        alive: Arc<AtomicUsize>, // 1 = alive
        shutdowns: Arc<AtomicUsize>,
    }
    impl PooledSession for Fake {
        fn is_alive(&mut self) -> bool {
            self.alive.load(Ordering::SeqCst) == 1
        }
        fn shutdown(&mut self) {
            self.shutdowns.fetch_add(1, Ordering::SeqCst);
        }
    }

    type FakePool =
        BrowserPool<Fake, Box<dyn Fn(&str) -> Result<Fake, BrowserError> + Send + Sync>>;

    fn fake_pool(
        max: usize,
        idle_ttl: Duration,
        acquire_timeout: Duration,
    ) -> (Arc<FakePool>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let next = Arc::new(AtomicUsize::new(0));
        let shutdowns = Arc::new(AtomicUsize::new(0));
        let (n, s) = (next.clone(), shutdowns.clone());
        let pool = Arc::new(BrowserPool::new(
            BrowserPoolConfig {
                max_sessions: max,
                idle_ttl,
                acquire_timeout,
                ..BrowserPoolConfig::default()
            },
            Box::new(move |_key: &str| {
                Ok(Fake {
                    id: n.fetch_add(1, Ordering::SeqCst),
                    alive: Arc::new(AtomicUsize::new(1)),
                    shutdowns: s.clone(),
                })
            }) as Box<dyn Fn(&str) -> Result<Fake, BrowserError> + Send + Sync>,
        ));
        (pool, next, shutdowns)
    }

    #[test]
    fn reuse_same_key_launch_other_key() {
        let (pool, launched, _) = fake_pool(4, Duration::from_secs(60), Duration::from_secs(1));
        let id1 = pool.acquire("chatgpt-web:a").unwrap().session().id;
        let id2 = pool.acquire("chatgpt-web:a").unwrap().session().id;
        assert_eq!(id1, id2, "idle session must be reused");
        assert_eq!(launched.load(Ordering::SeqCst), 1);
        let id3 = pool.acquire("deepseek-web:a").unwrap().session().id;
        assert_ne!(id1, id3);
        let stats = pool.stats();
        assert_eq!(stats.launched, 2);
        assert_eq!(stats.reused, 1);
        assert_eq!(stats.idle, 2);
        pool.shutdown();
        assert_eq!(pool.stats().total, 0);
        assert!(matches!(pool.acquire("x"), Err(BrowserError::Closed)));
    }

    #[test]
    fn cap_timeout_and_cross_key_eviction() {
        let (pool, _, shutdowns) =
            fake_pool(1, Duration::from_secs(60), Duration::from_millis(150));
        let held = pool.acquire("grok-web:a").unwrap();
        // Same key, pool full, nothing idle: honest timeout.
        assert!(matches!(
            pool.acquire("grok-web:a"),
            Err(BrowserError::Timeout)
        ));
        drop(held);
        // Other key evicts the idle session instead of queueing.
        let other = pool.acquire("gemini-web:b").unwrap();
        assert_eq!(other.session_id_for_test(), 1);
        assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
        assert_eq!(pool.stats().evicted, 1);
    }

    #[test]
    fn idle_ttl_discard_and_dead_sessions_not_reused() {
        let (pool, launched, shutdowns) =
            fake_pool(2, Duration::from_millis(30), Duration::from_secs(1));
        drop(pool.acquire("k").unwrap());
        std::thread::sleep(Duration::from_millis(60));
        drop(pool.acquire("k").unwrap()); // expired idle -> relaunch
        assert_eq!(launched.load(Ordering::SeqCst), 2);
        assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
        // Discard forces relaunch.
        let mut lease = pool.acquire("k").unwrap();
        lease.discard();
        drop(lease);
        drop(pool.acquire("k").unwrap());
        assert_eq!(launched.load(Ordering::SeqCst), 3);
        pool.shutdown();
    }

    #[test]
    fn factory_unavailable_is_honest_and_frees_slot() {
        let pool = Arc::new(BrowserPool::new(
            BrowserPoolConfig {
                max_sessions: 1,
                ..BrowserPoolConfig::default()
            },
            |_key: &str| -> Result<Fake, BrowserError> {
                Err(BrowserError::Unavailable("no binary".into()))
            },
        ));
        let err = pool.acquire("chatgpt-web:a").err().unwrap();
        assert!(err.is_unavailable());
        assert_eq!(pool.stats().total, 0, "failed launch frees the slot");
    }

    #[test]
    fn sandbox_policy_root_explicit_ci_desktop() {
        // Desktop default: sandbox stays on.
        assert!(!should_disable_sandbox(false, None, None));
        assert!(!should_disable_sandbox(false, None, Some("false")));
        assert!(!should_disable_sandbox(false, Some(""), None));
        // CI runner (GitHub Ubuntu userns/AppArmor SIGABRT): off.
        assert!(should_disable_sandbox(false, None, Some("true")));
        assert!(should_disable_sandbox(false, None, Some("1")));
        // Explicit env wins over CI, both ways.
        assert!(should_disable_sandbox(false, Some("1"), None));
        assert!(should_disable_sandbox(false, Some(" true "), None));
        assert!(!should_disable_sandbox(false, Some("0"), Some("true")));
        // Root: always off (Chrome refuses sandboxed root), even
        // against an explicit 0.
        assert!(should_disable_sandbox(true, None, None));
        assert!(should_disable_sandbox(true, Some("0"), None));
        // Garbage values are treated as unset, not as truthy.
        assert!(!should_disable_sandbox(false, Some("banana"), None));
        assert!(should_disable_sandbox(false, Some("banana"), Some("true")));
    }

    #[test]
    fn launch_args_container_flags_only_when_no_sandbox() {
        let config = BrowserPoolConfig::default();
        let dir_owned = std::env::temp_dir().join("openproxy-pool-profile");
        let dir = dir_owned.as_path();
        let sandboxed = launch_args(&config, dir, false);
        assert!(sandboxed.iter().any(|a| a == "--headless=new"));
        assert!(sandboxed.iter().any(|a| a == "--disable-dev-shm-usage"));
        assert!(sandboxed.iter().any(|a| a == "--remote-debugging-port=0"));
        assert!(!sandboxed.iter().any(|a| a == "--no-sandbox"));
        assert_eq!(sandboxed.last().map(String::as_str), Some("about:blank"));

        let ci = launch_args(&config, dir, true);
        for flag in ["--no-sandbox", "--disable-setuid-sandbox", "--no-zygote"] {
            assert!(ci.iter().any(|a| a == flag), "missing {flag}: {ci:?}");
        }
        assert_eq!(ci.last().map(String::as_str), Some("about:blank"));
    }

    #[test]
    fn real_headless_pool_reuses_and_cleans_up() {
        // Local fixture: use the workspace browser cache when the
        // env does not already point at a browser.
        let mut browser_bin = discover_browser_binary(None);
        if browser_bin.is_none() {
            let cache = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../..")
                .join("openproxy-work/browser-cache/browsers");
            let mut found = Vec::new();
            scan_cache(&cache, 5, &mut found);
            found.sort_by_key(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.contains("headless"))
            });
            browser_bin = found.into_iter().next();
        }
        let Some(browser_bin) = browser_bin else {
            eprintln!("skipping real browser pool test: no browser binary");
            return;
        };
        // A present-but-unlaunchable browser is a FAILURE, not a
        // skip: launch_args/browser_no_sandbox carry the CI/
        // container flags (--no-sandbox under CI/root/explicit env,
        // --disable-dev-shm-usage), so on GitHub Ubuntu this must
        // launch; if it still aborts, the error includes Chrome's
        // stderr tail for diagnosis.
        let pool = CdpBrowserPool::new_cdp(BrowserPoolConfig {
            max_sessions: 2,
            launch_timeout: Duration::from_secs(30),
            browser_bin: Some(browser_bin),
            ..BrowserPoolConfig::default()
        });
        let (pid1, ws1) = {
            let mut lease = pool.acquire("chatgpt-web:test").unwrap();
            (lease.session().pid, lease.session().ws_url.clone())
        };
        assert!(ws1.starts_with("ws://127.0.0.1:"), "{ws1}");
        let pid2 = {
            let mut lease = pool.acquire("chatgpt-web:test").unwrap();
            lease.session().pid
        };
        assert_eq!(pid1, pid2, "second acquire must reuse the process");
        assert_eq!(pool.stats().launched, 1);
        assert_eq!(pool.stats().reused, 1);
        pool.shutdown();
        assert_eq!(pool.stats().total, 0);
        // Process is gone after shutdown (/proc is Linux-only;
        // on macOS/Windows this assert would pass vacuously).
        #[cfg(target_os = "linux")]
        {
            std::thread::sleep(Duration::from_millis(100));
            assert!(
                !Path::new(&format!("/proc/{pid1}")).exists(),
                "browser pid {pid1} still running after shutdown"
            );
        }
        #[cfg(not(target_os = "linux"))]
        let _ = pid1;
    }

    impl<F> BrowserLease<Fake, F>
    where
        F: Fn(&str) -> Result<Fake, BrowserError> + Send + Sync,
    {
        fn session_id_for_test(mut self) -> usize {
            self.session().id
        }
    }
}
