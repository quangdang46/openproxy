#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};
use std::collections::HashMap;
#[cfg(unix)]
use std::io::{Read, Write};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SOCKET_FILE: &str = "mcode-auth-lease-v1.sock";
const CAPABILITY_FILE: &str = "mcode-auth-lease-v1.cap";
const WINDOWS_PIPE_PREFIX: &str = "\\\\.\\pipe\\mcode-auth-lease-";
const MAX_FRAME_BYTES: usize = 64 * 1024;

fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// Node `path` arg type error description (corpus-pinned wording).
fn path_received(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => format!("type boolean ({b})"),
        Value::Number(n) => format!("type number ({})", n.as_f64().unwrap_or(f64::NAN)),
        Value::String(_) => "type string".to_string(),
        Value::Array(_) => "an instance of Array".to_string(),
        Value::Object(o) => {
            let _ = o;
            "an instance of Object".to_string()
        }
    }
}

fn path_arg_err(v: &Value) -> String {
    format!(
        "The \"path\" argument must be of type string. Received {}",
        path_received(v)
    )
}

fn is_abs_posix(p: &str) -> bool {
    p.starts_with('/')
}

fn is_abs_win32(p: &str) -> bool {
    let b = p.as_bytes();
    if b.is_empty() {
        return false;
    }
    if b[0] == b'\\' || b[0] == b'/' {
        return true;
    }
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

/// POSIX `path.normalize` subset: collapse `.`/`..`/duplicate `/`.
fn posix_normalize(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let abs = p.starts_with('/');
    let trailing = p.ends_with('/');
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => match out.last() {
                Some(&"..") => {
                    if !abs {
                        out.push("..");
                    }
                }
                Some(_) => {
                    out.pop();
                }
                None => {
                    if !abs {
                        out.push("..");
                    }
                }
            },
            x => out.push(x),
        }
    }
    let mut res = if abs {
        format!("/{}", out.join("/"))
    } else {
        out.join("/")
    };
    if res.is_empty() {
        res = ".".to_string();
    }
    if trailing && !res.ends_with('/') {
        res.push('/');
    }
    res
}

/// win32 `path.normalize` subset: `\` separators, drive prefix kept.
fn win32_normalize(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let trailing = p.ends_with('\\') || p.ends_with('/');
    let b = p.as_bytes();
    let (prefix, rest, abs) = if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let drive_abs = b.len() >= 3 && (b[2] == b'\\' || b[2] == b'/');
        (
            p[..2].to_string(),
            &p[if drive_abs { 3 } else { 2 }..],
            drive_abs,
        )
    } else if b[0] == b'\\' || b[0] == b'/' {
        ("\\\\".to_string(), p.trim_start_matches(['\\', '/']), true)
    } else {
        (String::new(), p, false)
    };
    let mut out: Vec<&str> = Vec::new();
    for seg in rest.split(['\\', '/']) {
        match seg {
            "" | "." => {}
            ".." => match out.last() {
                Some(&"..") => {
                    if !abs {
                        out.push("..");
                    }
                }
                Some(_) => {
                    out.pop();
                }
                None => {
                    if !abs {
                        out.push("..");
                    }
                }
            },
            x => out.push(x),
        }
    }
    let mut res = prefix;
    if abs && !res.ends_with('\\') {
        res.push('\\');
    }
    res.push_str(&out.join("\\"));
    if trailing && !res.is_empty() && !res.ends_with('\\') {
        res.push('\\');
    }
    if res.is_empty() { ".".to_string() } else { res }
}

fn strip_trailing_seps(s: &str) -> &str {
    s.trim_end_matches(['\\', '/'])
}

/// `isLeaseConnection(credentials)` — `credentials?.authType === "mcode-lease"`.
pub fn is_lease_connection(credentials: Value) -> Result<Value, String> {
    Ok(Value::Bool(
        prop(&credentials, "authType") == Some(&Value::String("mcode-lease".to_string())),
    ))
}

/// `resolveMcodeDataDir(credentials)`: per-connection override → env →
/// default `~/.minimax`.
pub fn resolve_mcode_data_dir(credentials: Value) -> Result<Value, String> {
    let override_ =
        prop(&credentials, "providerSpecificData").and_then(|psd| prop(psd, "mcodeDataDir"));
    if let Some(Value::String(s)) = override_ {
        let t = s.trim();
        if !t.is_empty() {
            return Ok(Value::String(resolve_path(t)));
        }
    }
    if let Ok(env) = std::env::var("MINIMAX_DESKTOP_DATA_DIR") {
        let t = env.trim();
        if !t.is_empty() {
            return Ok(Value::String(resolve_path(t)));
        }
    }
    // Windows usually has no HOME; the profile dir is USERPROFILE.
    let home = std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var("USERPROFILE").ok())
        .unwrap_or_default();
    Ok(Value::String(format!("{home}/.minimax")))
}

/// `path.resolve(p)` subset: absolute paths normalize; relative ones
/// resolve against cwd.
fn resolve_path(p: &str) -> String {
    if is_abs_posix(p) || is_abs_win32(p) {
        if is_abs_win32(p) && !p.starts_with('/') {
            return win32_normalize(p);
        }
        return posix_normalize(p);
    }
    let cwd = std::env::current_dir()
        .map(|d| d.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    posix_normalize(&format!("{cwd}/{p}"))
}

/// `resolveLeaseEndpoint(dataDir, platform?)`.
pub fn resolve_lease_endpoint(data_dir: Value, platform: Option<Value>) -> Result<Value, String> {
    // JS default parameter: only `undefined` (absent / $undefined
    // marker) falls back to `process.platform`; any other value is
    // compared with === "win32" as-is.
    let is_undef_plat = match &platform {
        None => true,
        Some(v) => v
            .as_object()
            .is_some_and(|o| o.len() == 1 && o.contains_key("$undefined")),
    };
    let plat = if is_undef_plat {
        if cfg!(windows) {
            "win32".to_string()
        } else if cfg!(target_os = "macos") {
            "darwin".to_string()
        } else {
            "linux".to_string()
        }
    } else {
        match &platform {
            Some(Value::String(s)) => s.clone(),
            _ => String::new(),
        }
    };
    let dir_str = match &data_dir {
        Value::String(s) => s.clone(),
        _ => return Err(path_arg_err(&data_dir)),
    };
    if plat == "win32" {
        if !is_abs_win32(&dir_str) {
            return Err("dataDir must be an absolute path on Windows.".to_string());
        }
        let canonical = strip_trailing_seps(&win32_normalize(&dir_str)).to_string();
        let digest = sha256_hex16(&canonical.to_lowercase());
        let mut m = Map::new();
        m.insert("transport".to_string(), Value::String("pipe".to_string()));
        m.insert(
            "endpoint".to_string(),
            Value::String(format!("{WINDOWS_PIPE_PREFIX}{digest}")),
        );
        m.insert(
            "capabilityFile".to_string(),
            Value::String(format!("{canonical}\\run\\{CAPABILITY_FILE}")),
        );
        return Ok(Value::Object(m));
    }
    if !is_abs_posix(&dir_str) {
        return Err("dataDir must be an absolute path.".to_string());
    }
    let canonical = strip_trailing_seps(&posix_normalize(&dir_str)).to_string();
    let mut m = Map::new();
    m.insert("transport".to_string(), Value::String("unix".to_string()));
    m.insert(
        "endpoint".to_string(),
        Value::String(format!("{canonical}/run/{SOCKET_FILE}")),
    );
    m.insert(
        "capabilityFile".to_string(),
        Value::String(format!("{canonical}/run/{CAPABILITY_FILE}")),
    );
    Ok(Value::Object(m))
}

fn sha256_hex16(s: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    let out = h.finalize();
    out.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

const AUTH_LEASE_MAX_MIN_VALIDITY_MS: i64 = 5 * 60 * 1000;

/// `readCapability(dataDir)` (`minimaxCodeLease.js:99`): trim the
/// capability file; `BROKER_UNAVAILABLE` on read failure or content
/// that is not `[A-Za-z0-9_-]{43}`.
pub fn read_capability(data_dir: Value) -> Result<Value, String> {
    let endpoint = resolve_lease_endpoint(data_dir, None)?;
    let capability_file = endpoint
        .get("capabilityFile")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let cap = std::fs::read_to_string(&capability_file)
        .map_err(|e| {
            let code = if e.kind() == std::io::ErrorKind::NotFound {
                "ENOENT"
            } else if e.kind() == std::io::ErrorKind::PermissionDenied {
                "EACCES"
            } else {
                ""
            };
            let detail = if code.is_empty() {
                e.to_string()
            } else {
                code.to_string()
            };
            format!(
                "Cannot read capability file {capability_file}. Is the MiniMax Code desktop app installed and logged in on this machine? ({detail})"
            )
        })?
        .trim()
        .to_string();
    if cap.len() != 43
        || !cap
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Capability file has unexpected content.".to_string());
    }
    Ok(Value::String(cap))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(unix)]
fn unix_socket_roundtrip(
    endpoint: &str,
    frame: &[u8],
    timeout_ms: i64,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let mut sock = std::os::unix::net::UnixStream::connect(endpoint).map_err(|e| {
        format!(
            "Cannot reach auth broker at {endpoint}: {e}. Is the MiniMax Code desktop app running?"
        )
    })?;
    let _ = sock.set_read_timeout(Some(timeout));
    let _ = sock.set_write_timeout(Some(timeout));
    sock.write_all(frame).map_err(|e| {
        format!(
            "Cannot reach auth broker at {endpoint}: {e}. Is the MiniMax Code desktop app running?"
        )
    })?;
    let mut hdr = [0u8; 4];
    sock.read_exact(&mut hdr).map_err(|_| {
        if timeout_ms > 0 {
            format!("Broker did not respond within {timeout_ms}ms.")
        } else {
            "Broker closed the connection early.".to_string()
        }
    })?;
    let len = u32::from_be_bytes(hdr) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err("Broker sent an invalid frame length.".to_string());
    }
    let mut buf = vec![0u8; len];
    sock.read_exact(&mut buf).map_err(|_| {
        if timeout_ms > 0 {
            format!("Broker did not respond within {timeout_ms}ms.")
        } else {
            "Broker closed the connection early.".to_string()
        }
    })?;
    Ok(buf)
}

#[cfg(not(unix))]
fn unix_socket_roundtrip(
    endpoint: &str,
    _frame: &[u8],
    _timeout_ms: i64,
    _timeout: Duration,
) -> Result<Vec<u8>, String> {
    Err(format!(
        "Unix socket transport unavailable on this platform ({endpoint})"
    ))
}

/// Windows named-pipe roundtrip: pipes are file-addressable
/// (`\\.\pipe\...`), so a plain `File` read/write carries the frame.
#[cfg(windows)]
fn pipe_roundtrip(endpoint: &str, frame: &[u8]) -> Result<Vec<u8>, String> {
    use std::io::{Read, Write};
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(endpoint)
        .map_err(|e| format!("Broker pipe unavailable: {e}"))?;
    pipe.write_all(frame)
        .map_err(|e| format!("Broker pipe write failed: {e}"))?;
    let mut hdr = [0u8; 4];
    pipe.read_exact(&mut hdr)
        .map_err(|_| "Broker closed the connection early.".to_string())?;
    let len = u32::from_be_bytes(hdr) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err("Broker sent an invalid frame length.".to_string());
    }
    let mut buf = vec![0u8; len];
    pipe.read_exact(&mut buf)
        .map_err(|_| "Broker closed the connection early.".to_string())?;
    Ok(buf)
}

/// `sendRequest` — one length-prefixed JSON frame over the unix socket
/// or Windows named pipe (`minimaxCodeLease.js:163`).
fn send_request(
    endpoint: &str,
    transport: &str,
    request: &Value,
    timeout_ms: i64,
) -> Result<Value, String> {
    if transport != "unix" && transport != "pipe" {
        return Err(format!("Unknown lease transport: {transport} ({endpoint})"));
    }
    let payload = serde_json::to_string(request)
        .map_err(|e| format!("TypeError: {e}"))?
        .into_bytes();
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES {
        return Err("Frame payload out of bounds.".to_string());
    }
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(&payload);

    let timeout = Duration::from_millis(timeout_ms.max(0) as u64);
    let response = if transport == "pipe" {
        #[cfg(windows)]
        {
            pipe_roundtrip(endpoint, &frame)?
        }
        #[cfg(not(windows))]
        {
            return Err(format!(
                "Named-pipe lease transport is Windows-only ({endpoint})"
            ));
        }
    } else {
        unix_socket_roundtrip(endpoint, &frame, timeout_ms, timeout)?
    };
    let text =
        String::from_utf8(response).map_err(|_| "Broker sent a non-JSON frame.".to_string())?;
    serde_json::from_str(&text).map_err(|_| "Broker sent a non-JSON frame.".to_string())
}

/// `assertOk` (`minimaxCodeLease.js:154`): known broker error codes pass
/// through with their frozen message; anything else is INTERNAL_ERROR.
fn assert_ok(response: &Value) -> Result<Value, String> {
    const MESSAGES: &[(&str, &str)] = &[
        ("AUTH_REQUIRED", "Desktop authentication is required."),
        (
            "BROKER_UNAVAILABLE",
            "Desktop authentication integration is unavailable.",
        ),
        (
            "CAPABILITY_REJECTED",
            "Desktop authentication capability was rejected.",
        ),
        (
            "PROTOCOL_MISMATCH",
            "Desktop authentication protocol is incompatible.",
        ),
        (
            "INVALID_REQUEST",
            "Desktop authentication request is invalid.",
        ),
        ("INTERNAL_ERROR", "Desktop authentication request failed."),
    ];
    if response.get("ok") == Some(&Value::Bool(true)) {
        return Ok(response.get("result").cloned().unwrap_or(Value::Null));
    }
    let code = response
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(Value::as_str)
        .filter(|c| MESSAGES.iter().any(|(k, _)| k == c))
        .unwrap_or("INTERNAL_ERROR");
    let message = MESSAGES
        .iter()
        .find(|(k, _)| *k == code)
        .map(|(_, m)| *m)
        .unwrap_or("Desktop authentication request failed.");
    Err(message.to_string())
}

fn endpoint_parts(data_dir: &Value) -> Result<(String, String, String), String> {
    let ep = resolve_lease_endpoint(data_dir.clone(), None)?;
    Ok((
        ep.get("endpoint")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        ep.get("transport")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        read_capability(data_dir.clone())?
            .as_str()
            .unwrap_or_default()
            .to_string(),
    ))
}

/// `encodeFrame(value)`: JSON + 4-byte BE length prefix, bounds-checked.
/// Returns the wire marker `{"$buffer": [...]}` like the scaffold.
pub fn encode_frame(value: Value) -> Result<Value, String> {
    let payload = serde_json::to_string(&value)
        .map_err(|e| format!("TypeError: {e}"))?
        .into_bytes();
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES {
        return Err("Frame payload out of bounds.".to_string());
    }
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(&payload);
    Ok(serde_json::json!({
        "$buffer": frame.iter().map(|b| Value::from(*b)).collect::<Vec<_>>()
    }))
}

fn timeout_or(v: Option<f64>, default_ms: i64) -> i64 {
    match v {
        Some(n) if n.is_finite() => n as i64,
        _ => default_ms,
    }
}

/// `requestStatus` (`minimaxCodeLease.js:210`).
pub async fn request_status(data_dir: Value, timeout_ms: Option<f64>) -> Result<Value, String> {
    let timeout = timeout_or(timeout_ms, 5000);
    let (endpoint, transport, capability) = endpoint_parts(&data_dir)?;
    let request = json!({
        "version": 1,
        "requestId": format!("9r-status-{}", now_ms()),
        "capability": capability,
        "method": "status",
    });
    // ponytail: std unix socket is blocking; run it inline (lease traffic is
    // rare). Add an executor/blocking pool when this blocks request threads.
    let response = send_request(&endpoint, &transport, &request, timeout)?;
    let result = assert_ok(&response)?;
    Ok(json!({
        "status": result.get("status").cloned().unwrap_or(Value::Null),
        "generation": result.get("generation").cloned().unwrap_or(Value::Null),
        "expiresAtMs": result.get("expiresAtMs").cloned().unwrap_or(Value::Null),
    }))
}

/// `requestLease` (`minimaxCodeLease.js:227`).
pub async fn request_lease(
    data_dir: Value,
    min_validity_ms: Option<Value>,
    timeout_ms: Option<f64>,
) -> Result<Value, String> {
    let timeout = timeout_or(timeout_ms, 10000);
    // JS `Math.floor(minValidityMs)` on undefined → NaN → clamped stays NaN;
    // the broker sees null. Finite inputs clamp to [0, MAX].
    let clamped: Value = match &min_validity_ms {
        Some(Value::Number(n)) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_finite() {
                json!(f.floor().clamp(0.0, AUTH_LEASE_MAX_MIN_VALIDITY_MS as f64) as i64)
            } else {
                Value::Null
            }
        }
        _ => Value::Null,
    };
    let (endpoint, transport, capability) = endpoint_parts(&data_dir)?;
    let request = json!({
        "version": 1,
        "requestId": format!("9r-lease-{}", now_ms()),
        "capability": capability,
        "method": "lease",
        "minValidityMs": clamped,
    });
    let response = send_request(&endpoint, &transport, &request, timeout)?;
    let result = assert_ok(&response)?;
    Ok(json!({
        "accessToken": result.get("accessToken").cloned().unwrap_or(Value::Null),
        "expiresAtMs": result.get("expiresAtMs").cloned().unwrap_or(Value::Null),
        "generation": result.get("generation").cloned().unwrap_or(Value::Null),
    }))
}

// ─── Lease cache ──────────────────────────────────────────────────────────────
// 60s refresh margin (`minimaxCodeLease.js:257`): a cached token is reused
// while `expiresAtMs - now > 60000`; otherwise a fresh lease is requested.
// ponytail: single-flight is approximated by holding the lock across the
// socket round-trip — concurrent callers queue instead of sharing one
// promise. Add a condvar/shared-future when contention actually shows up.

const REFRESH_MARGIN_MS: i64 = 60 * 1000;

struct LeaseCache {
    cached: Option<Value>,
}

static LEASE_CACHES: Mutex<Option<HashMap<String, LeaseCache>>> = Mutex::new(None);

fn caches() -> std::sync::MutexGuard<'static, Option<HashMap<String, LeaseCache>>> {
    let mut g = LEASE_CACHES.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        *g = Some(HashMap::new());
    }
    g
}

fn cached_fresh(cached: &Option<Value>) -> Option<Value> {
    let token = cached.as_ref()?;
    let expires = token.get("expiresAtMs")?.as_i64()?;
    if expires - now_ms() > REFRESH_MARGIN_MS {
        Some(token.clone())
    } else {
        None
    }
}

fn manager_get_token(data_dir: &str) -> Result<Value, String> {
    let mut guard = caches();
    let map = guard.as_mut().expect("caches() initializes");
    let entry = map
        .entry(data_dir.to_string())
        .or_insert(LeaseCache { cached: None });
    if let Some(token) = cached_fresh(&entry.cached) {
        return Ok(token);
    }
    let token = request_lease(
        Value::String(data_dir.to_string()),
        Some(json!(AUTH_LEASE_MAX_MIN_VALIDITY_MS)),
        None,
    );
    // request_lease is async but never awaits: block on it. SAFETY: none —
    // plain poll of a ready future.
    let token = futures_block_on(token);
    let token = token?;
    entry.cached = Some(token.clone());
    Ok(token)
}

fn futures_block_on<F: std::future::Future>(fut: F) -> F::Output {
    use std::task::{Context, Poll};
    let mut fut = Box::pin(fut);
    let noop = std::task::Waker::noop().clone();
    let mut cx = Context::from_waker(&noop);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

/// `createTokenManager({requestLease, log})` — the manager object is
/// represented as `{"$leaseManager": <dataDir or "">}`; state lives in the
/// module cache keyed by that dir. A custom `requestLease` fn cannot cross
/// the Value bridge, so it is ignored (broker socket is used).
pub fn create_token_manager(arg0: Option<Value>) -> Result<Value, String> {
    let dir = arg0
        .as_ref()
        .and_then(|o| o.get("dataDir"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok(json!({"$leaseManager": dir}))
}

/// `getLeaseManager(dataDir, log)` — same module cache as
/// `createTokenManager`, keyed explicitly by data dir.
pub fn get_lease_manager(data_dir: Value, _log: Value) -> Result<Value, String> {
    let dir = match &data_dir {
        Value::String(s) => s.clone(),
        _ => return Err(path_arg_err(&data_dir)),
    };
    Ok(json!({"$leaseManager": dir}))
}

fn manager_dir(manager: &Value) -> String {
    manager
        .get("$leaseManager")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `manager.getToken(dataDir)` — cached-fresh fast path, else lease.
pub fn get_token(manager: Value, data_dir: Value) -> Result<Value, String> {
    let dir = match &data_dir {
        Value::String(s) if !s.is_empty() => s.clone(),
        _ => manager_dir(&manager),
    };
    manager_get_token(&dir)
}

/// `manager.invalidate(reason)` — drop the cached token for the manager dir.
pub fn invalidate_token(manager: Value, _reason: Value) -> Result<Value, String> {
    let dir = manager_dir(&manager);
    if let Some(map) = caches().as_mut()
        && let Some(entry) = map.get_mut(&dir)
    {
        entry.cached = None;
    }
    Ok(Value::Null)
}

/// `getLeaseToken(credentials, log)`.
pub async fn get_lease_token(credentials: Value, log: Value) -> Result<Value, String> {
    let data_dir = resolve_mcode_data_dir(credentials)?;
    let _ = get_lease_manager(data_dir.clone(), log)?;
    let dir = data_dir.as_str().unwrap_or_default().to_string();
    manager_get_token(&dir)
}

/// `invalidateLeaseToken(credentials, reason, log)`.
pub fn invalidate_lease_token(
    credentials: Value,
    reason: Value,
    log: Value,
) -> Result<Value, String> {
    let data_dir = resolve_mcode_data_dir(credentials)?;
    let manager = get_lease_manager(data_dir, log)?;
    invalidate_token(manager, reason)
}

/// Port of class `FrameDecoder` (buffered length-prefixed JSON frames).
pub struct FrameDecoder {
    buffer: Vec<u8>,
}

impl FrameDecoder {
    pub fn new() -> Result<Self, String> {
        Ok(Self { buffer: Vec::new() })
    }

    /// `push(chunk)` → array of decoded frames so far-available.
    /// `chunk` crosses the wire as `{"$buffer": [...]}`/`{"$bytes": [...]}`.
    pub fn push(&mut self, chunk: Value) -> Result<Value, String> {
        let bytes = chunk_bytes(&chunk)?;
        self.buffer.extend_from_slice(&bytes);
        let mut frames = Vec::new();
        loop {
            if self.buffer.len() < 4 {
                break;
            }
            let payload_len = u32::from_be_bytes([
                self.buffer[0],
                self.buffer[1],
                self.buffer[2],
                self.buffer[3],
            ]) as usize;
            if payload_len == 0 || payload_len > MAX_FRAME_BYTES {
                return Err("Broker sent an invalid frame length.".to_string());
            }
            if self.buffer.len() < 4 + payload_len {
                break;
            }
            let payload: Vec<u8> = self.buffer.drain(..4 + payload_len).skip(4).collect();
            let text = String::from_utf8(payload)
                .map_err(|_| "Broker sent a non-JSON frame.".to_string())?;
            let v: Value = serde_json::from_str(&text)
                .map_err(|_| "Broker sent a non-JSON frame.".to_string())?;
            frames.push(v);
        }
        Ok(Value::Array(frames))
    }
}

fn chunk_bytes(chunk: &Value) -> Result<Vec<u8>, String> {
    if let Some(s) = chunk.as_str() {
        return Ok(s.as_bytes().to_vec());
    }
    // `Buffer.from(array)` applies ToUint8 per element: numbers wrap
    // mod 256, everything else becomes 0 (corpus: ["a", 1] -> [0, 1]).
    let to_bytes = |arr: &[Value]| -> Vec<u8> {
        arr.iter()
            .map(|n| n.as_u64().map(|x| (x % 256) as u8).unwrap_or(0))
            .collect()
    };
    for tag in ["$buffer", "$bytes"] {
        if let Some(arr) = prop(chunk, tag).and_then(Value::as_array) {
            return Ok(to_bytes(arr));
        }
    }
    if let Some(arr) = chunk.as_array() {
        return Ok(to_bytes(arr));
    }
    // Node `Buffer.from(chunk)` ERR_INVALID_ARG_TYPE (corpus-pinned).
    let received = match chunk {
        Value::Null => "null".to_string(),
        Value::Bool(b) => format!("type boolean ({b})"),
        Value::Number(n) => format!("type number ({})", n.as_f64().unwrap_or(f64::NAN)),
        Value::Array(_) => "an instance of Array".to_string(),
        _ => "an instance of Object".to_string(),
    };
    Err(format!(
        "The first argument must be of type string or an instance of Buffer, ArrayBuffer, or Array or an Array-like Object. Received {received}"
    ))
}
