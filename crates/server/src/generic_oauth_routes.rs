//! Generic OAuth subsystem: `GET /api/oauth/{provider}/authorize`,
//! `GET /api/oauth/{provider}/device-code`,
//! `POST /api/oauth/{provider}/exchange`,
//! `POST /api/oauth/{provider}/poll`.
//!
//! Oracle: `js/9router/src/app/api/oauth/[provider]/[action]/route.js`
//! + `js/9router/src/lib/oauth/providers/index.js` (PROVIDERS registry,
//! `generateAuthData` / `exchangeTokens` / `requestDeviceCode` /
//! `pollForToken`) + one module per provider under
//! `lib/oauth/providers/*.js`, configs from
//! `lib/oauth/constants/{oauth,xai}.js` over the registry oauth blocks
//! in `open-sse/providers/registry/*.js`.
//!
//! All 28 oracle providers are covered: authorization-code (+PKCE),
//! device-code, browser-token (kimchi) and the custom-but-local flows
//! (cline/clinepass base64 code, trae/windsurf callback-or-paste,
//! kiro AWS SSO OIDC registration, qoder nonce/verifier poll, glm
//! ZCode CLI poll + coding-plan key derivation, codebuddy state poll,
//! kilocode device-auth, minimax-code PKCE device flow, muse key
//! mint, nous agent-key mint, github copilot post-exchange, google
//! userinfo/project post-exchange, iflow userinfo/api-key). The two
//! non-generic specials keep their dedicated handlers and are only
//! delegated to here so the generic route shape also works:
//! zed (RSA native-app) and xiaomi-mimo (ECDH) — their static routes
//! in lib.rs shadow `{provider}` anyway. `cursor` is import-token
//! only in the oracle (no authorize/exchange/poll functions), so
//! those actions return a precise 501 naming the import route.
//!
//! Deliberate hardening vs the stateless oracle (task requirement):
//! authorize/device-code persist state + PKCE verifier + provider
//! extra data server-side with a TTL; exchange rejects unknown /
//! expired / replayed / provider-mismatched state for the providers
//! whose authorize URL carries our state, and poll rejects replayed
//! device codes. The oracle response shapes are unchanged (the web
//! OAuthModal still receives `codeVerifier` etc.), and the stored
//! extra data also repairs oracle flows the modal cannot thread
//! through (glm `_zcodePollToken`, kimi `_kimiDeviceId`, minimax
//! `_minimaxPollByUser` are never forwarded by OAuthModal).
//!
//! Test seam (consistent with `CODEX_TOKEN_URL` / `XAI_TOKEN_URL` /
//! `ZED_USER_URL` in oauth_extra_routes.rs): when
//! `OPENPROXY_OAUTH_UPSTREAM_BASE` is set (e.g.
//! `http://127.0.0.1:PORT`), every absolute upstream URL
//! `https://host/path?query` is rewritten to
//! `{base}/host/path?query` so unit/E2E tests can run mocked
//! token/device/userinfo endpoints on loopback. Unset in production.

use openproxy_core::upstream_body::{read_text_capped, MAX_UPSTREAM_BODY_BYTES};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::{
    extract::{Path as AxPath, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Map, Value};

use crate::AppState;

// ---------------------------------------------------------------------------
// Small helpers (JS semantics where the oracle depends on them).
// ---------------------------------------------------------------------------

fn bad_request(msg: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": msg.into() })),
    )
        .into_response()
}

fn server_error(msg: impl Into<String>) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": msg.into() })),
    )
        .into_response()
}

fn not_implemented(msg: impl Into<String>) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({ "error": msg.into() })),
    )
        .into_response()
}

fn ok_json(v: Value) -> Response {
    (StatusCode::OK, Json(v)).into_response()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m, d)
}

fn format_iso_from_ms(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

/// Days-from-civil (inverse of `civil_from_days`), for ISO parsing.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Minimal `Date.parse` for the shapes upstreams return: RFC3339 /
/// ISO-8601 with optional fractional seconds and `Z` or `±HH:MM`
/// offset, plus plain `YYYY-MM-DD`. Returns epoch ms.
fn parse_iso_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let bytes = s.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    let num = |a: usize, b: usize| -> Option<i64> { s.get(a..b)?.parse().ok() };
    let year = num(0, 4)?;
    if bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let month = num(5, 7)?;
    let day = num(8, 10)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut ms = days_from_civil(year, month, day) * 86_400_000;
    if bytes.len() == 10 {
        return Some(ms);
    }
    if bytes.get(10) != Some(&b'T') && bytes.get(10) != Some(&b' ') {
        return None;
    }
    let hh = num(11, 13)?;
    let mm = num(14, 16)?;
    let ss = if bytes.get(16) == Some(&b':') {
        num(17, 19)?
    } else {
        0
    };
    ms += ((hh * 60 + mm) * 60 + ss) * 1000;
    let mut idx = if bytes.get(16) == Some(&b':') { 19 } else { 16 };
    if bytes.get(idx) == Some(&b'.') {
        let start = idx + 1;
        let mut end = start;
        while bytes.get(end).is_some_and(|b| b.is_ascii_digit()) {
            end += 1;
        }
        let frac = &s[start..end];
        if !frac.is_empty() {
            let mut padded = frac.to_string();
            while padded.len() < 3 {
                padded.push('0');
            }
            ms += padded[..3].parse::<i64>().ok()?;
        }
        idx = end;
    }
    match bytes.get(idx) {
        None | Some(b'Z') | Some(b'z') => Some(ms),
        Some(b'+') | Some(b'-') => {
            let sign = if bytes[idx] == b'+' { 1 } else { -1 };
            let rest = &s[idx + 1..];
            let rest = rest.replace(':', "");
            if rest.len() < 4 {
                return None;
            }
            let oh: i64 = rest[..2].parse().ok()?;
            let om: i64 = rest[2..4].parse().ok()?;
            Some(ms - sign * ((oh * 60 + om) * 60_000))
        }
        _ => None,
    }
}

fn b64url(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = ((chunk[0] as u32) << 16)
            | ((*chunk.get(1).unwrap_or(&0) as u32) << 8)
            | (*chunk.get(2).unwrap_or(&0) as u32);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(T[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(T[n as usize & 63] as char);
        }
    }
    out
}

fn b64_std(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = ((chunk[0] as u32) << 16)
            | ((*chunk.get(1).unwrap_or(&0) as u32) << 8)
            | (*chunk.get(2).unwrap_or(&0) as u32);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Standard-or-url base64 decode (JS `Buffer.from(s, "base64")` is
/// lenient: missing padding and stray characters are tolerated).
fn b64_decode_lenient(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((26 + c - b'a') as u32),
            b'0'..=b'9' => Some((52 + c - b'0') as u32),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }
    let vals: Vec<u32> = s.bytes().filter_map(val).collect();
    let mut out = Vec::with_capacity(vals.len() * 3 / 4);
    for chunk in vals.chunks(4) {
        if chunk.len() < 2 {
            break;
        }
        let n = (chunk[0] << 18)
            | (chunk[1] << 12)
            | (chunk.get(2).copied().unwrap_or(0) << 6)
            | chunk.get(3).copied().unwrap_or(0);
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    Some(out)
}

/// CSPRNG bytes from the OS (`crypto.randomBytes` in the oracle).
/// Falls back to a time/pid/counter hash only if /dev/urandom is
/// unavailable (non-Unix), matching the existing ponytail helper.
fn rand_bytes(n: usize) -> Vec<u8> {
    use std::io::Read as _;
    let mut buf = vec![0u8; n];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return buf;
        }
    }
    use sha2::Digest as _;
    static C: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seed = format!(
        "{}:{}:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        std::process::id(),
        C.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let mut out = Vec::new();
    let mut c = 0u32;
    while out.len() < n {
        out.extend_from_slice(&sha2::Sha256::digest(format!("{seed}:{c}").as_bytes()));
        c += 1;
    }
    out.truncate(n);
    out
}

fn rand_b64url(nbytes: usize) -> String {
    b64url(&rand_bytes(nbytes))
}

fn rand_hex(nbytes: usize) -> String {
    rand_bytes(nbytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn random_uuid() -> String {
    let mut b = rand_bytes(16);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

/// PKCE S256 challenge: `base64url(sha256(verifier))`
/// (oracle `lib/oauth/utils/pkce.js` generateCodeChallenge).
fn pkce_challenge(verifier: &str) -> String {
    use sha2::Digest as _;
    b64url(&sha2::Sha256::digest(verifier.as_bytes()))
}

/// `URLSearchParams` serialization (application/x-www-form-urlencoded):
/// alphanumerics and `* - . _` stay, space becomes `+`, rest `%XX`.
fn form_encode(pairs: &[(&str, &str)]) -> String {
    fn enc(s: &str) -> String {
        let mut out = String::new();
        for &b in s.as_bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'.' | b'_') {
                out.push(b as char);
            } else if b == b' ' {
                out.push('+');
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// JS `encodeURIComponent`: unescaped `A-Za-z0-9 - _ . ! ~ * ' ( )`.
fn encode_uri_component(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// JS `String(value)` for the scalar shapes bodies carry.
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(f) = n.as_f64() {
                if f.fract() == 0.0 && f.abs() < 1e21 {
                    format!("{}", f as i64)
                } else {
                    format!("{f}")
                }
            } else {
                n.to_string()
            }
        }
        _ => String::new(),
    }
}

/// Insert `key` only when the JS value would not be `undefined`
/// (null is kept, matching JSON.stringify of explicit nulls).
fn put(map: &mut Map<String, Value>, key: &str, v: Option<Value>) {
    if let Some(v) = v {
        map.insert(key.to_string(), v);
    }
}

/// Oracle `extractEmailFromAccessToken` / `decodeXaiIdTokenEmail`
/// (providerHelpers.js, ported in openproxy-auth): first truthy of
/// `email || preferred_username || sub` JWT claims.
fn email_from_jwt(token: Option<&str>) -> Option<Value> {
    openproxy_auth::oauth::provider_helpers::extract_email_from_access_token(token?)
}

fn xai_id_token_email(token: Option<&str>) -> Option<Value> {
    openproxy_auth::oauth::provider_helpers::decode_xai_id_token_email(token?)
}

/// Oracle `extractCodexAccountInfo(idToken)` (openproxy-auth port).
fn codex_account_info(id_token: Option<&str>) -> (Option<Value>, Option<Value>, Option<Value>) {
    let info =
        openproxy_auth::oauth::provider_helpers::extract_codex_account_info(id_token.unwrap_or(""));
    (info.email, info.chatgpt_account_id, info.chatgpt_plan_type)
}

/// `extractJsonPath(root, paths)` from providers/_shared.js: first
/// path whose value is a non-empty string (numbers stringified).
fn extract_json_path(root: &Value, paths: &[&[&str]]) -> Option<String> {
    for path in paths {
        let mut cur = root;
        let mut ok = true;
        for key in *path {
            match cur.get(key) {
                Some(v) => cur = v,
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        match cur {
            Value::String(s) if !s.trim().is_empty() => return Some(s.clone()),
            Value::Number(n) => return Some(js_string(&Value::Number(n.clone()))),
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Server-side OAuth sessions (state/PKCE persistence + replay guard).
// ---------------------------------------------------------------------------

/// Authorize sessions live 10 minutes (oracle OAUTH_TIMEOUT is
/// 300_000 ms for the modal wait; trae/windsurf/zed allow 600_000).
const AUTH_SESSION_TTL_MS: i64 = 600_000;
/// Device sessions default to 10 minutes when upstream omits expiry.
const DEVICE_SESSION_TTL_MS: i64 = 600_000;

#[derive(Clone)]
struct AuthSession {
    provider: String,
    code_verifier: String,
    redirect_uri: String,
    meta: Map<String, Value>,
    expires_at_ms: i64,
}

#[derive(Clone)]
struct DeviceSession {
    provider: String,
    code_verifier: String,
    /// Provider extra data captured at device-code time (kiro client
    /// credentials, qoder nonce/machineId, glm poll token, kimi
    /// device id, minimax poll-by-user flag).
    extra: Map<String, Value>,
    expires_at_ms: i64,
    used: bool,
}

fn auth_sessions() -> &'static Mutex<HashMap<String, AuthSession>> {
    static S: OnceLock<Mutex<HashMap<String, AuthSession>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

fn device_sessions() -> &'static Mutex<HashMap<String, DeviceSession>> {
    static S: OnceLock<Mutex<HashMap<String, DeviceSession>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

fn store_auth_session(state: &str, session: AuthSession) {
    let mut map = auth_sessions().lock().unwrap_or_else(|e| e.into_inner());
    let now = now_ms();
    map.retain(|_, s| s.expires_at_ms > now);
    map.insert(state.to_string(), session);
}

fn store_device_session(device_code: &str, session: DeviceSession) {
    let mut map = device_sessions().lock().unwrap_or_else(|e| e.into_inner());
    let now = now_ms();
    map.retain(|_, s| s.expires_at_ms > now);
    map.insert(device_code.to_string(), session);
}

// ---------------------------------------------------------------------------
// Upstream HTTP (mockable via OPENPROXY_OAUTH_UPSTREAM_BASE).
// ---------------------------------------------------------------------------

/// Rewrite an absolute upstream URL through the test seam when set:
/// `https://host/path?q` -> `{base}/host/path?q`. Only https URLs
/// are rewritten, so a user-supplied gitlab `baseUrl` pointing at a
/// loopback mock in tests passes through untouched.
fn upstream_url(url: &str) -> String {
    if let Ok(base) = std::env::var("OPENPROXY_OAUTH_UPSTREAM_BASE") {
        let base = base.trim().trim_end_matches('/');
        if !base.is_empty() {
            if let Some(rest) = url.strip_prefix("https://") {
                return format!("{base}/{rest}");
            }
        }
    }
    url.to_string()
}

struct HttpResponse {
    status: u16,
    text: String,
}

impl HttpResponse {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    fn json(&self) -> Result<Value, String> {
        serde_json::from_str(&self.text).map_err(|e| e.to_string())
    }
    /// `response.json()` with the oracle poll fallback shape.
    fn json_or_invalid(&self) -> Value {
        self.json().unwrap_or_else(
            |_| json!({ "error": "invalid_response", "error_description": self.text }),
        )
    }
}

async fn http_request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
    timeout_secs: u64,
) -> Result<HttpResponse, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = match method {
        "GET" => client.get(upstream_url(url)),
        _ => client.post(upstream_url(url)),
    };
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    if let Some(b) = body {
        req = req.body(b);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    Ok(HttpResponse { status, text })
}

async fn post_form(
    url: &str,
    headers: &[(&str, &str)],
    pairs: &[(&str, &str)],
) -> Result<HttpResponse, String> {
    let mut h: Vec<(&str, &str)> = vec![
        ("Content-Type", "application/x-www-form-urlencoded"),
        ("Accept", "application/json"),
    ];
    h.extend_from_slice(headers);
    http_request("POST", url, &h, Some(form_encode(pairs)), 30).await
}

async fn post_json(
    url: &str,
    headers: &[(&str, &str)],
    body: &Value,
) -> Result<HttpResponse, String> {
    let mut h: Vec<(&str, &str)> = vec![
        ("Content-Type", "application/json"),
        ("Accept", "application/json"),
    ];
    h.extend_from_slice(headers);
    http_request("POST", url, &h, Some(body.to_string()), 30).await
}

async fn get_json(url: &str, headers: &[(&str, &str)]) -> Result<HttpResponse, String> {
    let mut h: Vec<(&str, &str)> = vec![("Accept", "application/json")];
    h.extend_from_slice(headers);
    http_request("GET", url, &h, None, 30).await
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

// ---------------------------------------------------------------------------
// Provider registry (oracle providers/index.js PROVIDERS + flow types).
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Flow {
    AuthorizationCodePkce,
    AuthorizationCode,
    DeviceCode,
    BrowserToken,
    ImportToken,
}

impl Flow {
    fn as_str(&self) -> &'static str {
        match self {
            Flow::AuthorizationCodePkce => "authorization_code_pkce",
            Flow::AuthorizationCode => "authorization_code",
            Flow::DeviceCode => "device_code",
            Flow::BrowserToken => "browser_token",
            Flow::ImportToken => "import_token",
        }
    }
}

/// Canonical provider id + flow for every oracle provider.
/// Aliases: `kimi-coding` -> `kimi` (oracle getProvider);
/// `codebuddy` -> `codebuddy-cn` (web OAuthModal device list entry;
/// the oracle route would 500 "Unknown provider: codebuddy", but no
/// web provider id is literally `codebuddy`, so the alias only
/// repairs that dead list entry). `xiaomi-mimo` is not in the
/// oracle PROVIDERS registry (special-cased in the route) and is
/// handled by delegation, so it is absent here.
fn provider_flow(provider: &str) -> Option<(&'static str, Flow)> {
    use Flow::*;
    Some(match provider {
        "claude" => ("claude", AuthorizationCodePkce),
        "codex" => ("codex", AuthorizationCodePkce),
        "xai" => ("xai", AuthorizationCodePkce),
        "gitlab" => ("gitlab", AuthorizationCodePkce),
        "gemini-cli" => ("gemini-cli", AuthorizationCode),
        "antigravity" => ("antigravity", AuthorizationCode),
        "iflow" => ("iflow", AuthorizationCode),
        "cline" => ("cline", AuthorizationCode),
        "clinepass" => ("clinepass", AuthorizationCode),
        "kimchi" => ("kimchi", BrowserToken),
        "trae" => ("trae", AuthorizationCode),
        "windsurf" => ("windsurf", AuthorizationCode),
        "zed" => ("zed", AuthorizationCode),
        "cursor" => ("cursor", ImportToken),
        "grok-cli" => ("grok-cli", DeviceCode),
        "muse" => ("muse", DeviceCode),
        "qoder" => ("qoder", DeviceCode),
        "qoder-cn" => ("qoder-cn", DeviceCode),
        "github" => ("github", DeviceCode),
        "kiro" => ("kiro", DeviceCode),
        "kimi" | "kimi-coding" => ("kimi", DeviceCode),
        "kilocode" => ("kilocode", DeviceCode),
        "codebuddy-cn" | "codebuddy" => ("codebuddy-cn", DeviceCode),
        "codebuddy-intl" => ("codebuddy-intl", DeviceCode),
        "glm" => ("glm", DeviceCode),
        "minimax-code" => ("minimax-code", DeviceCode),
        "minimax-code-global" => ("minimax-code-global", DeviceCode),
        "nous" => ("nous", DeviceCode),
        _ => return None,
    })
}

/// Providers whose authorize URL carries our `state` and whose
/// exchange must therefore present a live, unconsumed session when
/// it presents a state at all. (cline/clinepass authorize URLs carry
/// no state; trae state is the loginTraceID matched by the loopback
/// proxy; windsurf/kimchi validate state in their own callback
/// parsing; paste-token modes must keep working statelessly.)
fn state_enforced(provider: &str) -> bool {
    matches!(
        provider,
        "claude" | "codex" | "xai" | "gitlab" | "gemini-cli" | "antigravity" | "iflow"
    )
}

// Public CLI client credentials shipped in the oracle registry /
// shared constants (open-sse/providers/{registry,shared}.js). These
// are the providers' own public-client ids/secrets, identical to the
// values the existing refresh paths in usage_routes.rs already use.
const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const GOOGLE_CLIENT_ID: &str =
    "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com";
const GOOGLE_CLIENT_SECRET: &str = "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";
const ANTIGRAVITY_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
const ANTIGRAVITY_CLIENT_SECRET: &str = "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";
const IFLOW_CLIENT_ID: &str = "10009311001";
const IFLOW_CLIENT_SECRET: &str = "4Z3YjXycVsQvyGF1etiNlIBB4RsqSDtW";
const XAI_CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const GITHUB_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
const KIMI_CLIENT_ID_DEFAULT: &str = "17e5f671-d194-4dfb-9706-5516cb48c098";
const GROK_CLI_UA: &str = "grok-pager/1.0.44 grok-shell/1.0.44 (linux; x86_64)";
const GROK_CLI_VERSION: &str = "1.0.44";
const ANTIGRAVITY_UA: &str = "antigravity/hub/2.24.0 darwin/arm64";

fn kimi_client_id() -> String {
    // Oracle KIMI_CONFIG: env override for forks, else registry id.
    for var in ["KIMI_CODING_OAUTH_CLIENT_ID", "KIMI_OAUTH_CLIENT_ID"] {
        if let Ok(v) = std::env::var(var) {
            if !v.trim().is_empty() {
                return v;
            }
        }
    }
    KIMI_CLIENT_ID_DEFAULT.to_string()
}

// ---------------------------------------------------------------------------
// GET /api/oauth/{provider}/authorize
// ---------------------------------------------------------------------------

/// xAI endpoint discovery (oracle providers/xai.js prepareConfig):
/// fetch the OIDC discovery document, validate endpoints as x.ai
/// https URLs, fall back to the static endpoints on any failure.
/// Cached for the process lifetime like the oracle.
async fn xai_endpoints() -> (String, String) {
    static CACHE: OnceLock<Mutex<Option<(String, String)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Some(hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return hit;
    }
    let fallback = (
        "https://auth.x.ai/oauth2/authorize".to_string(),
        "https://auth.x.ai/oauth2/token".to_string(),
    );
    let mut resolved = fallback.clone();
    if std::env::var("OPENPROXY_OAUTH_UPSTREAM_BASE").is_err() {
        if let Ok(resp) = get_json("https://auth.x.ai/.well-known/openid-configuration", &[]).await
        {
            if resp.ok() {
                if let Ok(data) = resp.json() {
                    let validate =
                        openproxy_auth::oauth::provider_helpers::validate_xai_o_auth_endpoint;
                    if let (Some(a), Some(t)) = (
                        str_field(&data, "authorization_endpoint"),
                        str_field(&data, "token_endpoint"),
                    ) {
                        if let (Ok(a), Ok(t)) = (
                            validate(a, "authorization_endpoint"),
                            validate(t, "token_endpoint"),
                        ) {
                            resolved = (a, t);
                        }
                    }
                }
            }
        }
    }
    *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(resolved.clone());
    resolved
}

/// Trae GetLoginGuidance (oracle providers/trae.js): try each
/// guidance URL until one returns a LoginHost.
async fn trae_login_host(login_trace_id: &str) -> Result<String, String> {
    const URLS: [&str; 3] = [
        "https://api.marscode.com/cloudide/api/v3/trae/GetLoginGuidance",
        "https://api.trae.ai/cloudide/api/v3/trae/GetLoginGuidance",
        "https://www.trae.ai/cloudide/api/v3/trae/GetLoginGuidance",
    ];
    let body = json!({ "loginTraceID": login_trace_id, "login_trace_id": login_trace_id });
    let mut last_err = "no successful response".to_string();
    for url in URLS {
        match post_json(
            url,
            &[("User-Agent", "Trae/1.0.0 antigravity-cockpit-tools")],
            &body,
        )
        .await
        {
            Ok(resp) if resp.ok() => match resp.json() {
                Ok(data) => {
                    if let Some(host) = extract_json_path(
                        &data,
                        &[
                            &["Result", "LoginHost"],
                            &["Result", "loginHost"],
                            &["Result", "LoginURL"],
                            &["result", "loginHost"],
                            &["data", "Result", "LoginHost"],
                            &["data", "loginHost"],
                            &["LoginHost"],
                            &["loginHost"],
                        ],
                    ) {
                        return Ok(host);
                    }
                    last_err = format!("{url} missing LoginHost");
                }
                Err(e) => last_err = format!("{url} {e}"),
            },
            Ok(resp) => last_err = format!("{url} HTTP {}", resp.status),
            Err(e) => last_err = format!("{url} {e}"),
        }
    }
    Err(format!("Trae GetLoginGuidance failed: {last_err}"))
}

fn trae_authorize_url(login_host: &str, trace_id: &str, redirect_uri: &str) -> String {
    let origin = if login_host.starts_with("http") {
        login_host.trim_end_matches('/').to_string()
    } else {
        format!("https://{}", login_host.trim_start_matches('/'))
    };
    // Strip any path/query the guidance host carried: oracle sets
    // url.pathname = authorizationPath and replaces the search.
    let origin = origin
        .split(['?', '#'])
        .next()
        .unwrap_or(&origin)
        .to_string();
    let scheme_end = origin.find("://").map(|i| i + 3).unwrap_or(0);
    let host_end = origin[scheme_end..]
        .find('/')
        .map(|i| scheme_end + i)
        .unwrap_or(origin.len());
    let base = &origin[..host_end];
    let machine_id = random_uuid();
    let pairs: Vec<(&str, &str)> = vec![
        ("login_version", "1"),
        ("auth_from", "trae"),
        ("login_channel", "native_ide"),
        ("plugin_version", "local"),
        ("auth_type", "local"),
        ("client_id", "ono9krqynydwx5"),
        ("redirect", "0"),
        ("login_trace_id", trace_id),
        ("auth_callback_url", redirect_uri),
        ("machine_id", &machine_id),
        ("device_id", "0"),
        ("x_device_id", "0"),
        ("x_machine_id", &machine_id),
        ("x_device_brand", "unknown"),
        ("x_device_type", "unknown"),
        ("x_os_version", "unknown"),
        ("x_env", ""),
        ("x_app_version", "3.5.54"),
        ("x_app_type", "stable"),
    ];
    format!("{base}/authorization?{}", form_encode(&pairs))
}

/// Build the provider authorize URL (oracle buildAuthUrl per module).
/// Returns (authUrl, fixedPort, callbackPath).
async fn build_auth_url(
    provider: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
    meta: &Map<String, Value>,
) -> Result<(Option<String>, Option<u16>, &'static str), String> {
    let meta_str = |k: &str| meta.get(k).and_then(Value::as_str).unwrap_or("");
    Ok(match provider {
        "claude" => (
            Some(format!(
                "https://claude.ai/oauth/authorize?{}",
                form_encode(&[
                    ("code", "true"),
                    ("client_id", CLAUDE_CLIENT_ID),
                    ("response_type", "code"),
                    ("redirect_uri", redirect_uri),
                    ("scope", "org:create_api_key user:profile user:inference",),
                    ("code_challenge", code_challenge),
                    ("code_challenge_method", "S256"),
                    ("state", state),
                ])
            )),
            None,
            "/callback",
        ),
        "codex" => {
            // Oracle joins with encodeURIComponent, not URLSearchParams.
            let pairs: Vec<(&str, &str)> = vec![
                ("response_type", "code"),
                ("client_id", CODEX_CLIENT_ID),
                ("redirect_uri", redirect_uri),
                ("scope", "openid profile email offline_access"),
                ("code_challenge", code_challenge),
                ("code_challenge_method", "S256"),
                ("id_token_add_organizations", "true"),
                ("codex_cli_simplified_flow", "true"),
                ("originator", "codex_cli_rs"),
                ("state", state),
            ];
            let qs = pairs
                .iter()
                .map(|(k, v)| format!("{k}={}", encode_uri_component(v)))
                .collect::<Vec<_>>()
                .join("&");
            (
                Some(format!("https://auth.openai.com/oauth/authorize?{qs}")),
                Some(1455),
                "/auth/callback",
            )
        }
        "xai" => {
            let (authorize_url, _) = xai_endpoints().await;
            let nonce = rand_hex(16);
            let pairs: Vec<(&str, &str)> = vec![
                ("response_type", "code"),
                ("client_id", XAI_CLIENT_ID),
                ("redirect_uri", redirect_uri),
                (
                    "scope",
                    "openid profile email offline_access grok-cli:access api:access",
                ),
                ("code_challenge", code_challenge),
                ("code_challenge_method", "S256"),
                ("state", state),
                ("nonce", &nonce),
                ("plan", "generic"),
                ("referrer", "cli-proxy-api"),
            ];
            let qs = pairs
                .iter()
                .map(|(k, v)| format!("{k}={}", encode_uri_component(v)))
                .collect::<Vec<_>>()
                .join("&");
            (
                Some(format!("{authorize_url}?{qs}")),
                Some(56121),
                "/callback",
            )
        }
        "gemini-cli" | "antigravity" => {
            let (client_id, scope) = if provider == "gemini-cli" {
                (
                    GOOGLE_CLIENT_ID,
                    "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile",
                )
            } else {
                (
                    ANTIGRAVITY_CLIENT_ID,
                    "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile https://www.googleapis.com/auth/cclog https://www.googleapis.com/auth/experimentsandconfigs",
                )
            };
            (
                Some(format!(
                    "https://accounts.google.com/o/oauth2/v2/auth?{}",
                    form_encode(&[
                        ("client_id", client_id),
                        ("response_type", "code"),
                        ("redirect_uri", redirect_uri),
                        ("scope", scope),
                        ("state", state),
                        ("access_type", "offline"),
                        ("prompt", "consent"),
                    ])
                )),
                None,
                "/callback",
            )
        }
        "iflow" => (
            Some(format!(
                "https://iflow.cn/oauth?{}",
                form_encode(&[
                    ("loginMethod", "phone"),
                    ("type", "phone"),
                    ("redirect", redirect_uri),
                    ("state", state),
                    ("client_id", IFLOW_CLIENT_ID),
                ])
            )),
            None,
            "/callback",
        ),
        "cline" | "clinepass" => (
            Some(format!(
                "https://api.cline.bot/api/v1/auth/authorize?{}",
                form_encode(&[
                    ("client_type", "extension"),
                    ("callback_url", redirect_uri),
                    ("redirect_uri", redirect_uri),
                ])
            )),
            None,
            "/callback",
        ),
        "gitlab" => {
            let base = {
                let b = meta_str("baseUrl");
                if b.is_empty() {
                    "https://gitlab.com"
                } else {
                    b
                }
            };
            (
                Some(format!(
                    "{base}/oauth/authorize?{}",
                    form_encode(&[
                        ("client_id", meta_str("clientId")),
                        ("redirect_uri", redirect_uri),
                        ("response_type", "code"),
                        ("state", state),
                        ("scope", "api read_user"),
                        ("code_challenge", code_challenge),
                        ("code_challenge_method", "S256"),
                    ])
                )),
                None,
                "/callback",
            )
        }
        "kimchi" => (
            Some(format!(
                "https://app.kimchi.dev/cli-auth?{}",
                form_encode(&[("callback", redirect_uri), ("state", state)])
            )),
            None,
            "/callback",
        ),
        "trae" => {
            // prepareConfig: loginTraceID is the state; guidance
            // resolves the login host (network).
            let host = trae_login_host(state).await?;
            (
                Some(trae_authorize_url(&host, state, redirect_uri)),
                None,
                "/callback",
            )
        }
        "windsurf" => (
            Some(format!(
                "https://www.windsurf.com/windsurf/signin?{}",
                form_encode(&[
                    ("response_type", "token"),
                    ("client_id", "3GUryQ7ldAeKEuD2obYnppsnmj58eP5u"),
                    ("redirect_uri", redirect_uri),
                    ("state", state),
                    ("prompt", "login"),
                    ("redirect_parameters_type", "query"),
                    ("workflow", "onboarding"),
                ])
            )),
            None,
            "/windsurf-auth-callback",
        ),
        _ => (None, None, "/callback"),
    })
}

/// GET /api/oauth/{provider}/authorize — oracle route.js GET
/// `authorize` + generateAuthData. Zed/xiaomi-mimo have static
/// routes that shadow this handler; delegation keeps direct calls
/// correct too.
pub async fn provider_authorize(
    AxPath(provider): AxPath<String>,
    Query(q): Query<Map<String, Value>>,
) -> Response {
    if provider == "xiaomi-mimo" {
        return crate::oauth_extra_routes::xiaomi_mimo_authorize(Query(q)).await;
    }
    if provider == "zed" {
        return crate::oauth_extra_routes::zed_authorize(Query(q)).await;
    }
    let Some((canonical, flow)) = provider_flow(&provider) else {
        // Oracle getProvider throws -> 500 {error}.
        return server_error(format!("Unknown provider: {provider}"));
    };
    if flow == Flow::ImportToken {
        return not_implemented(format!(
            "OAuth authorize for provider {canonical} not implemented: cursor is import-token only in the oracle (providers/cursor.js has no buildAuthUrl); use GET /api/oauth/cursor/auto-import or POST /api/oauth/cursor/import"
        ));
    }
    let redirect_uri = q
        .get("redirect_uri")
        .and_then(Value::as_str)
        .unwrap_or("http://localhost:8080/callback")
        .to_string();
    // Provider-specific meta params (gitlab baseUrl/clientId/...).
    let mut meta = Map::new();
    for (k, v) in &q {
        if k != "redirect_uri" {
            meta.insert(k.clone(), v.clone());
        }
    }
    // Oracle generatePKCE(provider.pkceVerifierBytes): xai uses 96.
    let verifier_bytes = if canonical == "xai" { 96 } else { 32 };
    let code_verifier = rand_b64url(verifier_bytes);
    let code_challenge = pkce_challenge(&code_verifier);
    // Trae state is the loginTraceID (UUID) from prepareConfig.
    let state = if canonical == "trae" {
        random_uuid()
    } else {
        rand_b64url(32)
    };

    let (auth_url, fixed_port, callback_path) = if flow == Flow::DeviceCode {
        (None, None, "/callback")
    } else {
        match build_auth_url(canonical, &redirect_uri, &state, &code_challenge, &meta).await {
            Ok(v) => v,
            Err(e) => return server_error(e),
        }
    };

    store_auth_session(
        &state,
        AuthSession {
            provider: canonical.to_string(),
            code_verifier: code_verifier.clone(),
            redirect_uri: redirect_uri.clone(),
            meta,
            expires_at_ms: now_ms() + AUTH_SESSION_TTL_MS,
        },
    );

    let mut out = Map::new();
    out.insert(
        "authUrl".into(),
        auth_url.map(Value::String).unwrap_or(Value::Null),
    );
    out.insert("state".into(), Value::String(state));
    out.insert("codeVerifier".into(), Value::String(code_verifier));
    out.insert("codeChallenge".into(), Value::String(code_challenge));
    out.insert("redirectUri".into(), Value::String(redirect_uri));
    out.insert("flowType".into(), Value::String(flow.as_str().to_string()));
    if let Some(port) = fixed_port {
        out.insert("fixedPort".into(), json!(port));
    }
    out.insert(
        "callbackPath".into(),
        Value::String(callback_path.to_string()),
    );
    ok_json(Value::Object(out))
}

// ---------------------------------------------------------------------------
// GET /api/oauth/{provider}/device-code
// ---------------------------------------------------------------------------

fn kimi_headers(device_id: &str) -> Vec<(String, String)> {
    // Oracle buildKimiHeaders (open-sse/config/appConstants.js).
    let (os_name, model) = if cfg!(target_os = "macos") {
        ("darwin", format!("macOS {}", std::env::consts::ARCH))
    } else if cfg!(target_os = "windows") {
        ("win32", format!("Windows {}", std::env::consts::ARCH))
    } else {
        ("linux", format!("Linux {}", std::env::consts::ARCH))
    };
    let _ = os_name;
    let hostname = std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    let resolved = if device_id.trim().is_empty() {
        format!("kimi-{}", now_ms())
    } else {
        device_id.trim().to_string()
    };
    vec![
        ("X-Msh-Platform".into(), "9router".into()),
        ("X-Msh-Version".into(), "0.5.119".into()),
        ("X-Msh-Device-Name".into(), hostname),
        ("X-Msh-Device-Model".into(), model),
        ("X-Msh-Device-Id".into(), resolved),
    ]
}

fn header_refs(headers: &[(String, String)]) -> Vec<(&str, &str)> {
    headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect()
}

/// AWS region allowlist (oracle AWS_REGION_PATTERN in constants).
fn assert_valid_aws_region(region: &str) -> Result<(), String> {
    let parts: Vec<&str> = region.split('-').collect();
    let valid = parts.len() == 3
        && parts[0].len() == 2
        && parts[0].chars().all(|c| c.is_ascii_lowercase())
        && !parts[1].is_empty()
        && parts[1].chars().all(|c| c.is_ascii_lowercase())
        && (1..=2).contains(&parts[2].len())
        && parts[2].chars().all(|c| c.is_ascii_digit());
    if valid {
        Ok(())
    } else {
        Err("Invalid region".to_string())
    }
}

struct DeviceStart {
    /// Response body fields (device_code, user_code, ...).
    data: Map<String, Value>,
    /// Extra data persisted server-side for poll.
    extra: Map<String, Value>,
    /// Verifier to surface as `codeVerifier` (qoder rolls its own).
    code_verifier: Option<String>,
}

fn device_data_from_upstream(data: &Value) -> Map<String, Value> {
    data.as_object().cloned().unwrap_or_default()
}

/// Oracle requestDeviceCode per provider module.
async fn request_device_code(
    provider: &str,
    code_challenge: &str,
    q: &Map<String, Value>,
) -> Result<DeviceStart, String> {
    let mut extra = Map::new();
    let data = match provider {
        "github" => {
            let resp = post_form(
                "https://github.com/login/device/code",
                &[],
                &[("client_id", GITHUB_CLIENT_ID), ("scope", "read:user")],
            )
            .await?;
            if !resp.ok() {
                return Err(format!("Device code request failed: {}", resp.text));
            }
            device_data_from_upstream(&resp.json()?)
        }
        "grok-cli" => {
            let resp = post_form(
                "https://auth.x.ai/oauth2/device/code",
                &[("User-Agent", GROK_CLI_UA)],
                &[
                    ("client_id", XAI_CLIENT_ID),
                    (
                        "scope",
                        "openid profile email offline_access grok-cli:access api:access conversations:read conversations:write",
                    ),
                    ("referrer", "grok-build"),
                ],
            )
            .await?;
            if !resp.ok() {
                return Err(format!(
                    "Grok CLI device code request failed: {}",
                    resp.text
                ));
            }
            device_data_from_upstream(&resp.json()?)
        }
        "muse" => {
            let resp = post_form(
                "https://auth.meta.com/oidc/device/authorization/",
                &[("x-api-version", "1.0.0")],
                &[("client_id", "1031625952748946")],
            )
            .await?;
            if !resp.ok() {
                return Err(format!(
                    "Muse Code device code request failed: {}",
                    resp.text
                ));
            }
            device_data_from_upstream(&resp.json()?)
        }
        "nous" => {
            let resp = post_form(
                "https://portal.nousresearch.com/api/oauth/device/code",
                &[],
                &[
                    ("client_id", "hermes-cli"),
                    ("scope", "inference:invoke inference:mint_agent_key"),
                ],
            )
            .await?;
            if !resp.ok() {
                return Err(format!("Nous device code request failed: {}", resp.text));
            }
            let d = resp.json()?;
            let mut m = Map::new();
            for k in [
                "device_code",
                "user_code",
                "verification_uri",
                "verification_uri_complete",
                "expires_in",
                "interval",
            ] {
                put(&mut m, k, d.get(k).cloned());
            }
            m
        }
        "kimi" => {
            let device_id = random_uuid();
            let headers = kimi_headers(&device_id);
            let client_id = kimi_client_id();
            let resp = post_form(
                "https://auth.kimi.com/api/oauth/device_authorization",
                &header_refs(&headers),
                &[("client_id", &client_id)],
            )
            .await?;
            if !resp.ok() {
                return Err(format!("Device code request failed: {}", resp.text));
            }
            let d = resp.json()?;
            let authorize_device_url = "https://www.kimi.com/code/authorize_device";
            let user_code = d.get("user_code").cloned().unwrap_or(Value::Null);
            let mut m = Map::new();
            put(&mut m, "device_code", d.get("device_code").cloned());
            m.insert("user_code".into(), user_code.clone());
            m.insert(
                "verification_uri".into(),
                d.get("verification_uri")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| json!(authorize_device_url)),
            );
            m.insert(
                "verification_uri_complete".into(),
                d.get("verification_uri_complete")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| {
                        json!(format!(
                            "{authorize_device_url}?user_code={}",
                            js_string(&user_code)
                        ))
                    }),
            );
            put(&mut m, "expires_in", d.get("expires_in").cloned());
            m.insert(
                "interval".into(),
                d.get("interval")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| json!(5)),
            );
            m.insert("_kimiDeviceId".into(), json!(device_id));
            extra.insert("_kimiDeviceId".into(), json!(device_id));
            m
        }
        "kilocode" => {
            let resp = http_request(
                "POST",
                "https://api.kilo.ai/api/device-auth/codes",
                &[("Content-Type", "application/json")],
                None,
                30,
            )
            .await?;
            if !resp.ok() {
                if resp.status == 429 {
                    return Err(
                        "Too many pending authorization requests. Please try again later."
                            .to_string(),
                    );
                }
                return Err(format!("Device auth initiation failed: {}", resp.text));
            }
            let d = resp.json()?;
            let mut m = Map::new();
            put(&mut m, "device_code", d.get("code").cloned());
            put(&mut m, "user_code", d.get("code").cloned());
            put(
                &mut m,
                "verification_uri",
                d.get("verificationUrl").cloned(),
            );
            put(
                &mut m,
                "verification_uri_complete",
                d.get("verificationUrl").cloned(),
            );
            m.insert(
                "expires_in".into(),
                d.get("expiresIn")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| json!(300)),
            );
            m.insert("interval".into(), json!(3));
            m
        }
        "codebuddy-cn" | "codebuddy-intl" => {
            let (state_url, domain, ua, platform, label) = if provider == "codebuddy-cn" {
                (
                    "https://copilot.tencent.com/v2/plugin/auth/state",
                    "copilot.tencent.com",
                    "CLI/2.63.2 CodeBuddy/2.63.2",
                    "CLI",
                    "CodeBuddy",
                )
            } else {
                (
                    "https://www.codebuddy.ai/v2/plugin/auth/state",
                    "www.codebuddy.ai",
                    "IDE/2.63.2 CodeBuddy/2.63.2",
                    "ide",
                    "CodeBuddy Intl",
                )
            };
            let resp = http_request(
                "POST",
                &format!("{state_url}?platform={platform}"),
                &[
                    ("Content-Type", "application/json"),
                    ("Accept", "application/json"),
                    ("User-Agent", ua),
                    ("X-Requested-With", "XMLHttpRequest"),
                    ("X-Domain", domain),
                    ("X-No-Authorization", "true"),
                    ("X-No-User-Id", "true"),
                    ("X-Product", "SaaS"),
                ],
                Some("{}".to_string()),
                30,
            )
            .await?;
            if !resp.ok() {
                return Err(format!("{label} state request failed: {}", resp.text));
            }
            let d = resp.json()?;
            let inner = d.get("data").cloned().unwrap_or(Value::Null);
            if d.get("code").and_then(Value::as_i64) != Some(0)
                || !js_truthy(inner.get("state"))
                || !js_truthy(inner.get("authUrl"))
            {
                let msg = str_field(&d, "msg").unwrap_or("missing state/authUrl");
                return Err(format!("{label} state error: {msg}"));
            }
            let mut m = Map::new();
            put(&mut m, "device_code", inner.get("state").cloned());
            put(&mut m, "verification_uri", inner.get("authUrl").cloned());
            m.insert("user_code".into(), json!(""));
            m.insert("interval".into(), json!(5));
            m.insert("_isCodeBuddy".into(), json!(true));
            m
        }
        "kiro" => {
            let region = q
                .get("region")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("us-east-1")
                .to_string();
            assert_valid_aws_region(&region)?;
            let start_url = q
                .get("start_url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("https://view.awsapps.com/start")
                .to_string();
            let auth_method = if q.get("auth_method").and_then(Value::as_str) == Some("idc") {
                "idc"
            } else {
                "builder-id"
            };
            let register = post_json(
                &format!("https://oidc.{region}.amazonaws.com/client/register"),
                &[],
                &json!({
                    "clientName": "kiro-oauth-client",
                    "clientType": "public",
                    "scopes": [
                        "codewhisperer:completions",
                        "codewhisperer:analysis",
                        "codewhisperer:conversations"
                    ],
                    "grantTypes": [
                        "urn:ietf:params:oauth:grant-type:device_code",
                        "refresh_token"
                    ],
                    "issuerUrl": "https://identitycenter.amazonaws.com/ssoins-722374e8c3c8e6c6"
                }),
            )
            .await?;
            if !register.ok() {
                return Err(format!("Client registration failed: {}", register.text));
            }
            let client_info = register.json()?;
            let device = post_json(
                &format!("https://oidc.{region}.amazonaws.com/device_authorization"),
                &[],
                &json!({
                    "clientId": client_info.get("clientId").cloned().unwrap_or(Value::Null),
                    "clientSecret": client_info.get("clientSecret").cloned().unwrap_or(Value::Null),
                    "startUrl": start_url
                }),
            )
            .await?;
            if !device.ok() {
                return Err(format!("Device authorization failed: {}", device.text));
            }
            let d = device.json()?;
            let mut m = Map::new();
            put(&mut m, "device_code", d.get("deviceCode").cloned());
            put(&mut m, "user_code", d.get("userCode").cloned());
            put(
                &mut m,
                "verification_uri",
                d.get("verificationUri").cloned(),
            );
            put(
                &mut m,
                "verification_uri_complete",
                d.get("verificationUriComplete").cloned(),
            );
            put(&mut m, "expires_in", d.get("expiresIn").cloned());
            m.insert(
                "interval".into(),
                d.get("interval")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| json!(5)),
            );
            for (out_key, src) in [
                ("_clientId", client_info.get("clientId").cloned()),
                ("_clientSecret", client_info.get("clientSecret").cloned()),
            ] {
                put(&mut m, out_key, src.clone());
                put(&mut extra, out_key, src);
            }
            m.insert("_region".into(), json!(region));
            m.insert("_authMethod".into(), json!(auth_method));
            m.insert("_startUrl".into(), json!(start_url));
            extra.insert("_region".into(), json!(region));
            extra.insert("_authMethod".into(), json!(auth_method));
            extra.insert("_startUrl".into(), json!(start_url));
            m
        }
        "qoder" | "qoder-cn" => {
            // QoderService.initiateDeviceFlow: local PKCE + nonce +
            // machine_id; no upstream call at start.
            let login_url = if provider == "qoder" {
                "https://qoder.com/device/selectAccounts"
            } else {
                "https://qoder.com.cn/device/selectAccounts"
            };
            let verifier = rand_b64url(32);
            let challenge = pkce_challenge(&verifier);
            let nonce = random_uuid();
            let machine_id = random_uuid();
            let verification = format!(
                "{login_url}?{}",
                form_encode(&[
                    ("challenge", &challenge),
                    ("challenge_method", "S256"),
                    ("machine_id", &machine_id),
                    ("nonce", &nonce),
                ])
            );
            let mut m = Map::new();
            m.insert("device_code".into(), json!(nonce));
            m.insert(
                "user_code".into(),
                json!(nonce.chars().take(8).collect::<String>().to_uppercase()),
            );
            m.insert("verification_uri".into(), json!(login_url));
            m.insert("verification_uri_complete".into(), json!(verification));
            m.insert("expires_in".into(), json!(300));
            m.insert("interval".into(), json!(2));
            m.insert("_qoderNonce".into(), json!(nonce));
            m.insert("_qoderMachineId".into(), json!(machine_id));
            extra.insert("_qoderNonce".into(), json!(nonce));
            extra.insert("_qoderMachineId".into(), json!(machine_id));
            extra.insert("_qoderVerifier".into(), json!(verifier));
            return Ok(DeviceStart {
                data: m,
                extra,
                code_verifier: Some(verifier),
            });
        }
        "glm" => {
            let poll_token = rand_hex(32);
            let auth = bearer(&poll_token);
            let resp = post_json(
                "https://zcode.z.ai/api/v1/oauth/cli/init",
                &[("Authorization", &auth)],
                &json!({ "provider": "zai" }),
            )
            .await?;
            if !resp.ok() {
                return Err(format!("ZCode OAuth init failed: {}", resp.text));
            }
            let payload = resp.json()?;
            if !glm_success_code(payload.get("code")) || !js_truthy(payload.get("data")) {
                return Err(str_field(&payload, "msg")
                    .unwrap_or("ZCode OAuth init returned no data")
                    .to_string());
            }
            let d = payload.get("data").cloned().unwrap_or(Value::Null);
            if !js_truthy(d.get("flow_id")) || !js_truthy(d.get("authorize_url")) {
                return Err("ZCode OAuth init response missing flow_id/authorize_url".into());
            }
            let mut m = Map::new();
            put(&mut m, "device_code", d.get("flow_id").cloned());
            put(&mut m, "verification_uri", d.get("authorize_url").cloned());
            m.insert(
                "expires_in".into(),
                json!(glm_relative_seconds(d.get("expires_at")).unwrap_or(300)),
            );
            m.insert(
                "interval".into(),
                d.get("poll_interval_sec")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| json!(3)),
            );
            m.insert("_zcodePollToken".into(), json!(poll_token));
            extra.insert("_zcodePollToken".into(), json!(poll_token));
            m
        }
        "minimax-code" | "minimax-code-global" => {
            if code_challenge.is_empty() {
                return Err("MiniMax Code sign-in requires a PKCE code challenge".into());
            }
            let account = if provider == "minimax-code" {
                "https://account.minimax.cn"
            } else {
                "https://account.minimax.io"
            };
            let resp = post_form(
                &format!("{account}/oauth2/device/code"),
                &[],
                &[
                    ("client_id", "mcode-public"),
                    ("scope", "agent.default"),
                    ("audience", "agent-backend"),
                    ("code_challenge", code_challenge),
                    ("code_challenge_method", "S256"),
                ],
            )
            .await?;
            let body = resp.json().unwrap_or_else(
                |_| json!({ "error": format!("invalid_json_response (HTTP {})", resp.status) }),
            );
            let pick_str = |k: &str| {
                str_field(&body, k)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            let user_code = pick_str("user_code");
            let device_code = pick_str("device_code");
            let uri = pick_str("verification_uri_complete")
                .or_else(|| pick_str("verification_uri"))
                .or_else(|| pick_str("verification_url"));
            let (Some(user_code), Some(uri)) = (user_code, uri) else {
                return Err(format!(
                    "MiniMax device code response unusable (HTTP {})",
                    resp.status
                ));
            };
            let poll_by_user = device_code.is_none();
            let mut m = Map::new();
            m.insert(
                "device_code".into(),
                json!(device_code.unwrap_or_else(|| user_code.clone())),
            );
            m.insert("user_code".into(), json!(user_code));
            m.insert("verification_uri".into(), json!(uri));
            m.insert(
                "expires_in".into(),
                json!(minimax_deadline(&body).unwrap_or(600)),
            );
            m.insert(
                "interval".into(),
                json!(minimax_interval(&body, poll_by_user)),
            );
            m.insert("_minimaxPollByUser".into(), json!(poll_by_user));
            extra.insert("_minimaxPollByUser".into(), json!(poll_by_user));
            m
        }
        _ => {
            return Err(format!(
                "Provider {provider} does not support device code flow"
            ));
        }
    };
    Ok(DeviceStart {
        data,
        extra,
        code_verifier: None,
    })
}

fn glm_success_code(code: Option<&Value>) -> bool {
    match code {
        None | Some(Value::Null) => true,
        Some(Value::Number(n)) => n.as_i64() == Some(0) || n.as_i64() == Some(200),
        Some(Value::String(s)) => s == "0" || s == "200",
        _ => false,
    }
}

fn glm_relative_seconds(expires_at: Option<&Value>) -> Option<i64> {
    let raw = expires_at.and_then(|v| match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    })?;
    if !raw.is_finite() || raw <= 0.0 {
        return None;
    }
    let ms = if raw > 1e12 { raw } else { raw * 1000.0 };
    let seconds = ((ms - now_ms() as f64) / 1000.0).floor() as i64;
    if seconds > 0 {
        Some(seconds)
    } else {
        None
    }
}

fn minimax_deadline(body: &Value) -> Option<i64> {
    let pos = |k: &str| {
        body.get(k)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
    };
    if let Some(v) = pos("expires_in") {
        return Some(v as i64);
    }
    let expired = pos("expired_in")?;
    if expired < 1e12 {
        Some(expired as i64)
    } else {
        Some((((expired - now_ms() as f64) / 1000.0).ceil() as i64).max(1))
    }
}

fn minimax_interval(body: &Value, poll_by_user: bool) -> i64 {
    let interval = body
        .get("interval")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0);
    match interval {
        None => 5,
        Some(v) if !poll_by_user => v as i64,
        Some(v) if v >= 60.0 => (v / 1000.0).round() as i64,
        Some(v) => v as i64,
    }
}

/// GET /api/oauth/{provider}/device-code — oracle route.js GET
/// `device-code`: 400 for non-device providers, else the provider's
/// device data plus the PKCE `codeVerifier` to thread into poll.
pub async fn provider_device_code(
    AxPath(provider): AxPath<String>,
    Query(q): Query<Map<String, Value>>,
) -> Response {
    let Some((canonical, flow)) = provider_flow(&provider) else {
        return server_error(format!("Unknown provider: {provider}"));
    };
    if flow != Flow::DeviceCode {
        return bad_request("Provider does not support device code flow");
    }
    // Oracle generateAuthData(provider, null) first: a PKCE pair is
    // always minted; only minimax-code sends the challenge upstream
    // (qoder rolls its own, the rest are no-PKCE device flows).
    let code_verifier = rand_b64url(32);
    let code_challenge = pkce_challenge(&code_verifier);
    let start = match request_device_code(canonical, &code_challenge, &q).await {
        Ok(s) => s,
        Err(e) => return server_error(e),
    };
    let verifier = start.code_verifier.clone().unwrap_or(code_verifier);
    let device_code = start
        .data
        .get("device_code")
        .map(js_string)
        .unwrap_or_default();
    if !device_code.is_empty() {
        let expires_in = start
            .data
            .get("expires_in")
            .and_then(Value::as_i64)
            .filter(|v| *v > 0)
            .map(|v| v * 1000)
            .unwrap_or(DEVICE_SESSION_TTL_MS);
        store_device_session(
            &device_code,
            DeviceSession {
                provider: canonical.to_string(),
                code_verifier: verifier.clone(),
                extra: start.extra.clone(),
                expires_at_ms: now_ms() + expires_in,
                used: false,
            },
        );
    }
    let mut out = start.data;
    out.insert("codeVerifier".into(), Value::String(verifier));
    ok_json(Value::Object(out))
}

// ---------------------------------------------------------------------------
// POST /api/oauth/{provider}/exchange
// ---------------------------------------------------------------------------

/// Parse a POST body the oracle way: invalid/empty JSON is
/// 400 `{error:"Invalid or empty request body"}`; a non-object JSON
/// body destructures to all-undefined fields.
fn parse_post_body(body: &axum::body::Bytes) -> Result<Map<String, Value>, Response> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Ok(Map::new()),
        Err(_) => Err(bad_request("Invalid or empty request body")),
    }
}

fn body_str(body: &Map<String, Value>, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// Save the mapped tokens as a provider connection (oracle route:
/// `{provider, authType, ...tokenData, expiresAt, testStatus:"active"}`
/// via createProviderConnection) and shape the success response.
/// `expiresAt` is derived from `expiresIn` unless mapTokens already
/// supplied an absolute one (grok-cli); an explicit null expiresIn
/// yields null expiresAt, matching `tokenData.expiresIn ? ... : null`.
fn save_connection(
    state: &AppState,
    provider: &str,
    auth_type: &str,
    mapped: Map<String, Value>,
    include_identity: bool,
) -> Response {
    let mut conn = Map::new();
    conn.insert("provider".into(), json!(provider));
    conn.insert("authType".into(), json!(auth_type));
    for (k, v) in &mapped {
        conn.insert(k.clone(), v.clone());
    }
    if !conn.contains_key("expiresAt") {
        let expires_at = match mapped.get("expiresIn").and_then(Value::as_f64) {
            Some(secs) if secs != 0.0 => {
                Value::String(format_iso_from_ms(now_ms() + (secs * 1000.0) as i64))
            }
            _ => Value::Null,
        };
        conn.insert("expiresAt".into(), expires_at);
    }
    conn.insert("testStatus".into(), json!("active"));
    match state.store.create_provider_connection(&Value::Object(conn)) {
        Ok(created) => {
            let mut connection = Map::new();
            connection.insert(
                "id".into(),
                created.get("id").cloned().unwrap_or(Value::Null),
            );
            connection.insert(
                "provider".into(),
                created.get("provider").cloned().unwrap_or(json!(provider)),
            );
            if include_identity {
                connection.insert(
                    "email".into(),
                    created.get("email").cloned().unwrap_or(Value::Null),
                );
                connection.insert(
                    "displayName".into(),
                    created.get("displayName").cloned().unwrap_or(Value::Null),
                );
            }
            ok_json(json!({ "success": true, "connection": Value::Object(connection) }))
        }
        Err(e) => server_error(e),
    }
}

fn mapped_base(tokens: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    put(&mut m, "accessToken", tokens.get("access_token").cloned());
    put(&mut m, "refreshToken", tokens.get("refresh_token").cloned());
    put(&mut m, "expiresIn", tokens.get("expires_in").cloned());
    m
}

/// Google postExchange shared by gemini-cli/antigravity: userinfo
/// (best-effort) + loadCodeAssist project id (best-effort).
async fn google_post_exchange(access_token: &str, antigravity: bool) -> (Value, String) {
    let auth = bearer(access_token);
    let user_headers: Vec<(&str, &str)> = if antigravity {
        vec![
            ("Authorization", auth.as_str()),
            ("x-request-source", "local"),
        ]
    } else {
        vec![("Authorization", auth.as_str())]
    };
    let user_info = match get_json(
        "https://www.googleapis.com/oauth2/v1/userinfo?alt=json",
        &user_headers,
    )
    .await
    {
        Ok(resp) if resp.ok() => resp.json().unwrap_or_else(|_| json!({})),
        _ => json!({}),
    };
    // getOAuthClientMetadata(): {ideType:9, platform:<enum>, pluginType:2}
    let platform = if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            2
        } else {
            1
        }
    } else if cfg!(target_os = "linux") {
        if cfg!(target_arch = "aarch64") {
            4
        } else {
            3
        }
    } else if cfg!(target_os = "windows") {
        5
    } else {
        0
    };
    let metadata = json!({ "ideType": 9, "platform": platform, "pluginType": 2 });
    let mut project_id = String::new();
    if antigravity {
        let headers: Vec<(&str, &str)> = vec![
            ("Authorization", &auth),
            ("User-Agent", ANTIGRAVITY_UA),
            ("x-request-source", "local"),
        ];
        let mut tier_id = "legacy-tier".to_string();
        if let Ok(resp) = post_json(
            "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
            &headers,
            &json!({ "metadata": metadata }),
        )
        .await
        {
            if resp.ok() {
                if let Ok(data) = resp.json() {
                    project_id = google_project_id(&data);
                    if let Some(tiers) = data.get("allowedTiers").and_then(Value::as_array) {
                        for tier in tiers {
                            if tier.get("isDefault") == Some(&Value::Bool(true)) {
                                if let Some(id) = str_field(tier, "id") {
                                    tier_id = id.trim().to_string();
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        // Fire-and-forget onboarding (oracle does not block the save).
        if !project_id.is_empty() {
            let auth_owned = auth.clone();
            tokio::spawn(async move {
                for _ in 0..10 {
                    let headers: Vec<(&str, &str)> = vec![
                        ("Authorization", &auth_owned),
                        ("User-Agent", ANTIGRAVITY_UA),
                        ("x-request-source", "local"),
                    ];
                    match post_json(
                        "https://cloudcode-pa.googleapis.com/v1internal:onboardUser",
                        &headers,
                        &json!({ "tierId": tier_id, "metadata": metadata }),
                    )
                    .await
                    {
                        Ok(resp) if resp.ok() => {
                            if resp.json().ok().and_then(|d| d.get("done").cloned())
                                == Some(Value::Bool(true))
                            {
                                break;
                            }
                        }
                        _ => break,
                    }
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            });
        }
    } else if let Ok(resp) = post_json(
        "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
        &[("Authorization", &auth)],
        &json!({ "metadata": metadata, "mode": 1 }),
    )
    .await
    {
        if resp.ok() {
            if let Ok(data) = resp.json() {
                project_id = google_project_id(&data);
            }
        }
    }
    (user_info, project_id)
}

fn google_project_id(data: &Value) -> String {
    match data.get("cloudaicompanionProject") {
        Some(Value::Object(o)) => o
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// Cline/clinepass exchange: the code is usually base64 JSON token
/// data; fall back to the token endpoint. `token_url` differs
/// (cline tokenExchangeUrl vs clinepass tokenUrl, same value).
async fn cline_exchange(
    label: &str,
    token_url: &str,
    code: &str,
    redirect_uri: &str,
) -> Result<Value, String> {
    let decoded = b64_decode_lenient(code)
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|text| {
            let last_brace = text.rfind('}')?;
            serde_json::from_str::<Value>(&text[..=last_brace]).ok()
        });
    if let Some(token_data) = decoded {
        if token_data.is_object() {
            return Ok(json!({
                "access_token": token_data.get("accessToken").cloned().unwrap_or(Value::Null),
                "refresh_token": token_data.get("refreshToken").cloned().unwrap_or(Value::Null),
                "email": token_data.get("email").cloned().unwrap_or(Value::Null),
                "firstName": token_data.get("firstName").cloned().unwrap_or(Value::Null),
                "lastName": token_data.get("lastName").cloned().unwrap_or(Value::Null),
                "expires_at": token_data.get("expiresAt").cloned().unwrap_or(Value::Null),
            }));
        }
    }
    let resp = post_json(
        token_url,
        &[],
        &json!({
            "grant_type": "authorization_code",
            "code": code,
            "client_type": "extension",
            "redirect_uri": redirect_uri
        }),
    )
    .await?;
    if !resp.ok() {
        return Err(format!("{label} token exchange failed: {}", resp.text));
    }
    let data = resp.json()?;
    let inner = data.get("data").cloned().unwrap_or(Value::Null);
    Ok(json!({
        "access_token": inner.get("accessToken").cloned()
            .filter(|v| js_truthy(Some(v)))
            .or_else(|| data.get("accessToken").cloned())
            .unwrap_or(Value::Null),
        "refresh_token": inner.get("refreshToken").cloned()
            .filter(|v| js_truthy(Some(v)))
            .or_else(|| data.get("refreshToken").cloned())
            .unwrap_or(Value::Null),
        "email": inner.get("userInfo").and_then(|u| u.get("email")).cloned().unwrap_or_else(|| json!("")),
        "expires_at": inner.get("expiresAt").cloned()
            .filter(|v| js_truthy(Some(v)))
            .or_else(|| data.get("expiresAt").cloned())
            .unwrap_or(Value::Null),
    }))
}

fn cline_map_tokens(tokens: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    put(&mut m, "accessToken", tokens.get("access_token").cloned());
    put(&mut m, "refreshToken", tokens.get("refresh_token").cloned());
    let expires_in = match tokens.get("expires_at") {
        Some(Value::String(s)) => parse_iso_ms(s)
            .map(|ms| ((ms - now_ms()) as f64 / 1000.0).floor() as i64)
            .unwrap_or(3600),
        Some(Value::Number(n)) => {
            // JS new Date(number) is epoch ms.
            let ms = n.as_f64().unwrap_or(0.0);
            ((ms - now_ms() as f64) / 1000.0).floor() as i64
        }
        _ => 3600,
    };
    m.insert("expiresIn".into(), json!(expires_in));
    put(&mut m, "email", tokens.get("email").cloned());
    let mut psd = Map::new();
    put(&mut psd, "firstName", tokens.get("firstName").cloned());
    put(&mut psd, "lastName", tokens.get("lastName").cloned());
    m.insert("providerSpecificData".into(), Value::Object(psd));
    m
}

/// Trae exchange (oracle providers/trae.js): paste-token mode or
/// callback URL -> ExchangeToken over the hardcoded origin allowlist.
async fn trae_exchange(code: &str) -> Result<Map<String, Value>, String> {
    let trimmed = code.trim();
    let looks_callback = trimmed.contains(['?', '=', '&'])
        && (trimmed.contains("refreshToken") || trimmed.contains("refresh_token"));
    let (access_token, refresh_token, expires_in, expires_at, auth_method) = if !looks_callback {
        let clean = trimmed
            .strip_prefix("Cloud-IDE-JWT ")
            .or_else(|| trimmed.strip_prefix("cloud-ide-jwt "))
            .or_else(|| trimmed.strip_prefix("Bearer "))
            .or_else(|| trimmed.strip_prefix("bearer "))
            .unwrap_or(trimmed)
            .trim_start();
        (
            clean.to_string(),
            Value::Null,
            Some(14 * 24 * 60 * 60i64),
            None,
            "imported",
        )
    } else {
        let params = parse_callback_params(trimmed);
        let pick = |keys: &[&str]| -> Option<String> {
            keys.iter().find_map(|k| {
                params
                    .get(*k)
                    .and_then(Value::as_str)
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
            })
        };
        if let Some(err) = pick(&["error", "error_code", "errorCode"]) {
            return Err(
                match pick(&["error_description", "error_desc", "message"]) {
                    Some(desc) => format!("Trae auth failed: {err} ({desc})"),
                    None => format!("Trae auth failed: {err}"),
                },
            );
        }
        let refresh = pick(&["refreshToken", "refresh_token", "RefreshToken"])
            .ok_or("Trae callback missing refreshToken")?;
        if pick(&[
            "loginHost",
            "login_host",
            "LoginHost",
            "host",
            "consoleHost",
        ])
        .is_none()
        {
            return Err("Trae callback missing loginHost".into());
        }
        let cloudide = pick(&[
            "x-cloudide-token",
            "xCloudideToken",
            "accessToken",
            "access_token",
            "token",
        ]);
        // SSRF guard: loginHost from the callback is NOT honored;
        // only the hardcoded HTTPS allowlist is tried.
        const ORIGINS: [&str; 4] = [
            "https://api.marscode.com",
            "https://api.trae.ai",
            "https://www.trae.ai",
            "https://www.marscode.com",
        ];
        let body = json!({
            "ClientID": "ono9krqynydwx5",
            "RefreshToken": refresh,
            "ClientSecret": "-",
            "UserID": ""
        });
        let mut last_err = "no successful response".to_string();
        let mut exchanged = None;
        for origin in ORIGINS {
            let url = format!("{origin}/cloudide/api/v3/trae/oauth/ExchangeToken");
            let mut headers: Vec<(&str, &str)> =
                vec![("User-Agent", "Trae/1.0.0 antigravity-cockpit-tools")];
            if let Some(t) = &cloudide {
                headers.push(("x-cloudide-token", t));
            }
            match post_json(&url, &headers, &body).await {
                Ok(resp) if resp.ok() => match resp.json() {
                    Ok(data) => {
                        if let Some(at) = extract_json_path(
                            &data,
                            &[
                                &["Result", "AccessToken"],
                                &["Result", "accessToken"],
                                &["result", "access_token"],
                                &["accessToken"],
                            ],
                        ) {
                            let rt = extract_json_path(
                                &data,
                                &[
                                    &["Result", "RefreshToken"],
                                    &["result", "refresh_token"],
                                    &["refreshToken"],
                                ],
                            )
                            .unwrap_or_else(|| refresh.clone());
                            let exp_at = extract_json_path(
                                &data,
                                &[
                                    &["Result", "ExpiresAt"],
                                    &["Result", "expiresAt"],
                                    &["result", "expires_at"],
                                    &["expiresAt"],
                                ],
                            )
                            .and_then(|s| s.parse::<i64>().ok());
                            exchanged = Some((at, json!(rt), None, exp_at, "oauth"));
                            break;
                        }
                        let msg = extract_json_path(
                            &data,
                            &[&["message"], &["msg"], &["error"], &["Result", "Message"]],
                        )
                        .unwrap_or_else(|| "missing AccessToken".to_string());
                        last_err = format!("{url} {msg}");
                    }
                    Err(_) => last_err = format!("{url} invalid JSON"),
                },
                Ok(resp) => last_err = format!("{url} HTTP {}", resp.status),
                Err(e) => last_err = format!("{url} {e}"),
            }
        }
        exchanged.ok_or_else(|| format!("Trae ExchangeToken failed: {last_err}"))?
    };

    // postExchange: GetUserInfo (best-effort) over the allowlist.
    let mut user_info = Map::new();
    for origin in [
        "https://api.marscode.com",
        "https://api.trae.ai",
        "https://www.trae.ai",
        "https://www.marscode.com",
    ] {
        let url = format!("{origin}/cloudide/api/v3/trae/GetUserInfo");
        if let Ok(resp) = post_json(
            &url,
            &[
                ("User-Agent", "Trae/1.0.0 antigravity-cockpit-tools"),
                ("x-cloudide-token", &access_token),
            ],
            &json!({}),
        )
        .await
        {
            if resp.ok() {
                if let Ok(data) = resp.json() {
                    let fields: [(&str, &[&[&str]]); 6] = [
                        (
                            "email",
                            &[
                                &["Result", "NonPlainTextEmail"],
                                &["Result", "Email"],
                                &["Result", "email"],
                                &["email"],
                                &["data", "email"],
                            ],
                        ),
                        (
                            "name",
                            &[
                                &["Result", "ScreenName"],
                                &["Result", "Nickname"],
                                &["Result", "Name"],
                                &["result", "nickname"],
                                &["nickname"],
                                &["name"],
                            ],
                        ),
                        (
                            "aiRegion",
                            &[
                                &["Result", "AIRegion"],
                                &["Result", "aiRegion"],
                                &["aiRegion"],
                            ],
                        ),
                        (
                            "region",
                            &[&["Result", "Region"], &["Result", "region"], &["region"]],
                        ),
                        (
                            "tenant",
                            &[
                                &["Result", "TenantID"],
                                &["Result", "tenantId"],
                                &["tenantId"],
                            ],
                        ),
                        (
                            "userId",
                            &[&["Result", "UserID"], &["Result", "userId"], &["userId"]],
                        ),
                    ];
                    for (key, paths) in fields {
                        if let Some(v) = extract_json_path(&data, paths) {
                            user_info.insert(key.into(), json!(v));
                        }
                    }
                    break;
                }
            }
        }
    }

    let expires_in = expires_in
        .or_else(|| expires_at.map(|at| (at - now_ms() / 1000).max(60)))
        .unwrap_or(14 * 24 * 60 * 60);
    let ai_region = user_info
        .get("aiRegion")
        .and_then(Value::as_str)
        .unwrap_or("US-East")
        .to_string();
    let scope = {
        let r = ai_region.to_lowercase();
        if r == "sg" || r.contains("singapore") {
            "marscode-sg"
        } else if r == "cn" || r.contains("cn") || r.contains("china") {
            "marscode-cn"
        } else {
            "marscode-us"
        }
    };
    let mut m = Map::new();
    m.insert("accessToken".into(), json!(access_token));
    m.insert("refreshToken".into(), refresh_token);
    m.insert("expiresIn".into(), json!(expires_in));
    if let Some(email) = user_info.get("email") {
        m.insert("email".into(), email.clone());
    }
    if let Some(name) = user_info.get("name") {
        m.insert("displayName".into(), name.clone());
    }
    m.insert(
        "providerSpecificData".into(),
        json!({
            "authMethod": auth_method,
            "aiRegion": ai_region,
            "region": user_info.get("region").cloned().unwrap_or_else(|| json!(ai_region)),
            "tenant": user_info.get("tenant").cloned().unwrap_or_else(|| json!("marscode")),
            "userId": user_info.get("userId").cloned().unwrap_or_else(|| json!("")),
            "scope": scope,
            "webId": "",
            "bizUserId": "",
            "userUniqueId": "",
            "appLanguage": "en",
            "appVersion": "3.5.54",
            "userRegion": if ai_region == "SG" { "SG" } else { "US" },
            "userIdentity": "Free"
        }),
    );
    Ok(m)
}

/// Parse a callback URL/query string into params (URLSearchParams).
fn parse_callback_params(raw: &str) -> Map<String, Value> {
    let text = raw.trim();
    let query = if let Some(idx) = text.find('?') {
        &text[idx + 1..]
    } else if let Some(stripped) = text.strip_prefix('#') {
        stripped
    } else {
        text
    };
    let mut out = Map::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        out.insert(
            percent_decode(k, true),
            Value::String(percent_decode(v, true)),
        );
    }
    out
}

fn percent_decode(s: &str, plus_as_space: bool) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b'+' if plus_as_space => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Windsurf exchange (oracle providers/windsurf.js): paste-token
/// (sk-ws- key or firebase JWT) or callback URL -> RegisterUser.
async fn windsurf_exchange(code: &str, state: &str) -> Result<Map<String, Value>, String> {
    async fn seat_request(path: &str, base: &str, body: &Value) -> Result<Value, String> {
        let url = format!("{}{path}", base.trim_end_matches('/'));
        let resp = post_json(&url, &[("User-Agent", "antigravity-cockpit-tools")], body).await?;
        if !resp.ok() {
            return Err(format!(
                "Windsurf {path} HTTP {}: {}",
                resp.status,
                resp.text.chars().take(200).collect::<String>()
            ));
        }
        resp.json()
            .map_err(|_| format!("Windsurf {path} invalid JSON"))
    }
    const REGISTER_BASE: &str = "https://register.windsurf.com";
    const REGISTER_PATH: &str = "/exa.seat_management_pb.SeatManagementService/RegisterUser";
    const ONE_TIME_PATH: &str = "/exa.seat_management_pb.SeatManagementService/GetOneTimeAuthToken";
    const CURRENT_USER_PATH: &str = "/exa.seat_management_pb.SeatManagementService/GetCurrentUser";
    const DEFAULT_API_SERVER: &str = "https://server.codeium.com";

    async fn register_user(
        firebase_id_token: &str,
    ) -> Result<(String, String, Option<String>), String> {
        let data = seat_request(
            REGISTER_PATH,
            REGISTER_BASE,
            &json!({ "firebase_id_token": firebase_id_token }),
        )
        .await?;
        let api_key = extract_json_path(&data, &[&["apiKey"], &["api_key"]])
            .ok_or("Windsurf RegisterUser missing apiKey")?;
        let api_server_url = extract_json_path(&data, &[&["apiServerUrl"], &["api_server_url"]])
            .unwrap_or_else(|| DEFAULT_API_SERVER.to_string());
        let name = extract_json_path(&data, &[&["name"]]);
        Ok((api_key, api_server_url, name))
    }

    let trimmed = code.trim();
    let looks_callback = trimmed.contains('?') || trimmed.contains("access_token=");
    let (access_token, api_server_url, firebase_id_token, auth_method) = if !looks_callback {
        let clean = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
            .unwrap_or(trimmed)
            .trim_start();
        if clean.starts_with("sk-ws-") {
            (
                clean.to_string(),
                DEFAULT_API_SERVER.to_string(),
                None,
                "imported",
            )
        } else {
            let (api_key, url, _name) = register_user(clean).await?;
            (api_key, url, Some(clean.to_string()), "imported")
        }
    } else {
        let params = parse_callback_params(trimmed);
        let pick = |keys: &[&str]| -> Option<String> {
            keys.iter().find_map(|k| {
                params
                    .get(*k)
                    .and_then(Value::as_str)
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
            })
        };
        if let Some(err) = pick(&["error"]) {
            return Err(match pick(&["error_description"]) {
                Some(desc) => format!("Windsurf auth failed: {err} ({desc})"),
                None => format!("Windsurf auth failed: {err}"),
            });
        }
        let firebase =
            pick(&["access_token", "token"]).ok_or("Windsurf callback missing access_token")?;
        if !state.is_empty() {
            if let Some(cb_state) = pick(&["state"]) {
                if cb_state != state {
                    return Err("Windsurf callback state mismatch".into());
                }
            }
        }
        let (api_key, url, _name) = register_user(&firebase).await?;
        (api_key, url, Some(firebase), "oauth")
    };

    // postExchange: best-effort email/name via one-time auth token.
    let (mut email, mut name) = (None, None);
    if let Some(firebase) = &firebase_id_token {
        if let Ok(auth_res) = seat_request(
            ONE_TIME_PATH,
            &api_server_url,
            &json!({ "firebaseIdToken": firebase }),
        )
        .await
        {
            if let Some(auth_token) =
                extract_json_path(&auth_res, &[&["authToken"], &["auth_token"]])
            {
                if let Ok(user_res) = seat_request(
                    CURRENT_USER_PATH,
                    &api_server_url,
                    &json!({ "authToken": auth_token, "includeSubscription": true }),
                )
                .await
                {
                    let user = user_res
                        .get("user")
                        .cloned()
                        .unwrap_or_else(|| user_res.clone());
                    email = extract_json_path(&user, &[&["email"]]);
                    name = extract_json_path(&user, &[&["name"]]);
                }
            }
        }
    }

    let mut m = Map::new();
    m.insert("accessToken".into(), json!(access_token));
    m.insert("refreshToken".into(), Value::Null);
    m.insert("expiresIn".into(), Value::Null);
    if let Some(email) = email {
        m.insert("email".into(), json!(email));
    }
    if let Some(name) = name {
        m.insert("displayName".into(), json!(name));
    }
    m.insert(
        "providerSpecificData".into(),
        json!({
            "authMethod": auth_method,
            "apiServerUrl": api_server_url,
            "firebaseIdToken": firebase_id_token,
        }),
    );
    Ok(m)
}

/// Oracle exchangeTokens + mapTokens for the authorization-code
/// providers. Returns the mapped connection fields.
async fn exchange_and_map(
    provider: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
    state: &str,
    meta: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let meta_str = |k: &str| meta.get(k).and_then(Value::as_str).unwrap_or("");
    match provider {
        "claude" => {
            let (auth_code, code_state) = match code.split_once('#') {
                Some((c, s)) => (c, s),
                None => (code, ""),
            };
            let resp = post_json(
                "https://api.anthropic.com/v1/oauth/token",
                &[],
                &json!({
                    "code": auth_code,
                    "state": if code_state.is_empty() { state } else { code_state },
                    "grant_type": "authorization_code",
                    "client_id": CLAUDE_CLIENT_ID,
                    "redirect_uri": redirect_uri,
                    "code_verifier": code_verifier
                }),
            )
            .await?;
            if !resp.ok() {
                return Err(format!("Token exchange failed: {}", resp.text));
            }
            let tokens = resp.json()?;
            let mut m = mapped_base(&tokens);
            put(&mut m, "scope", tokens.get("scope").cloned());
            Ok(m)
        }
        "codex" => {
            let resp = post_form(
                "https://auth.openai.com/oauth/token",
                &[],
                &[
                    ("grant_type", "authorization_code"),
                    ("client_id", CODEX_CLIENT_ID),
                    ("code", code),
                    ("redirect_uri", redirect_uri),
                    ("code_verifier", code_verifier),
                ],
            )
            .await?;
            if !resp.ok() {
                return Err(format!("Token exchange failed: {}", resp.text));
            }
            let tokens = resp.json()?;
            let (email, account_id, plan_type) = codex_account_info(str_field(&tokens, "id_token"));
            let mut m = mapped_base(&tokens);
            put(&mut m, "idToken", tokens.get("id_token").cloned());
            m.insert("lastRefreshAt".into(), json!(format_iso_from_ms(now_ms())));
            let email = email
                .filter(|v| js_truthy(Some(v)))
                .or_else(|| email_from_jwt(str_field(&tokens, "access_token")));
            put(&mut m, "email", email);
            if js_truthy(account_id.as_ref()) || js_truthy(plan_type.as_ref()) {
                let mut psd = Map::new();
                put(&mut psd, "chatgptAccountId", account_id);
                put(&mut psd, "chatgptPlanType", plan_type);
                m.insert("providerSpecificData".into(), Value::Object(psd));
            }
            Ok(m)
        }
        "xai" => {
            let (_, token_url) = xai_endpoints().await;
            let resp = post_form(
                &token_url,
                &[],
                &[
                    ("grant_type", "authorization_code"),
                    ("client_id", XAI_CLIENT_ID),
                    ("code", code),
                    ("redirect_uri", redirect_uri),
                    ("code_verifier", code_verifier),
                ],
            )
            .await?;
            if !resp.ok() {
                return Err(format!("xAI token exchange failed: {}", resp.text));
            }
            let tokens = resp.json()?;
            let mut m = mapped_base(&tokens);
            put(&mut m, "scope", tokens.get("scope").cloned());
            put(
                &mut m,
                "email",
                xai_id_token_email(str_field(&tokens, "id_token")),
            );
            if js_truthy(tokens.get("id_token")) {
                m.insert(
                    "providerSpecificData".into(),
                    json!({ "idToken": tokens.get("id_token").cloned().unwrap_or(Value::Null) }),
                );
            }
            Ok(m)
        }
        "gemini-cli" | "antigravity" => {
            let (client_id, client_secret) = if provider == "gemini-cli" {
                (GOOGLE_CLIENT_ID, GOOGLE_CLIENT_SECRET)
            } else {
                (ANTIGRAVITY_CLIENT_ID, ANTIGRAVITY_CLIENT_SECRET)
            };
            let resp = post_form(
                "https://oauth2.googleapis.com/token",
                &[],
                &[
                    ("grant_type", "authorization_code"),
                    ("client_id", client_id),
                    ("client_secret", client_secret),
                    ("code", code),
                    ("redirect_uri", redirect_uri),
                ],
            )
            .await?;
            if !resp.ok() {
                return Err(format!("Token exchange failed: {}", resp.text));
            }
            let tokens = resp.json()?;
            let access = str_field(&tokens, "access_token").unwrap_or("");
            let (user_info, project_id) =
                google_post_exchange(access, provider == "antigravity").await;
            let mut m = mapped_base(&tokens);
            put(&mut m, "scope", tokens.get("scope").cloned());
            put(&mut m, "email", user_info.get("email").cloned());
            m.insert("projectId".into(), json!(project_id));
            Ok(m)
        }
        "iflow" => {
            let basic = b64_std(format!("{IFLOW_CLIENT_ID}:{IFLOW_CLIENT_SECRET}").as_bytes());
            let auth = format!("Basic {basic}");
            let resp = post_form(
                "https://iflow.cn/oauth/token",
                &[("Authorization", &auth)],
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", redirect_uri),
                    ("client_id", IFLOW_CLIENT_ID),
                    ("client_secret", IFLOW_CLIENT_SECRET),
                ],
            )
            .await?;
            if !resp.ok() {
                return Err(format!("Token exchange failed: {}", resp.text));
            }
            let tokens = resp.json()?;
            // postExchange must succeed to get the API key.
            let access = str_field(&tokens, "access_token").unwrap_or("");
            let user_resp = get_json(
                &format!(
                    "https://iflow.cn/api/oauth/getUserInfo?accessToken={}",
                    encode_uri_component(access)
                ),
                &[],
            )
            .await?;
            if !user_resp.ok() {
                return Err(format!("Failed to fetch user info: {}", user_resp.text));
            }
            let result = user_resp.json()?;
            if result.get("success") != Some(&Value::Bool(true)) {
                return Err(format!(
                    "User info request failed: {}",
                    str_field(&result, "message").unwrap_or("Unknown error")
                ));
            }
            let user_info = result.get("data").cloned().unwrap_or(json!({}));
            let api_key = str_field(&user_info, "apiKey").unwrap_or("");
            if api_key.trim().is_empty() {
                return Err("Empty API key returned from iFlow".into());
            }
            let email = str_field(&user_info, "email")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    str_field(&user_info, "phone")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                });
            if email.is_none() {
                return Err("Missing account email/phone in user info".into());
            }
            let mut m = mapped_base(&tokens);
            m.insert("apiKey".into(), json!(api_key));
            put(
                &mut m,
                "email",
                user_info
                    .get("email")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .or_else(|| user_info.get("phone").cloned()),
            );
            put(
                &mut m,
                "displayName",
                user_info
                    .get("nickname")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .or_else(|| user_info.get("name").cloned()),
            );
            Ok(m)
        }
        "cline" => {
            let tokens = cline_exchange(
                "Cline",
                "https://api.cline.bot/api/v1/auth/token",
                code,
                redirect_uri,
            )
            .await?;
            Ok(cline_map_tokens(&tokens))
        }
        "clinepass" => {
            let tokens = cline_exchange(
                "ClinePass",
                "https://api.cline.bot/api/v1/auth/token",
                code,
                redirect_uri,
            )
            .await?;
            Ok(cline_map_tokens(&tokens))
        }
        "gitlab" => {
            let base = {
                let b = meta_str("baseUrl");
                if b.is_empty() {
                    "https://gitlab.com"
                } else {
                    b
                }
            };
            let client_id = meta_str("clientId");
            let client_secret = meta_str("clientSecret");
            let mut pairs: Vec<(&str, &str)> = vec![
                ("client_id", client_id),
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect_uri),
                ("code_verifier", code_verifier),
            ];
            if !client_secret.is_empty() {
                pairs.push(("client_secret", client_secret));
            }
            let resp = post_form(&format!("{base}/oauth/token"), &[], &pairs).await?;
            if !resp.ok() {
                return Err(format!("GitLab token exchange failed: {}", resp.text));
            }
            let tokens = resp.json()?;
            let access = str_field(&tokens, "access_token").unwrap_or("");
            let auth = bearer(access);
            let user =
                match get_json(&format!("{base}/api/v4/user"), &[("Authorization", &auth)]).await {
                    Ok(r) if r.ok() => r.json().unwrap_or_else(|_| json!({})),
                    _ => json!({}),
                };
            let mut m = mapped_base(&tokens);
            put(&mut m, "scope", tokens.get("scope").cloned());
            m.insert(
                "providerSpecificData".into(),
                json!({
                    "username": str_field(&user, "username").unwrap_or(""),
                    "email": str_field(&user, "email")
                        .filter(|s| !s.is_empty())
                        .or_else(|| str_field(&user, "public_email"))
                        .unwrap_or(""),
                    "name": str_field(&user, "name").unwrap_or(""),
                    "baseUrl": base,
                    "clientId": client_id,
                    "authKind": "oauth"
                }),
            );
            Ok(m)
        }
        "kimchi" => {
            let access_token = code.trim();
            if access_token.is_empty() {
                return Err("Missing Kimchi token".into());
            }
            let auth = bearer(access_token);
            let validation = get_json(
                "https://api.cast.ai/v1/llm/openai/supported-providers",
                &[("Authorization", &auth)],
            )
            .await?;
            if !validation.ok() {
                return Err(format!(
                    "Kimchi token validation failed: {}",
                    validation.status
                ));
            }
            let user = match get_json(
                "https://app.kimchi.dev/api/v1/me",
                &[("Authorization", &auth)],
            )
            .await
            {
                Ok(r) if r.ok() => r.json().unwrap_or_else(|_| json!({})),
                _ => json!({}),
            };
            let user_id = user
                .get("id")
                .filter(|v| js_truthy(Some(v)))
                .map(js_string)
                .unwrap_or_default();
            let username = str_field(&user, "username").unwrap_or("");
            let email = match str_field(&user, "email").filter(|s| !s.is_empty()) {
                Some(e) => json!(e),
                None if !user_id.is_empty() => json!(format!("kimchi-user-{user_id}")),
                None => Value::Null,
            };
            let mut m = Map::new();
            m.insert("accessToken".into(), json!(access_token));
            m.insert("refreshToken".into(), Value::Null);
            m.insert("email".into(), email);
            m.insert(
                "displayName".into(),
                str_field(&user, "name")
                    .filter(|s| !s.is_empty())
                    .or_else(|| Some(username).filter(|s| !s.is_empty()))
                    .map(|s| json!(s))
                    .unwrap_or(Value::Null),
            );
            m.insert(
                "providerSpecificData".into(),
                json!({
                    "authMethod": "browser_token",
                    "userId": user_id,
                    "username": username
                }),
            );
            Ok(m)
        }
        "trae" => trae_exchange(code).await,
        "windsurf" => windsurf_exchange(code, state).await,
        _ => Err(format!(
            "OAuth exchange for provider {provider} not implemented"
        )),
    }
}

/// POST /api/oauth/{provider}/exchange — oracle route.js POST
/// `exchange`: xiaomi-mimo/zed delegate to their dedicated
/// handlers, trae/windsurf accept callback-or-paste tokens, a raw
/// JWT `code` becomes an access_token connection, otherwise the
/// authorization code is exchanged and saved.
pub async fn provider_exchange(
    State(state): State<AppState>,
    AxPath(provider): AxPath<String>,
    body: axum::body::Bytes,
) -> Response {
    if provider == "xiaomi-mimo" {
        return crate::oauth_extra_routes::xiaomi_mimo_exchange(State(state), body).await;
    }
    if provider == "zed" {
        return crate::oauth_extra_routes::zed_exchange(State(state), body).await;
    }
    let body_map = match parse_post_body(&body) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let code = body_str(&body_map, "code");
    let redirect_uri = body_str(&body_map, "redirectUri");
    let code_verifier = body_str(&body_map, "codeVerifier");
    let oauth_state = body_str(&body_map, "state");
    let mut meta = body_map
        .get("meta")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(system_id) = body_map.get("systemId").filter(|v| js_truthy(Some(v))) {
        meta.insert("systemId".into(), system_id.clone());
    }

    let Some((canonical, flow)) = provider_flow(&provider) else {
        // Oracle: missing-fields check runs before getProvider, and
        // the JWT branch runs before exchangeTokens.
        if (code.is_empty() || redirect_uri.is_empty() || code_verifier.is_empty())
            && !(code.starts_with("eyJ") && code.contains('.'))
        {
            return bad_request("Missing required fields");
        }
        if code.starts_with("eyJ") && code.contains('.') {
            return save_jwt_connection(&state, &provider, &code);
        }
        return server_error(format!("Unknown provider: {provider}"));
    };

    // Trae/Windsurf: code is a raw callback URL or a pasted token;
    // no PKCE, no redirect requirement.
    if canonical == "trae" || canonical == "windsurf" {
        let token = code.trim().to_string();
        if token.is_empty() {
            return bad_request("Missing token or callback URL");
        }
        if let Err(r) = check_auth_session(canonical, &oauth_state, &code_verifier, &redirect_uri) {
            return r;
        }
        return match exchange_and_map(
            canonical,
            &token,
            &redirect_uri,
            &code_verifier,
            &oauth_state,
            &meta,
        )
        .await
        {
            Ok(mapped) => {
                consume_auth_session(&oauth_state);
                let auth_type = if canonical == "windsurf" {
                    "api_key"
                } else {
                    "oauth"
                };
                save_connection(&state, canonical, auth_type, mapped, true)
            }
            Err(e) => server_error(e),
        };
    }

    // Raw JWT access token pasted as `code` (oracle eyJ branch).
    if code.starts_with("eyJ") && code.contains('.') {
        return save_jwt_connection(&state, canonical, &code);
    }

    if flow == Flow::DeviceCode || flow == Flow::ImportToken {
        // Oracle would crash on the missing exchangeToken function;
        // a precise 501 names the working route instead.
        if code.is_empty() || redirect_uri.is_empty() || code_verifier.is_empty() {
            return bad_request("Missing required fields");
        }
        return if flow == Flow::ImportToken {
            not_implemented(format!(
                "OAuth exchange for provider {canonical} not implemented: cursor is import-token only in the oracle (providers/cursor.js has no exchangeToken); use POST /api/oauth/cursor/import"
            ))
        } else {
            not_implemented(format!(
                "OAuth exchange for provider {canonical} not implemented: {canonical} is a device_code provider in the oracle (providers/{canonical}.js has no exchangeToken); use GET /api/oauth/{canonical}/device-code + POST /api/oauth/{canonical}/poll"
            ))
        };
    }

    // Cline/ClinePass/Kimchi use authorization_code without PKCE.
    let no_pkce = matches!(canonical, "cline" | "clinepass" | "kimchi");
    if code.is_empty() || redirect_uri.is_empty() || (code_verifier.is_empty() && !no_pkce) {
        return bad_request("Missing required fields");
    }

    // Server-side state/PKCE session validation (see module docs).
    // Meta captured at authorize time (gitlab) fills gaps the modal
    // did not resend.
    let session_meta =
        match check_auth_session(canonical, &oauth_state, &code_verifier, &redirect_uri) {
            Ok(m) => m,
            Err(r) => return r,
        };
    for (k, v) in session_meta {
        meta.entry(k).or_insert(v);
    }

    match exchange_and_map(
        canonical,
        &code,
        &redirect_uri,
        &code_verifier,
        &oauth_state,
        &meta,
    )
    .await
    {
        Ok(mapped) => {
            consume_auth_session(&oauth_state);
            save_connection(&state, canonical, "oauth", mapped, true)
        }
        Err(e) => server_error(e),
    }
}

/// Validate the persisted authorize session for an exchange.
/// Returns the session meta (empty when no session applies).
/// Enforced providers presenting a state must present a live,
/// unconsumed, provider-matching session with a matching verifier;
/// other providers are only checked when a session exists.
fn check_auth_session(
    provider: &str,
    oauth_state: &str,
    code_verifier: &str,
    redirect_uri: &str,
) -> Result<Map<String, Value>, Response> {
    if oauth_state.is_empty() {
        return Ok(Map::new());
    }
    let session = auth_sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(oauth_state)
        .cloned();
    let Some(session) = session else {
        if state_enforced(provider) {
            return Err(bad_request(
                "OAuth state not found or expired; restart the login flow",
            ));
        }
        return Ok(Map::new());
    };
    if session.expires_at_ms <= now_ms() {
        auth_sessions()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(oauth_state);
        return Err(bad_request("OAuth state expired; restart the login flow"));
    }
    if session.provider != provider {
        return Err(bad_request("OAuth state provider mismatch"));
    }
    if !code_verifier.is_empty() && code_verifier != session.code_verifier {
        return Err(bad_request("OAuth code verifier mismatch"));
    }
    if state_enforced(provider) && !redirect_uri.is_empty() && redirect_uri != session.redirect_uri
    {
        return Err(bad_request("OAuth redirect URI mismatch"));
    }
    Ok(session.meta)
}

fn consume_auth_session(oauth_state: &str) {
    if !oauth_state.is_empty() {
        auth_sessions()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(oauth_state);
    }
}

/// Oracle JWT-as-code branch: store as an `access_token` connection
/// with the ChatGPT account claims extracted from the token.
fn save_jwt_connection(state: &AppState, provider: &str, code: &str) -> Response {
    let (info_email, info_account, info_plan) = codex_account_info(Some(code));
    let payload = jwt_payload_value(code).unwrap_or(Value::Null);
    let account_id = info_account
        .filter(|v| js_truthy(Some(v)))
        .or_else(|| payload.get("account_id").cloned());
    let plan_type = info_plan
        .filter(|v| js_truthy(Some(v)))
        .or_else(|| payload.get("plan_type").cloned());
    let email = info_email
        .filter(|v| js_truthy(Some(v)))
        .or_else(|| payload.get("email").cloned());
    let mut psd = Map::new();
    psd.insert("authMethod".into(), json!("access_token"));
    if js_truthy(account_id.as_ref()) {
        put(&mut psd, "chatgptAccountId", account_id);
    }
    if js_truthy(plan_type.as_ref()) {
        put(&mut psd, "chatgptPlanType", plan_type);
    }
    let mut mapped = Map::new();
    mapped.insert("accessToken".into(), json!(code));
    mapped.insert(
        "email".into(),
        email.filter(|v| js_truthy(Some(v))).unwrap_or(Value::Null),
    );
    mapped.insert("providerSpecificData".into(), Value::Object(psd));
    save_connection(state, provider, "access_token", mapped, true)
}

fn jwt_payload_value(token: &str) -> Option<Value> {
    openproxy_auth::oauth::provider_helpers::decode_jwt_payload(token)
}

// ---------------------------------------------------------------------------
// POST /api/oauth/{provider}/poll
// ---------------------------------------------------------------------------

struct PollResult {
    ok: bool,
    data: Value,
}

fn poll_ok(data: Value) -> PollResult {
    PollResult { ok: true, data }
}

fn poll_err(error: &str, description: Option<&str>) -> PollResult {
    let mut data = Map::new();
    data.insert("error".into(), json!(error));
    if let Some(d) = description {
        data.insert("error_description".into(), json!(d));
    }
    PollResult {
        ok: false,
        data: Value::Object(data),
    }
}

/// Standard form device-token poll shared by github/grok-cli/muse/
/// nous/kimi (oracle pollToken bodies differ only in headers/fields).
async fn form_device_poll(
    token_url: &str,
    headers: &[(&str, &str)],
    pairs: &[(&str, &str)],
    pending_is_ok: bool,
) -> Result<PollResult, String> {
    let resp = post_form(token_url, headers, pairs).await?;
    let data = resp.json_or_invalid();
    let pending = matches!(
        str_field(&data, "error"),
        Some("authorization_pending") | Some("slow_down")
    );
    Ok(PollResult {
        ok: resp.ok() || (pending_is_ok && pending),
        data,
    })
}

/// Oracle pollToken per device provider. `extra` merges the
/// client-sent extraData over the server-stored device session.
async fn poll_token(
    provider: &str,
    device_code: &str,
    code_verifier: &str,
    extra: &Map<String, Value>,
) -> Result<PollResult, String> {
    let extra_str = |k: &str| {
        extra
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    match provider {
        "github" => {
            form_device_poll(
                "https://github.com/login/oauth/access_token",
                &[],
                &[
                    ("client_id", GITHUB_CLIENT_ID),
                    ("device_code", device_code),
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ],
                false,
            )
            .await
        }
        "grok-cli" => {
            form_device_poll(
                "https://auth.x.ai/oauth2/token",
                &[("User-Agent", GROK_CLI_UA)],
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("device_code", device_code),
                    ("client_id", XAI_CLIENT_ID),
                ],
                true,
            )
            .await
        }
        "muse" => {
            form_device_poll(
                "https://auth.meta.com/oidc/device/token/",
                &[("x-api-version", "1.0.0")],
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("device_code", device_code),
                    ("client_id", "1031625952748946"),
                ],
                true,
            )
            .await
        }
        "nous" => {
            form_device_poll(
                "https://portal.nousresearch.com/api/oauth/token",
                &[],
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", "hermes-cli"),
                    ("device_code", device_code),
                ],
                true,
            )
            .await
        }
        "kimi" => {
            let device_id = extra_str("_kimiDeviceId");
            let headers = kimi_headers(&device_id);
            let client_id = kimi_client_id();
            let resp = post_form(
                "https://auth.kimi.com/api/oauth/token",
                &header_refs(&headers),
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", &client_id),
                    ("device_code", device_code),
                ],
            )
            .await?;
            let mut data = resp.json().unwrap_or_else(|_| {
                json!({
                    "error": "invalid_response",
                    "error_description": "non-json token response"
                })
            });
            // Kimi returns 200 for pending states with an error field.
            if matches!(
                str_field(&data, "error"),
                Some("authorization_pending") | Some("slow_down")
            ) {
                return Ok(poll_ok(data));
            }
            let has_token = js_truthy(data.get("access_token"));
            if has_token && !device_id.is_empty() {
                if let Some(obj) = data.as_object_mut() {
                    obj.insert("_kimiDeviceId".into(), json!(device_id));
                }
            }
            Ok(PollResult {
                ok: resp.ok() || has_token || js_truthy(data.get("error")),
                data,
            })
        }
        "kilocode" => {
            let resp = get_json(
                &format!(
                    "https://api.kilo.ai/api/device-auth/codes/{}",
                    encode_uri_component(device_code)
                ),
                &[],
            )
            .await?;
            match resp.status {
                202 => return Ok(poll_err("authorization_pending", None)),
                403 => {
                    return Ok(poll_err(
                        "access_denied",
                        Some("Authorization denied by user"),
                    ));
                }
                410 => {
                    return Ok(poll_err(
                        "expired_token",
                        Some("Authorization code expired"),
                    ));
                }
                _ if !resp.ok() => {
                    return Ok(poll_err(
                        "poll_failed",
                        Some(&format!("Poll failed: {}", resp.status)),
                    ));
                }
                _ => {}
            }
            let data = resp.json()?;
            if str_field(&data, "status") == Some("approved") && js_truthy(data.get("token")) {
                let token = str_field(&data, "token").unwrap_or("");
                let auth = bearer(token);
                let mut org_id = Value::Null;
                if let Ok(profile) = get_json(
                    "https://api.kilo.ai/api/profile",
                    &[("Authorization", &auth)],
                )
                .await
                {
                    if profile.ok() {
                        if let Ok(p) = profile.json() {
                            org_id = p
                                .get("organizations")
                                .and_then(Value::as_array)
                                .and_then(|a| a.first())
                                .and_then(|o| o.get("id"))
                                .cloned()
                                .unwrap_or(Value::Null);
                        }
                    }
                }
                return Ok(poll_ok(json!({
                    "access_token": token,
                    "_userEmail": data.get("userEmail").cloned().unwrap_or(Value::Null),
                    "_orgId": org_id
                })));
            }
            Ok(poll_err("authorization_pending", None))
        }
        "codebuddy-cn" | "codebuddy-intl" => {
            let (token_url, domain, ua) = if provider == "codebuddy-cn" {
                (
                    "https://copilot.tencent.com/v2/plugin/auth/token",
                    "copilot.tencent.com",
                    "CLI/2.63.2 CodeBuddy/2.63.2",
                )
            } else {
                (
                    "https://www.codebuddy.ai/v2/plugin/auth/token",
                    "www.codebuddy.ai",
                    "IDE/2.63.2 CodeBuddy/2.63.2",
                )
            };
            let resp = get_json(
                &format!("{token_url}?state={}", encode_uri_component(device_code)),
                &[
                    ("User-Agent", ua),
                    ("X-Requested-With", "XMLHttpRequest"),
                    ("X-Domain", domain),
                    ("X-No-Authorization", "true"),
                    ("X-No-User-Id", "true"),
                    ("X-No-Enterprise-Id", "true"),
                    ("X-No-Department-Info", "true"),
                    ("X-Product", "SaaS"),
                ],
            )
            .await?;
            if !resp.ok() {
                return Ok(poll_err("request_failed", None));
            }
            let data = resp.json()?;
            let inner = data.get("data").cloned().unwrap_or(Value::Null);
            if data.get("code").and_then(Value::as_i64) == Some(0)
                && js_truthy(inner.get("accessToken"))
            {
                return Ok(poll_ok(json!({
                    "access_token": inner.get("accessToken").cloned().unwrap_or(Value::Null),
                    "refresh_token": inner.get("refreshToken").cloned().unwrap_or(Value::Null),
                    "token_type": inner.get("tokenType").filter(|v| js_truthy(Some(v))).cloned().unwrap_or_else(|| json!("Bearer")),
                    "expires_in": inner.get("expiresIn").cloned().unwrap_or(Value::Null)
                })));
            }
            if data.get("code").and_then(Value::as_i64) == Some(11217) {
                return Ok(poll_ok(json!({ "error": "authorization_pending" })));
            }
            Ok(poll_err(
                str_field(&data, "msg").unwrap_or("unknown_error"),
                None,
            ))
        }
        "kiro" => {
            let region = {
                let r = extra_str("_region");
                if r.is_empty() {
                    "us-east-1".to_string()
                } else {
                    r
                }
            };
            assert_valid_aws_region(&region)?;
            let resp = post_json(
                &format!("https://oidc.{region}.amazonaws.com/token"),
                &[],
                &json!({
                    "clientId": extra.get("_clientId").cloned().unwrap_or(Value::Null),
                    "clientSecret": extra.get("_clientSecret").cloned().unwrap_or(Value::Null),
                    "deviceCode": device_code,
                    "grantType": "urn:ietf:params:oauth:grant-type:device_code"
                }),
            )
            .await?;
            let data = resp.json_or_invalid();
            if js_truthy(data.get("accessToken")) {
                return Ok(poll_ok(json!({
                    "access_token": data.get("accessToken").cloned().unwrap_or(Value::Null),
                    "refresh_token": data.get("refreshToken").cloned().unwrap_or(Value::Null),
                    "expires_in": data.get("expiresIn").cloned().unwrap_or(Value::Null),
                    "profile_arn": data.get("profileArn").cloned().unwrap_or(Value::Null),
                    "_clientId": extra.get("_clientId").cloned().unwrap_or(Value::Null),
                    "_clientSecret": extra.get("_clientSecret").cloned().unwrap_or(Value::Null),
                    "_region": extra.get("_region").cloned().unwrap_or(Value::Null),
                    "_authMethod": extra.get("_authMethod").cloned().unwrap_or(Value::Null),
                    "_startUrl": extra.get("_startUrl").cloned().unwrap_or(Value::Null)
                })));
            }
            Ok(poll_err(
                str_field(&data, "error").unwrap_or("authorization_pending"),
                str_field(&data, "error_description").or_else(|| str_field(&data, "message")),
            ))
        }
        "qoder" | "qoder-cn" => {
            let nonce = if !device_code.is_empty() {
                device_code.to_string()
            } else {
                extra_str("_qoderNonce")
            };
            let verifier = if !code_verifier.is_empty() {
                code_verifier.to_string()
            } else {
                extra_str("_qoderVerifier")
            };
            if nonce.is_empty() || verifier.is_empty() {
                return Ok(poll_err("invalid_request", Some("Missing nonce/verifier")));
            }
            let (device_token_url, user_info_url) = if provider == "qoder" {
                (
                    "https://openapi.qoder.sh/api/v1/deviceToken/poll",
                    "https://openapi.qoder.sh/api/v1/userinfo",
                )
            } else {
                (
                    "https://openapi.qoder.com.cn/api/v1/deviceToken/poll",
                    "https://openapi.qoder.com.cn/api/v1/userinfo",
                )
            };
            let url = format!(
                "{device_token_url}?nonce={}&verifier={}&challenge_method=S256",
                encode_uri_component(&nonce),
                encode_uri_component(&verifier)
            );
            let resp = match http_request(
                "GET",
                &url,
                &[
                    ("Accept", "application/json"),
                    ("User-Agent", "Go-http-client/2.0"),
                ],
                None,
                15,
            )
            .await
            {
                Ok(r) => r,
                Err(e) => return Ok(poll_err("poll_failed", Some(&e))),
            };
            if resp.status == 202 || resp.status == 404 {
                return Ok(poll_err("authorization_pending", None));
            }
            if !resp.ok() {
                let message = resp
                    .json()
                    .ok()
                    .and_then(|b| str_field(&b, "message").map(str::to_string))
                    .map(|m| format!("Qoder device token poll failed: {m}"))
                    .unwrap_or_else(|| {
                        format!("Qoder device token poll failed: HTTP {}", resp.status)
                    });
                return Ok(poll_err("poll_failed", Some(&message)));
            }
            let body = match resp.json() {
                Ok(b) => b,
                Err(e) => {
                    return Ok(poll_err(
                        "poll_failed",
                        Some(&format!(
                            "Qoder device token poll: invalid JSON response ({e})"
                        )),
                    ));
                }
            };
            if !js_truthy(body.get("token")) {
                return Ok(poll_err(
                    "poll_failed",
                    Some("Qoder device token poll returned 200 but no token"),
                ));
            }
            let access_token = str_field(&body, "token").unwrap_or("").to_string();
            let expire_ms = qoder_parse_expiry(body.get("expires_at"), body.get("expires_in"));
            // Best-effort profile lookup.
            let auth = bearer(&access_token);
            let (mut name, mut email, mut org_id) = (String::new(), String::new(), String::new());
            if let Ok(resp) = http_request(
                "GET",
                user_info_url,
                &[
                    ("Authorization", &auth),
                    ("Accept", "application/json"),
                    ("User-Agent", "Go-http-client/2.0"),
                ],
                None,
                15,
            )
            .await
            {
                if resp.ok() {
                    if let Ok(info) = resp.json() {
                        name = str_field(&info, "name")
                            .filter(|s| !s.is_empty())
                            .or_else(|| str_field(&info, "username"))
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        email = str_field(&info, "email").unwrap_or("").trim().to_string();
                        org_id = str_field(&info, "organization_id")
                            .unwrap_or("")
                            .trim()
                            .to_string();
                    }
                }
            }
            let remaining = (expire_ms - now_ms()) / 1000;
            let expires_in = remaining.max(24 * 60 * 60);
            Ok(poll_ok(json!({
                "access_token": access_token,
                "refresh_token": body.get("refresh_token").filter(|v| js_truthy(Some(v))).cloned().unwrap_or_else(|| json!("")),
                "expires_in": expires_in,
                "_qoderUserId": body.get("user_id").filter(|v| js_truthy(Some(v))).cloned().unwrap_or_else(|| json!("")),
                "_qoderMachineId": extra_str("_qoderMachineId"),
                "_qoderName": name,
                "_qoderEmail": email,
                "_qoderOrganizationId": org_id
            })))
        }
        "glm" => glm_poll(device_code, extra).await,
        "minimax-code" | "minimax-code-global" => {
            if device_code.is_empty() {
                return Ok(poll_ok(json!({ "error": "authorization_pending" })));
            }
            let account = if provider == "minimax-code" {
                "https://account.minimax.cn"
            } else {
                "https://account.minimax.io"
            };
            let poll_by_user = extra.get("_minimaxPollByUser") == Some(&Value::Bool(true));
            let code_key = if poll_by_user {
                "user_code"
            } else {
                "device_code"
            };
            let resp = post_form(
                &format!("{account}/oauth2/token"),
                &[],
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    (code_key, device_code),
                    ("client_id", "mcode-public"),
                    ("code_verifier", code_verifier),
                ],
            )
            .await?;
            let body = resp.json().unwrap_or_else(
                |_| json!({ "error": format!("invalid_json_response (HTTP {})", resp.status) }),
            );
            if let Some(status) = str_field(&body, "status")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let error = match status {
                    "pending" => "authorization_pending".to_string(),
                    "slow_down" => "slow_down".to_string(),
                    "denied" | "access_denied" => "access_denied".to_string(),
                    "expired" | "expired_token" => "expired_token".to_string(),
                    other => format!("unexpected_status:{other}"),
                };
                return Ok(poll_ok(json!({ "error": error })));
            }
            if let Some(error) = str_field(&body, "error")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Ok(poll_ok(json!({
                    "error": error,
                    "error_description": str_field(&body, "error_description")
                })));
            }
            if str_field(&body, "access_token")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            {
                return Ok(poll_ok(json!({ "error": "no_access_token" })));
            }
            Ok(poll_ok(body))
        }
        _ => Err(format!(
            "Provider {provider} does not support device code flow"
        )),
    }
}

/// QoderService.parseExpiry: numeric ms-epoch, numeric string,
/// RFC3339, seconds-from-now, else now + 30 days.
fn qoder_parse_expiry(expires_at: Option<&Value>, expires_in: Option<&Value>) -> i64 {
    if let Some(n) = expires_at.and_then(Value::as_f64) {
        if n.is_finite() && n > 0.0 {
            return n as i64;
        }
    }
    if let Some(s) = expires_at.and_then(Value::as_str) {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            if trimmed.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(ms) = trimmed.parse::<i64>() {
                    if ms > 0 {
                        return ms;
                    }
                }
            }
            if let Some(ms) = parse_iso_ms(trimmed) {
                return ms;
            }
        }
    }
    if let Some(secs) = expires_in.and_then(Value::as_f64) {
        if secs.is_finite() && secs >= 0.0 {
            return now_ms() + (secs * 1000.0) as i64;
        }
    }
    now_ms() + 30 * 24 * 60 * 60 * 1000
}

/// GLM (ZCode) poll: pending/failed/ready, then derive the
/// coding-plan API key from the Z.AI OAuth token (oracle glm.js
/// resolveCodingPlanApiKey). Errors in key derivation throw in the
/// oracle pollToken, surfacing as a 500 from the route.
async fn glm_poll(device_code: &str, extra: &Map<String, Value>) -> Result<PollResult, String> {
    let poll_token = extra
        .get("_zcodePollToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    if poll_token.is_empty() {
        return Ok(poll_ok(json!({
            "error": "access_denied",
            "error_description": "Missing ZCode poll token — restart the login flow"
        })));
    }
    let auth = bearer(poll_token);
    let resp = get_json(
        &format!(
            "https://zcode.z.ai/api/v1/oauth/cli/poll/{}",
            encode_uri_component(device_code)
        ),
        &[("Authorization", &auth)],
    )
    .await?;
    if !resp.ok() {
        return Ok(poll_ok(json!({
            "error": "access_denied",
            "error_description": format!("ZCode poll failed (HTTP {})", resp.status)
        })));
    }
    let payload = resp.json()?;
    if !glm_success_code(payload.get("code")) {
        return Ok(poll_ok(json!({
            "error": "access_denied",
            "error_description": str_field(&payload, "msg").unwrap_or("ZCode poll failed")
        })));
    }
    let data = payload.get("data").cloned().unwrap_or(json!({}));
    match str_field(&data, "status") {
        Some("pending") => return Ok(poll_ok(json!({ "error": "authorization_pending" }))),
        Some("failed") => {
            return Ok(poll_ok(json!({
                "error": "access_denied",
                "error_description": "ZCode authorization failed or was cancelled"
            })));
        }
        Some("ready") => {}
        other => {
            return Ok(poll_ok(json!({
                "error": "authorization_pending",
                "error_description": format!("Unknown status: {}", other.unwrap_or("undefined"))
            })));
        }
    }
    let provider_data = data
        .get("zai")
        .filter(|v| js_truthy(Some(v)))
        .cloned()
        .or_else(|| {
            data.get("providerId")
                .and_then(Value::as_str)
                .and_then(|pid| data.get(pid).cloned())
        })
        .unwrap_or(json!({}));
    let zai_token = ["access_token", "accessToken"]
        .iter()
        .find_map(|k| str_field(&provider_data, k).filter(|s| !s.is_empty()))
        .or_else(|| str_field(&data, "accessToken").filter(|s| !s.is_empty()))
        .or_else(|| str_field(&data, "access_token").filter(|s| !s.is_empty()));
    let Some(zai_token) = zai_token else {
        return Ok(poll_ok(json!({
            "error": "access_denied",
            "error_description": "ZCode poll response missing access token"
        })));
    };
    let (plan_api_key, business_token) = glm_resolve_coding_plan_key(zai_token).await?;
    let refresh = ["refresh_token", "refreshToken"]
        .iter()
        .find_map(|k| str_field(&provider_data, k).filter(|s| !s.is_empty()))
        .or_else(|| str_field(&data, "refresh_token").filter(|s| !s.is_empty()))
        .or_else(|| str_field(&data, "refreshToken").filter(|s| !s.is_empty()))
        .unwrap_or("");
    Ok(poll_ok(json!({
        "access_token": plan_api_key,
        "_zcodeJwtToken": data.get("token").filter(|v| js_truthy(Some(v))).cloned().unwrap_or_else(|| json!("")),
        "_zaiBusinessToken": business_token,
        "_zaiRefreshToken": refresh,
        "_zcodeUser": data.get("user").filter(|v| js_truthy(Some(v))).cloned().unwrap_or_else(|| json!({}))
    })))
}

async fn glm_business_json(
    url: &str,
    method: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
    label: &str,
) -> Result<Value, String> {
    let resp = match (method, body) {
        ("POST", Some(b)) => post_json(url, headers, b).await?,
        _ => get_json(url, headers).await?,
    };
    if !resp.ok() {
        return Err(format!(
            "Z.ai {label} request failed (HTTP {}): {}",
            resp.status,
            resp.text.chars().take(200).collect::<String>()
        ));
    }
    let payload: Value = serde_json::from_str(&resp.text)
        .map_err(|_| format!("Z.ai {label} response is not valid JSON"))?;
    if !glm_success_code(payload.get("code")) || payload.get("success") == Some(&Value::Bool(false))
    {
        return Err(str_field(&payload, "msg")
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "Z.ai {label} returned business error {}",
                    payload
                        .get("code")
                        .map(js_string)
                        .unwrap_or_else(|| "undefined".into())
                )
            }));
    }
    Ok(payload
        .get("data")
        .cloned()
        .unwrap_or_else(|| payload.clone()))
}

async fn glm_resolve_coding_plan_key(zai_token: &str) -> Result<(String, String), String> {
    // Business login: POST {token} -> {data:{access_token}}.
    let login = glm_business_json(
        "https://api.z.ai/api/auth/z/login",
        "POST",
        &[],
        Some(&json!({ "token": zai_token })),
        "business login",
    )
    .await?;
    let business_token = str_field(&login, "access_token")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            str_field(&login, "accessToken")
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .ok_or("Z.ai business login response is missing access_token")?
        .to_string();
    let auth = bearer(&business_token);
    let headers: Vec<(&str, &str)> = vec![("Authorization", &auth)];
    let customer = glm_business_json(
        "https://api.z.ai/api/biz/customer/getCustomerInfo",
        "GET",
        &headers,
        None,
        "customer info",
    )
    .await?;
    let (org_id, project_id) = glm_pick_org_project(&customer)
        .ok_or("Unable to resolve Z.ai organization and project for the coding plan")?;
    let list_url =
        format!("https://api.z.ai/api/biz/v1/organization/{org_id}/projects/{project_id}/api_keys");
    let keys = glm_business_json(&list_url, "GET", &headers, None, "api keys").await?;
    let mut key_entry = keys.as_array().and_then(|arr| {
        arr.iter()
            .find(|item| str_field(item, "name") == Some("zcode-api-key"))
            .cloned()
    });
    if key_entry.is_none() {
        key_entry = Some(
            glm_business_json(
                &list_url,
                "POST",
                &headers,
                Some(&json!({ "name": "zcode-api-key" })),
                "api key create",
            )
            .await?,
        );
    }
    let key_entry = key_entry.unwrap_or(Value::Null);
    let api_key = str_field(&key_entry, "apiKey")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("Z.ai api_keys response is missing apiKey")?
        .to_string();
    let secret = glm_business_json(
        &format!("{list_url}/copy/{}", encode_uri_component(&api_key)),
        "GET",
        &headers,
        None,
        "api key copy",
    )
    .await?;
    let secret_key = str_field(&secret, "secretKey")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("Z.ai api key copy response is missing secretKey")?
        .to_string();
    Ok((format!("{api_key}.{secret_key}"), business_token))
}

fn glm_pick_org_project(customer: &Value) -> Option<(String, String)> {
    let orgs = customer.get("organizations")?.as_array()?;
    let is_default = |name: Option<&str>| {
        let n = name.unwrap_or("").trim().to_lowercase();
        n.contains("默认机构") || n.contains("默认项目") || n == "default"
    };
    let mut candidates: Vec<(&Value, Vec<&Value>)> = Vec::new();
    for org in orgs {
        let projects: Vec<&Value> = org
            .get("projects")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter(|p| {
                        p.get("projectType")
                            .map(|v| js_string(v).trim().to_string())
                            .unwrap_or_default()
                            != "2"
                    })
                    .collect()
            })
            .unwrap_or_default();
        if js_truthy(org.get("organizationId")) && !projects.is_empty() {
            candidates.push((org, projects));
        }
    }
    let (org, projects) = candidates
        .iter()
        .find(|(o, _)| is_default(str_field(o, "organizationName")))
        .or_else(|| candidates.first())?;
    let project = projects
        .iter()
        .find(|p| is_default(str_field(p, "projectName")))
        .or_else(|| projects.first())?;
    Some((
        js_string(org.get("organizationId")?),
        js_string(project.get("projectId")?),
    ))
}

/// Device-flow postExchange (oracle providers/index.js pollForToken):
/// runs after a successful poll; a throw becomes the fatal
/// `exchange_failed` result. Returns extra data for mapTokens.
async fn device_post_exchange(provider: &str, tokens: &Value) -> Result<Value, String> {
    let access = str_field(tokens, "access_token").unwrap_or("");
    match provider {
        "github" => {
            let auth = format!("token {access}");
            let headers: Vec<(&str, &str)> = vec![
                ("Authorization", &auth),
                ("X-GitHub-Api-Version", "2022-11-28"),
                ("User-Agent", "GitHubCopilotChat/0.26.7"),
            ];
            let copilot = match get_json(
                "https://api.github.com/copilot_internal/v2/token",
                &headers,
            )
            .await
            {
                Ok(r) if r.ok() => r.json().unwrap_or_else(|_| json!({})),
                _ => json!({}),
            };
            let user = match get_json("https://api.github.com/user", &headers).await {
                Ok(r) if r.ok() => r.json().unwrap_or_else(|_| json!({})),
                _ => json!({}),
            };
            Ok(json!({ "copilotToken": copilot, "userInfo": user }))
        }
        "grok-cli" => {
            let auth = bearer(access);
            let user = match get_json(
                "https://cli-chat-proxy.grok.com/v1/user",
                &[
                    ("Authorization", &auth),
                    ("User-Agent", GROK_CLI_UA),
                    ("x-xai-token-auth", "xai-grok-cli"),
                    ("x-grok-client-version", GROK_CLI_VERSION),
                ],
            )
            .await
            {
                Ok(r) if r.ok() => r.json().unwrap_or(Value::Null),
                _ => Value::Null,
            };
            Ok(json!({ "user": user }))
        }
        "muse" => {
            // Mint the subscription API key; retry transient 429/5xx
            // (the device code is one-shot).
            let auth = bearer(access);
            let mut attempt = 0;
            let resp = loop {
                let r = http_request(
                    "POST",
                    "https://api.meta.ai/muse-code/key",
                    &[
                        ("Accept", "application/json"),
                        ("Authorization", &auth),
                        ("Content-Type", "application/json"),
                        ("x-api-version", "1.0.0"),
                    ],
                    Some(json!({ "onboard": true }).to_string()),
                    30,
                )
                .await?;
                let transient = r.status == 429 || r.status >= 500;
                if !transient || attempt >= 2 {
                    break r;
                }
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(5000 * attempt)).await;
            };
            if !resp.ok() {
                let mut msg = format!(
                    "{} {}",
                    resp.status,
                    resp.text.chars().take(200).collect::<String>()
                );
                if let Ok(err) = resp.json() {
                    let title = str_field(&err, "title");
                    let detail = str_field(&err, "detail");
                    if title.is_some() || detail.is_some() {
                        msg = [title, detail]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join(": ");
                        if let Some(url) = str_field(&err, "action_url") {
                            msg += &format!(" — {url}");
                        }
                    }
                }
                return Err(format!("Muse Code key mint failed: {msg}"));
            }
            let payload = resp
                .json()
                .map_err(|_| "Muse Code key mint returned invalid JSON".to_string())?;
            if payload.get("is_subs_active") == Some(&Value::Bool(false)) {
                return Err(
                    "Muse Code subscription is inactive — activate it on muse.ai first".into(),
                );
            }
            let action_url = str_field(&payload, "action_url")
                .filter(|s| !s.is_empty())
                .or_else(|| str_field(&payload, "require_payment_action_url"));
            if !js_truthy(payload.get("api_key"))
                && (js_truthy(payload.get("require_payment")) || action_url.is_some())
            {
                return Err(match action_url {
                    Some(url) => format!("Muse Code subscription required: {url}"),
                    None => "Muse Code subscription required".into(),
                });
            }
            if !js_truthy(payload.get("api_key")) {
                return Err("Muse Code key response is missing api_key".into());
            }
            Ok(json!({ "key": payload }))
        }
        "nous" => {
            let auth = bearer(access);
            let minted = post_json(
                "https://portal.nousresearch.com/api/oauth/agent-key",
                &[("Authorization", &auth)],
                &json!({ "min_ttl_seconds": 7200 }),
            )
            .await;
            match minted {
                Ok(r) if r.ok() => {
                    let data = r.json().unwrap_or_else(|_| json!({}));
                    Ok(json!({
                        "agentKey": data.get("api_key").filter(|v| js_truthy(Some(v))).cloned().unwrap_or(Value::Null),
                        "agentKeyId": data.get("key_id").filter(|v| js_truthy(Some(v))).cloned().unwrap_or(Value::Null),
                        "agentKeyExpiresAt": data.get("expires_at").filter(|v| js_truthy(Some(v))).cloned().unwrap_or(Value::Null),
                        "agentKeyExpiresIn": data.get("expires_in").filter(|v| js_truthy(Some(v))).cloned().unwrap_or(Value::Null)
                    }))
                }
                _ => Ok(json!({ "agentKey": Value::Null })),
            }
        }
        _ => Ok(Value::Null),
    }
}

/// Oracle mapTokens for device providers.
fn device_map_tokens(provider: &str, tokens: &Value, extra: &Value) -> Map<String, Value> {
    match provider {
        "github" => {
            let copilot = extra.get("copilotToken").cloned().unwrap_or(json!({}));
            let user = extra.get("userInfo").cloned().unwrap_or(json!({}));
            let mut m = mapped_base(tokens);
            put(
                &mut m,
                "name",
                user.get("login")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .or_else(|| user.get("name").cloned()),
            );
            put(
                &mut m,
                "displayName",
                user.get("name")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .or_else(|| user.get("login").cloned()),
            );
            m.insert(
                "email".into(),
                user.get("email")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            let mut psd = Map::new();
            put(&mut psd, "copilotToken", copilot.get("token").cloned());
            put(
                &mut psd,
                "copilotTokenExpiresAt",
                copilot.get("expires_at").cloned(),
            );
            put(&mut psd, "githubUserId", user.get("id").cloned());
            put(&mut psd, "githubLogin", user.get("login").cloned());
            put(&mut psd, "githubName", user.get("name").cloned());
            put(&mut psd, "githubEmail", user.get("email").cloned());
            m.insert("providerSpecificData".into(), Value::Object(psd));
            m
        }
        "grok-cli" => {
            let user = extra.get("user").cloned().unwrap_or(Value::Null);
            let email = xai_id_token_email(str_field(tokens, "id_token"))
                .filter(|v| js_truthy(Some(v)))
                .or_else(|| email_from_jwt(str_field(tokens, "access_token")))
                .or_else(|| user.get("email").filter(|v| js_truthy(Some(v))).cloned());
            let user_id = user
                .get("userId")
                .filter(|v| js_truthy(Some(v)))
                .cloned()
                .or_else(|| user.get("principalId").cloned())
                .unwrap_or(Value::Null);
            let display_name = [str_field(&user, "firstName"), str_field(&user, "lastName")]
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let mut m = Map::new();
            put(&mut m, "accessToken", tokens.get("access_token").cloned());
            m.insert(
                "refreshToken".into(),
                tokens
                    .get("refresh_token")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            put(&mut m, "expiresIn", tokens.get("expires_in").cloned());
            m.insert(
                "expiresAt".into(),
                match tokens.get("expires_in").and_then(Value::as_f64) {
                    Some(secs) if secs != 0.0 => {
                        json!(format_iso_from_ms(now_ms() + (secs * 1000.0) as i64))
                    }
                    _ => Value::Null,
                },
            );
            put(&mut m, "scope", tokens.get("scope").cloned());
            if js_truthy(email.as_ref()) {
                put(&mut m, "email", email.clone());
            }
            if !display_name.trim().is_empty() {
                m.insert("displayName".into(), json!(display_name.trim()));
            }
            m.insert(
                "providerSpecificData".into(),
                json!({
                    "authMethod": "device_code",
                    "idToken": tokens.get("id_token").filter(|v| js_truthy(Some(v))).cloned().unwrap_or(Value::Null),
                    "email": email.unwrap_or(Value::Null),
                    "userId": user_id,
                    "hasGrokCodeAccess": user.get("hasGrokCodeAccess").cloned().unwrap_or(Value::Null),
                    "subscriptionTier": user.get("subscriptionTier").cloned().unwrap_or(Value::Null)
                }),
            );
            m
        }
        "muse" => {
            let payload = extra.get("key").cloned().unwrap_or(json!({}));
            let mut m = Map::new();
            put(&mut m, "accessToken", payload.get("api_key").cloned());
            m.insert("refreshToken".into(), Value::Null);
            m.insert("expiresIn".into(), Value::Null);
            if let Some(email) = str_field(&payload, "user_email")
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
            {
                m.insert("email".into(), json!(email));
            }
            m.insert(
                "providerSpecificData".into(),
                json!({
                    "authMethod": "device_code",
                    "oauthAccessToken": tokens.get("access_token").cloned().unwrap_or(Value::Null),
                    "subscriptionTier": payload.get("subs_tier_name").filter(|v| js_truthy(Some(v))).cloned().unwrap_or(Value::Null)
                }),
            );
            m
        }
        "nous" => {
            let mut m = mapped_base(tokens);
            put(&mut m, "scope", tokens.get("scope").cloned());
            put(&mut m, "apiKey", extra.get("agentKey").cloned());
            let mut psd = Map::new();
            psd.insert(
                "inferenceBaseUrl".into(),
                json!("https://inference-api.nousresearch.com/v1"),
            );
            if js_truthy(extra.get("agentKeyId")) {
                put(&mut psd, "agentKeyId", extra.get("agentKeyId").cloned());
            }
            if js_truthy(extra.get("agentKeyExpiresAt")) {
                put(
                    &mut psd,
                    "agentKeyExpiresAt",
                    extra.get("agentKeyExpiresAt").cloned(),
                );
            }
            m.insert("providerSpecificData".into(), Value::Object(psd));
            m
        }
        "kimi" => {
            let mut m = mapped_base(tokens);
            let mut psd = Map::new();
            psd.insert("authMethod".into(), json!("device_code"));
            if js_truthy(tokens.get("_kimiDeviceId")) {
                put(&mut psd, "deviceId", tokens.get("_kimiDeviceId").cloned());
            }
            m.insert("providerSpecificData".into(), Value::Object(psd));
            m
        }
        "kilocode" => {
            let mut m = Map::new();
            put(&mut m, "accessToken", tokens.get("access_token").cloned());
            m.insert("refreshToken".into(), Value::Null);
            m.insert("expiresIn".into(), Value::Null);
            put(&mut m, "email", tokens.get("_userEmail").cloned());
            if js_truthy(tokens.get("_orgId")) {
                m.insert(
                    "providerSpecificData".into(),
                    json!({ "orgId": tokens.get("_orgId").cloned().unwrap_or(Value::Null) }),
                );
            }
            m
        }
        "codebuddy-cn" | "codebuddy-intl" => {
            let mut m = Map::new();
            put(&mut m, "accessToken", tokens.get("access_token").cloned());
            put(&mut m, "refreshToken", tokens.get("refresh_token").cloned());
            m.insert(
                "expiresIn".into(),
                tokens
                    .get("expires_in")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| json!(86400)),
            );
            m.insert("providerSpecificData".into(), json!({}));
            m
        }
        "kiro" => {
            let mut m = mapped_base(tokens);
            m.insert(
                "email".into(),
                email_from_jwt(str_field(tokens, "access_token")).unwrap_or(Value::Null),
            );
            let mut psd = Map::new();
            psd.insert(
                "profileArn".into(),
                tokens
                    .get("profile_arn")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            put(&mut psd, "clientId", tokens.get("_clientId").cloned());
            put(
                &mut psd,
                "clientSecret",
                tokens.get("_clientSecret").cloned(),
            );
            psd.insert(
                "region".into(),
                tokens
                    .get("_region")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| json!("us-east-1")),
            );
            psd.insert(
                "authMethod".into(),
                tokens
                    .get("_authMethod")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| json!("builder-id")),
            );
            psd.insert(
                "startUrl".into(),
                tokens
                    .get("_startUrl")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or_else(|| json!("https://view.awsapps.com/start")),
            );
            m.insert("providerSpecificData".into(), Value::Object(psd));
            m
        }
        "qoder" | "qoder-cn" => {
            let raw_email = str_field(tokens, "_qoderEmail").unwrap_or("").trim();
            let display_name = str_field(tokens, "_qoderName").unwrap_or("").trim();
            let user_id = str_field(tokens, "_qoderUserId").unwrap_or("");
            let email = if !raw_email.is_empty() {
                json!(raw_email)
            } else if !user_id.is_empty() {
                json!(format!("qoder-user-{user_id}"))
            } else {
                Value::Null
            };
            let mut m = Map::new();
            put(&mut m, "accessToken", tokens.get("access_token").cloned());
            m.insert(
                "refreshToken".into(),
                tokens
                    .get("refresh_token")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            put(&mut m, "expiresIn", tokens.get("expires_in").cloned());
            m.insert("email".into(), email);
            m.insert(
                "displayName".into(),
                if display_name.is_empty() {
                    Value::Null
                } else {
                    json!(display_name)
                },
            );
            m.insert(
                "providerSpecificData".into(),
                json!({
                    "authMethod": "device",
                    "userId": user_id,
                    "machineId": str_field(tokens, "_qoderMachineId").unwrap_or(""),
                    "organizationId": str_field(tokens, "_qoderOrganizationId").unwrap_or("")
                }),
            );
            m
        }
        "glm" => {
            let user = tokens.get("_zcodeUser").cloned().unwrap_or(json!({}));
            let display_name = str_field(&user, "name")
                .filter(|s| !s.is_empty())
                .or_else(|| str_field(&user, "email"));
            let mut m = Map::new();
            put(&mut m, "accessToken", tokens.get("access_token").cloned());
            m.insert("refreshToken".into(), Value::Null);
            m.insert(
                "email".into(),
                user.get("email")
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            if let Some(name) = display_name {
                m.insert("displayName".into(), json!(name));
            }
            let mut psd = Map::new();
            psd.insert("authMethod".into(), json!("cli_poll"));
            if js_truthy(user.get("name")) {
                put(&mut psd, "username", user.get("name").cloned());
            }
            if js_truthy(user.get("user_id")) {
                put(&mut psd, "userId", user.get("user_id").cloned());
            }
            if js_truthy(tokens.get("_zcodeJwtToken")) {
                put(
                    &mut psd,
                    "zcodeJwtToken",
                    tokens.get("_zcodeJwtToken").cloned(),
                );
            }
            if js_truthy(tokens.get("_zaiBusinessToken")) {
                put(
                    &mut psd,
                    "zaiBusinessToken",
                    tokens.get("_zaiBusinessToken").cloned(),
                );
            }
            if js_truthy(tokens.get("_zaiRefreshToken")) {
                put(
                    &mut psd,
                    "zaiRefreshToken",
                    tokens.get("_zaiRefreshToken").cloned(),
                );
            }
            m.insert("providerSpecificData".into(), Value::Object(psd));
            m
        }
        "minimax-code" | "minimax-code-global" => {
            let mut m = Map::new();
            put(
                &mut m,
                "accessToken",
                str_field(tokens, "access_token")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| json!(s)),
            );
            m.insert(
                "refreshToken".into(),
                str_field(tokens, "refresh_token")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| json!(s))
                    .unwrap_or_else(|| json!("")),
            );
            m.insert(
                "expiresIn".into(),
                tokens
                    .get("expires_in")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .map(|v| json!(v as i64))
                    .unwrap_or_else(|| json!(3600)),
            );
            m
        }
        _ => mapped_base(tokens),
    }
}

/// Kiro profileArn backfill (oracle pollForToken + fetchKiroProfileArn).
async fn fetch_kiro_profile_arn(access_token: &str) -> Option<String> {
    let auth = bearer(access_token);
    let resp = post_json(
        "https://codewhisperer.us-east-1.amazonaws.com/ListAvailableProfiles",
        &[("Authorization", &auth)],
        &json!({ "maxResults": 10 }),
    )
    .await
    .ok()?;
    if !resp.ok() {
        return None;
    }
    let data = resp.json().ok()?;
    data.get("profiles")?.as_array()?.iter().find_map(|p| {
        str_field(p, "arn")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

/// POST /api/oauth/{provider}/poll — oracle route.js POST `poll` +
/// pollForToken: pending/slow_down stay 200 `{success:false,...}`,
/// success saves the connection, postExchange failure is fatal.
pub async fn provider_poll(
    State(state): State<AppState>,
    AxPath(provider): AxPath<String>,
    body: axum::body::Bytes,
) -> Response {
    let body_map = match parse_post_body(&body) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let device_code = body_str(&body_map, "deviceCode");
    if device_code.is_empty() {
        return bad_request("Missing device code");
    }
    let Some((canonical, flow)) = provider_flow(&provider) else {
        // Unknown provider is a client validation error (400), not a
        // 500: same class as the xai manual-code validation fixed in
        // round 14. (The oracle's getProvider throw -> 500 is not
        // preserved here.)
        return bad_request(format!("Unknown provider: {provider}"));
    };
    if flow != Flow::DeviceCode {
        // Oracle pollForToken throws -> 500.
        return server_error(format!(
            "Provider {provider} does not support device code flow"
        ));
    }
    // Server-stored device session: replay/expiry guard + extra
    // data the modal does not forward. Absent session (restart, or
    // device code minted elsewhere) falls back to the request body,
    // like the stateless oracle.
    let session = device_sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&device_code)
        .cloned();
    let mut extra = Map::new();
    let mut session_verifier = String::new();
    if let Some(session) = &session {
        if session.provider != canonical {
            return ok_json(json!({
                "success": false,
                "error": "access_denied",
                "errorDescription": "Device code provider mismatch",
                "pending": false
            }));
        }
        if session.used {
            return ok_json(json!({
                "success": false,
                "error": "expired_token",
                "errorDescription": "Device code already used; restart the login flow",
                "pending": false
            }));
        }
        if session.expires_at_ms <= now_ms() {
            device_sessions()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&device_code);
            return ok_json(json!({
                "success": false,
                "error": "expired_token",
                "errorDescription": "Device code expired; restart the login flow",
                "pending": false
            }));
        }
        extra = session.extra.clone();
        session_verifier = session.code_verifier.clone();
    }
    if let Some(client_extra) = body_map.get("extraData").and_then(Value::as_object) {
        for (k, v) in client_extra {
            if !v.is_null() {
                extra.insert(k.clone(), v.clone());
            }
        }
    }
    let mut code_verifier = body_str(&body_map, "codeVerifier");
    if code_verifier.is_empty() {
        code_verifier = session_verifier;
    }
    // Oracle route: no-PKCE providers poll without a verifier;
    // qoder and the remaining PKCE providers require one.
    let no_pkce = matches!(
        canonical,
        "github"
            | "kimi"
            | "kilocode"
            | "codebuddy-cn"
            | "codebuddy-intl"
            | "glm"
            | "nous"
            | "kiro"
            | "grok-cli"
            | "muse"
    );
    if !no_pkce && code_verifier.is_empty() {
        return bad_request("Missing code verifier");
    }

    let result = match poll_token(canonical, &device_code, &code_verifier, &extra).await {
        Ok(r) => r,
        Err(e) => return server_error(e),
    };

    if result.ok && js_truthy(result.data.get("access_token")) {
        let extra_data = match device_post_exchange(canonical, &result.data).await {
            Ok(v) => v,
            Err(e) => {
                // One-shot device code: re-polling cannot recover.
                mark_device_used(&device_code);
                return ok_json(json!({
                    "success": false,
                    "error": "exchange_failed",
                    "errorDescription": e,
                    "pending": false,
                    "fatal": true
                }));
            }
        };
        let mut mapped = device_map_tokens(canonical, &result.data, &extra_data);
        if canonical == "kiro"
            && !js_truthy(
                mapped
                    .get("providerSpecificData")
                    .and_then(|p| p.get("profileArn")),
            )
        {
            if let Some(arn) =
                fetch_kiro_profile_arn(str_field(&result.data, "access_token").unwrap_or("")).await
            {
                if let Some(psd) = mapped
                    .get_mut("providerSpecificData")
                    .and_then(Value::as_object_mut)
                {
                    psd.insert("profileArn".into(), json!(arn));
                }
            }
        }
        mark_device_used(&device_code);
        // Legacy kimi-coding OAuth saves as kimi (canonical already).
        return save_connection(&state, canonical, "oauth", mapped, false);
    }

    // Pending or error: never create a connection.
    let (error, description, pending_flag) = if result.ok {
        let error = str_field(&result.data, "error").unwrap_or("no_access_token");
        let pending = matches!(error, "authorization_pending" | "slow_down");
        (
            error.to_string(),
            str_field(&result.data, "error_description")
                .or_else(|| str_field(&result.data, "message"))
                .map(str::to_string)
                .or_else(|| {
                    if pending {
                        None
                    } else {
                        Some("No access token received".to_string())
                    }
                }),
            // Oracle pollForToken: pending only for authorization_pending
            // in the ok-branch; the route re-derives isPending below.
            error == "authorization_pending",
        )
    } else {
        (
            str_field(&result.data, "error")
                .unwrap_or("unknown_error")
                .to_string(),
            str_field(&result.data, "error_description").map(str::to_string),
            false,
        )
    };
    let is_pending = pending_flag || error == "authorization_pending" || error == "slow_down";
    let mut out = Map::new();
    out.insert("success".into(), json!(false));
    out.insert("error".into(), json!(error));
    out.insert(
        "errorDescription".into(),
        description.map(Value::String).unwrap_or(Value::Null),
    );
    out.insert("pending".into(), json!(is_pending));
    ok_json(Value::Object(out))
}

fn mark_device_used(device_code: &str) {
    if let Some(session) = device_sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_mut(device_code)
    {
        session.used = true;
    }
}

// ---------------------------------------------------------------------------
// Tests: mocked upstreams on loopback via OPENPROXY_OAUTH_UPSTREAM_BASE.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use std::collections::VecDeque;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn body_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn test_state() -> AppState {
        AppState {
            data_dir: None,
            store: Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap()),
        }
    }

    fn query(pairs: &[(&str, &str)]) -> Query<Map<String, Value>> {
        let mut m = Map::new();
        for (k, v) in pairs {
            m.insert(k.to_string(), json!(v));
        }
        Query(m)
    }

    #[derive(Clone, Debug)]
    #[allow(dead_code)]
    struct Recorded {
        method: String,
        path: String,
        headers: String,
        body: String,
    }

    struct Mock {
        base: String,
        requests: Arc<Mutex<Vec<Recorded>>>,
    }

    /// Loopback mock upstream. Routes match by path substring;
    /// each route's responses are consumed in order (last repeats).
    async fn mock_upstream(routes: Vec<(&str, Vec<(u16, String)>)>) -> Mock {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests: Arc<Mutex<Vec<Recorded>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        type MockRoutes = Arc<Vec<(String, Mutex<VecDeque<(u16, String)>>)>>;
        let routes: MockRoutes = Arc::new(
            routes
                .into_iter()
                .map(|(p, rs)| (p.to_string(), Mutex::new(rs.into_iter().collect())))
                .collect(),
        );
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let recorded = recorded.clone();
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut buf: Vec<u8> = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let header_end = loop {
                        match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => {
                                buf.extend_from_slice(&chunk[..n]);
                                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                    break pos + 4;
                                }
                            }
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                    let content_length: usize = head
                        .lines()
                        .find_map(|l| {
                            l.to_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse().ok())
                        })
                        .unwrap_or(0);
                    while buf.len() < header_end + content_length {
                        match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let body = String::from_utf8_lossy(&buf[header_end..]).into_owned();
                    let mut parts = head.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    recorded.lock().unwrap().push(Recorded {
                        method,
                        path: path.clone(),
                        headers: head.to_lowercase(),
                        body,
                    });
                    let (status, payload) = routes
                        .iter()
                        .find(|(p, _)| path.contains(p.as_str()))
                        .map(|(_, rs)| {
                            let mut q = rs.lock().unwrap();
                            if q.len() > 1 {
                                q.pop_front().unwrap()
                            } else {
                                q.front().cloned().unwrap_or((200, "{}".into()))
                            }
                        })
                        .unwrap_or((404, "{\"error\":\"no mock route\"}".into()));
                    let reason = if status < 300 { "OK" } else { "Error" };
                    let response = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        Mock {
            base: format!("http://127.0.0.1:{port}"),
            requests,
        }
    }

    /// Serialize tests that set the upstream-base env seam.
    async fn env_lock() -> tokio::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
            .lock()
            .await
    }

    fn set_upstream(mock: &Mock) {
        std::env::set_var("OPENPROXY_OAUTH_UPSTREAM_BASE", &mock.base);
    }

    fn clear_upstream() {
        std::env::remove_var("OPENPROXY_OAUTH_UPSTREAM_BASE");
    }

    #[test]
    fn pkce_s256_rfc7636_vector() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn js_encoding_vectors() {
        // URLSearchParams: space -> +, ~ -> %7E, * kept.
        assert_eq!(
            form_encode(&[("scope", "a b"), ("x", "~*")]),
            "scope=a+b&x=%7E*"
        );
        // encodeURIComponent: ~ and ' kept, space -> %20.
        assert_eq!(encode_uri_component("a b~'"), "a%20b~'");
        assert_eq!(parse_iso_ms("2026-06-16T07:15:04Z"), Some(1781594104000));
        assert_eq!(
            parse_iso_ms("2026-06-16T09:15:04+02:00"),
            Some(1781594104000)
        );
    }

    #[test]
    fn registry_covers_all_oracle_providers() {
        // providers/index.js PROVIDERS (28) + aliases.
        let expected = [
            "claude",
            "codex",
            "xai",
            "grok-cli",
            "muse",
            "gemini-cli",
            "antigravity",
            "iflow",
            "qoder",
            "qoder-cn",
            "github",
            "kiro",
            "cursor",
            "kimi",
            "kilocode",
            "cline",
            "clinepass",
            "gitlab",
            "codebuddy-cn",
            "codebuddy-intl",
            "kimchi",
            "trae",
            "windsurf",
            "zed",
            "glm",
            "minimax-code",
            "minimax-code-global",
            "nous",
        ];
        assert_eq!(expected.len(), 28);
        for id in expected {
            assert!(provider_flow(id).is_some(), "missing {id}");
        }
        assert_eq!(provider_flow("kimi-coding").unwrap().0, "kimi");
        assert!(provider_flow("nope").is_none());
        let device: Vec<&str> = expected
            .iter()
            .copied()
            .filter(|id| provider_flow(id).unwrap().1 == Flow::DeviceCode)
            .collect();
        assert_eq!(device.len(), 14, "{device:?}");
    }

    #[tokio::test]
    async fn authorize_shapes_and_errors() {
        let (status, body) = body_json(
            provider_authorize(
                AxPath("claude".into()),
                query(&[("redirect_uri", "http://localhost:9999/callback")]),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["flowType"], "authorization_code_pkce");
        assert_eq!(body["callbackPath"], "/callback");
        let url = body["authUrl"].as_str().unwrap();
        assert!(
            url.starts_with("https://claude.ai/oauth/authorize?code=true&"),
            "{url}"
        );
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains(&format!("state={}", body["state"].as_str().unwrap())));
        assert_eq!(
            pkce_challenge(body["codeVerifier"].as_str().unwrap()),
            body["codeChallenge"].as_str().unwrap()
        );

        // Device providers: authUrl null, still mint state/verifier.
        let (status, body) =
            body_json(provider_authorize(AxPath("github".into()), query(&[])).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["authUrl"], Value::Null);
        assert_eq!(body["flowType"], "device_code");
        assert_eq!(body["redirectUri"], "http://localhost:8080/callback");

        // GitLab meta threads into the authorize URL.
        let (_, body) = body_json(
            provider_authorize(
                AxPath("gitlab".into()),
                query(&[
                    ("redirect_uri", "http://localhost:1/callback"),
                    ("baseUrl", "https://gitlab.example.com"),
                    ("clientId", "my-app"),
                ]),
            )
            .await,
        )
        .await;
        let url = body["authUrl"].as_str().unwrap();
        assert!(
            url.starts_with("https://gitlab.example.com/oauth/authorize?client_id=my-app&"),
            "{url}"
        );

        // Codex fixed port + callback path; xai verifier is 96 bytes.
        let _guard = env_lock().await;
        std::env::set_var("OPENPROXY_OAUTH_UPSTREAM_BASE", "http://127.0.0.1:1");
        let (_, body) =
            body_json(provider_authorize(AxPath("codex".into()), query(&[])).await).await;
        assert_eq!(body["fixedPort"], 1455);
        assert_eq!(body["callbackPath"], "/auth/callback");
        let (_, body) = body_json(provider_authorize(AxPath("xai".into()), query(&[])).await).await;
        assert_eq!(body["fixedPort"], 56121);
        assert_eq!(body["codeVerifier"].as_str().unwrap().len(), 128);
        assert!(body["authUrl"].as_str().unwrap().contains("plan=generic"));
        clear_upstream();
        drop(_guard);

        // Unknown provider: oracle 500. Cursor: precise 501.
        let (status, body) =
            body_json(provider_authorize(AxPath("nope".into()), query(&[])).await).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["error"], "Unknown provider: nope");
        let (status, body) =
            body_json(provider_authorize(AxPath("cursor".into()), query(&[])).await).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert!(body["error"].as_str().unwrap().contains("cursor/import"));
    }

    #[tokio::test]
    async fn claude_exchange_saves_and_rejects_replay() {
        let _guard = env_lock().await;
        let mock = mock_upstream(vec![(
            "/api.anthropic.com/v1/oauth/token",
            vec![(
                200,
                json!({
                    "access_token": "at-claude",
                    "refresh_token": "rt-claude",
                    "expires_in": 3600,
                    "scope": "user:inference"
                })
                .to_string(),
            )],
        )])
        .await;
        set_upstream(&mock);
        let state = test_state();
        let (_, auth) = body_json(
            provider_authorize(
                AxPath("claude".into()),
                query(&[("redirect_uri", "http://localhost:9999/callback")]),
            )
            .await,
        )
        .await;
        let exchange_body = json!({
            "code": format!("the-code#{}", auth["state"].as_str().unwrap()),
            "redirectUri": "http://localhost:9999/callback",
            "codeVerifier": auth["codeVerifier"],
            "state": auth["state"]
        });
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("claude".into()),
                axum::body::Bytes::from(exchange_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);
        assert_eq!(body["connection"]["provider"], "claude");
        // Upstream saw the oracle JSON body (code split at #).
        let reqs = mock.requests.lock().unwrap().clone();
        assert_eq!(reqs.len(), 1);
        let sent: Value = serde_json::from_str(&reqs[0].body).unwrap();
        assert_eq!(sent["code"], "the-code");
        assert_eq!(sent["grant_type"], "authorization_code");
        assert_eq!(sent["code_verifier"], auth["codeVerifier"]);
        // Connection persisted with tokens + derived expiry.
        let conns = state
            .store
            .get_provider_connections(Some("claude"), None)
            .unwrap();
        assert_eq!(conns.len(), 1);
        assert_eq!(conns[0]["accessToken"], "at-claude");
        assert_eq!(conns[0]["refreshToken"], "rt-claude");
        assert!(conns[0]["expiresAt"].as_str().is_some());

        // Replay of the same state is rejected before upstream.
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("claude".into()),
                axum::body::Bytes::from(exchange_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("state"));
        assert_eq!(mock.requests.lock().unwrap().len(), 1);

        // Unknown state and verifier mismatch are rejected too.
        let mut bad = exchange_body.clone();
        bad["state"] = json!("forged-state");
        let (status, _) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("claude".into()),
                axum::body::Bytes::from(bad.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, auth2) =
            body_json(provider_authorize(AxPath("claude".into()), query(&[])).await).await;
        let mut bad2 = exchange_body.clone();
        bad2["state"] = auth2["state"].clone();
        bad2["codeVerifier"] = json!("wrong-verifier");
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("claude".into()),
                axum::body::Bytes::from(bad2.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("verifier"));

        // Expired session.
        store_auth_session(
            "expired-state",
            AuthSession {
                provider: "claude".into(),
                code_verifier: "v".into(),
                redirect_uri: "http://localhost/callback".into(),
                meta: Map::new(),
                expires_at_ms: now_ms() - 1,
            },
        );
        let mut bad3 = exchange_body.clone();
        bad3["state"] = json!("expired-state");
        let (status, body) = body_json(
            provider_exchange(
                State(state),
                AxPath("claude".into()),
                axum::body::Bytes::from(bad3.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("expired"));
        clear_upstream();
    }

    #[tokio::test]
    async fn exchange_validation_and_jwt_branch() {
        let state = test_state();
        // Invalid body / missing fields / unknown / device provider.
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("claude".into()),
                axum::body::Bytes::from("not json"),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Invalid or empty request body");
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("claude".into()),
                axum::body::Bytes::from("{}"),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Missing required fields");
        let full = json!({"code":"c","redirectUri":"http://x/cb","codeVerifier":"v"});
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("nope".into()),
                axum::body::Bytes::from(full.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["error"], "Unknown provider: nope");
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("github".into()),
                axum::body::Bytes::from(full.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
        assert!(body["error"].as_str().unwrap().contains("device-code"));

        // Raw JWT as code -> access_token connection with claims.
        let payload = b64url(
            json!({
                "email": "dev@example.com",
                "account_id": "acct-1",
                "plan_type": "pro"
            })
            .to_string()
            .as_bytes(),
        );
        let jwt = format!("eyJhbGciOiJub25lIn0.{payload}.sig");
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("codex".into()),
                axum::body::Bytes::from(json!({ "code": jwt }).to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["connection"]["email"], "dev@example.com");
        let conns = state
            .store
            .get_provider_connections(Some("codex"), None)
            .unwrap();
        assert_eq!(conns[0]["authType"], "access_token");
        assert_eq!(
            conns[0]["providerSpecificData"]["chatgptAccountId"],
            "acct-1"
        );
    }

    #[tokio::test]
    async fn gemini_and_iflow_and_gitlab_exchange() {
        let _guard = env_lock().await;
        let mock = mock_upstream(vec![
            (
                "/oauth2.googleapis.com/token",
                vec![(
                    200,
                    json!({"access_token":"at-g","refresh_token":"rt-g","expires_in":3599,"scope":"s"})
                        .to_string(),
                )],
            ),
            (
                "/www.googleapis.com/oauth2/v1/userinfo",
                vec![(200, json!({"email":"g@example.com"}).to_string())],
            ),
            (
                "loadCodeAssist",
                vec![(
                    200,
                    json!({"cloudaicompanionProject":{"id":"proj-1"}}).to_string(),
                )],
            ),
            (
                "/iflow.cn/oauth/token",
                vec![(
                    200,
                    json!({"access_token":"at-i","refresh_token":"rt-i","expires_in":7200})
                        .to_string(),
                )],
            ),
            (
                "getUserInfo",
                vec![(
                    200,
                    json!({"success":true,"data":{"apiKey":"iflow-key","email":"i@example.com","nickname":"Ivy"}})
                        .to_string(),
                )],
            ),
        ])
        .await;
        set_upstream(&mock);
        let state = test_state();
        for provider in ["gemini-cli", "iflow"] {
            let (_, auth) = body_json(
                provider_authorize(
                    AxPath(provider.into()),
                    query(&[("redirect_uri", "http://localhost:2/callback")]),
                )
                .await,
            )
            .await;
            let (status, body) = body_json(
                provider_exchange(
                    State(state.clone()),
                    AxPath(provider.into()),
                    axum::body::Bytes::from(
                        json!({
                            "code": "code-1",
                            "redirectUri": "http://localhost:2/callback",
                            "codeVerifier": auth["codeVerifier"],
                            "state": auth["state"]
                        })
                        .to_string(),
                    ),
                )
                .await,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{provider}: {body}");
        }
        let gemini = state
            .store
            .get_provider_connections(Some("gemini-cli"), None)
            .unwrap();
        assert_eq!(gemini[0]["email"], "g@example.com");
        assert_eq!(gemini[0]["projectId"], "proj-1");
        let iflow = state
            .store
            .get_provider_connections(Some("iflow"), None)
            .unwrap();
        assert_eq!(iflow[0]["apiKey"], "iflow-key");
        assert_eq!(iflow[0]["displayName"], "Ivy");
        // iFlow token request carried Basic auth.
        let reqs = mock.requests.lock().unwrap().clone();
        let iflow_req = reqs
            .iter()
            .find(|r| r.path.contains("/iflow.cn/oauth/token"))
            .unwrap();
        assert!(
            iflow_req.headers.contains("authorization: basic "),
            "{}",
            iflow_req.headers
        );

        // GitLab with a self-hosted baseUrl (loopback mock directly).
        let gitlab_mock = mock_upstream(vec![
            (
                "/oauth/token",
                vec![(
                    200,
                    json!({"access_token":"at-gl","refresh_token":"rt-gl","expires_in":7200,"scope":"api"})
                        .to_string(),
                )],
            ),
            (
                "/api/v4/user",
                vec![(
                    200,
                    json!({"username":"dev","email":"dev@gl.example","name":"Dev"})
                        .to_string(),
                )],
            ),
        ])
        .await;
        let (_, auth) = body_json(
            provider_authorize(
                AxPath("gitlab".into()),
                query(&[
                    ("redirect_uri", "http://localhost:2/callback"),
                    ("baseUrl", &gitlab_mock.base),
                    ("clientId", "app-id"),
                ]),
            )
            .await,
        )
        .await;
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("gitlab".into()),
                axum::body::Bytes::from(
                    json!({
                        "code": "gl-code",
                        "redirectUri": "http://localhost:2/callback",
                        "codeVerifier": auth["codeVerifier"],
                        "state": auth["state"],
                        "meta": {"baseUrl": gitlab_mock.base, "clientId": "app-id", "clientSecret": "shh"}
                    })
                    .to_string(),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let conns = state
            .store
            .get_provider_connections(Some("gitlab"), None)
            .unwrap();
        assert_eq!(conns[0]["providerSpecificData"]["username"], "dev");
        assert_eq!(conns[0]["providerSpecificData"]["authKind"], "oauth");
        clear_upstream();
    }

    #[tokio::test]
    async fn cline_kimchi_trae_windsurf_exchange() {
        let _guard = env_lock().await;
        let mock = mock_upstream(vec![
            (
                "supported-providers",
                vec![(200, json!({"providers":[]}).to_string())],
            ),
            (
                "/app.kimchi.dev/api/v1/me",
                vec![(
                    200,
                    json!({"id":42,"username":"kim","email":"kim@example.com","name":"Kim"})
                        .to_string(),
                )],
            ),
            (
                "GetUserInfo",
                vec![(
                    200,
                    json!({"Result":{"Email":"trae@example.com","ScreenName":"Trae User","AIRegion":"SG"}})
                        .to_string(),
                )],
            ),
            (
                "RegisterUser",
                vec![(
                    200,
                    json!({"apiKey":"sk-ws-registered","apiServerUrl":"https://server.codeium.com"})
                        .to_string(),
                )],
            ),
            (
                "GetOneTimeAuthToken",
                vec![(200, json!({"authToken":"one-time"}).to_string())],
            ),
            (
                "GetCurrentUser",
                vec![(
                    200,
                    json!({"user":{"email":"ws@example.com","name":"Ws User"}}).to_string(),
                )],
            ),
        ])
        .await;
        set_upstream(&mock);
        let state = test_state();

        // Cline: base64 JSON code, no upstream token call.
        let code = b64_std(
            json!({
                "accessToken": "cline-at",
                "refreshToken": "cline-rt",
                "email": "cline@example.com",
                "firstName": "Cli",
                "lastName": "Ne",
                "expiresAt": format_iso_from_ms(now_ms() + 3_600_000)
            })
            .to_string()
            .as_bytes(),
        );
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("cline".into()),
                axum::body::Bytes::from(
                    json!({"code": code, "redirectUri": "http://localhost:2/callback"}).to_string(),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let conns = state
            .store
            .get_provider_connections(Some("cline"), None)
            .unwrap();
        assert_eq!(conns[0]["accessToken"], "cline-at");
        assert_eq!(conns[0]["providerSpecificData"]["firstName"], "Cli");

        // Kimchi browser token.
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("kimchi".into()),
                axum::body::Bytes::from(
                    json!({"code":"kimchi-token","redirectUri":"http://localhost:2/callback"})
                        .to_string(),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["connection"]["email"], "kim@example.com");

        // Trae paste-token mode.
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("trae".into()),
                axum::body::Bytes::from(json!({"code":"Cloud-IDE-JWT trae-jwt"}).to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let conns = state
            .store
            .get_provider_connections(Some("trae"), None)
            .unwrap();
        assert_eq!(conns[0]["accessToken"], "trae-jwt");
        assert_eq!(conns[0]["providerSpecificData"]["scope"], "marscode-sg");
        assert_eq!(conns[0]["email"], "trae@example.com");

        // Windsurf callback URL -> RegisterUser -> api_key connection.
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("windsurf".into()),
                axum::body::Bytes::from(
                    json!({"code":"http://localhost:2/windsurf-auth-callback?access_token=firebase-jwt&state=s1","state":"s1"})
                        .to_string(),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let conns = state
            .store
            .get_provider_connections(Some("windsurf"), None)
            .unwrap();
        assert_eq!(conns[0]["authType"], "api_key");
        assert_eq!(conns[0]["accessToken"], "sk-ws-registered");
        assert_eq!(conns[0]["email"], "ws@example.com");

        // Trae/Windsurf empty token -> oracle 400.
        let (status, body) = body_json(
            provider_exchange(
                State(state),
                AxPath("trae".into()),
                axum::body::Bytes::from(json!({"code":"  "}).to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Missing token or callback URL");
        clear_upstream();
    }

    #[tokio::test]
    async fn device_validation_errors() {
        let state = test_state();
        // device-code for a non-device provider -> oracle 400.
        let (status, body) =
            body_json(provider_device_code(AxPath("claude".into()), query(&[])).await).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Provider does not support device code flow");
        let (status, body) =
            body_json(provider_device_code(AxPath("nope".into()), query(&[])).await).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["error"], "Unknown provider: nope");
        // poll: missing device code 400; unknown provider 400;
        // non-device provider 500;
        // PKCE device provider without verifier/session 400.
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("github".into()),
                axum::body::Bytes::from("{}"),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Missing device code");
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("claude".into()),
                axum::body::Bytes::from(json!({"deviceCode":"d","codeVerifier":"v"}).to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            body["error"],
            "Provider claude does not support device code flow"
        );
        // poll: unknown provider is a 400 validation error, not 500.
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("nope".into()),
                axum::body::Bytes::from(json!({"deviceCode":"d"}).to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Unknown provider: nope");
        let (status, body) = body_json(
            provider_poll(
                State(state),
                AxPath("qoder".into()),
                axum::body::Bytes::from(json!({"deviceCode":"unknown-nonce"}).to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Missing code verifier");
    }

    #[tokio::test]
    async fn github_device_flow_pending_then_success() {
        let _guard = env_lock().await;
        let mock = mock_upstream(vec![
            (
                "/github.com/login/device/code",
                vec![(
                    200,
                    json!({
                        "device_code": "gh-device",
                        "user_code": "ABCD-1234",
                        "verification_uri": "https://github.com/login/device",
                        "expires_in": 900,
                        "interval": 5
                    })
                    .to_string(),
                )],
            ),
            (
                "/github.com/login/oauth/access_token",
                vec![
                    (
                        400,
                        json!({"error":"authorization_pending","error_description":"waiting"})
                            .to_string(),
                    ),
                    (
                        200,
                        json!({"access_token":"gh-at","token_type":"bearer","scope":"read:user"})
                            .to_string(),
                    ),
                ],
            ),
            (
                "copilot_internal/v2/token",
                vec![(
                    200,
                    json!({"token":"copilot-tok","expires_at":1893456000}).to_string(),
                )],
            ),
            (
                "/api.github.com/user",
                vec![(
                    200,
                    json!({"id":7,"login":"octo","name":"Octo Cat","email":"octo@example.com"})
                        .to_string(),
                )],
            ),
        ])
        .await;
        set_upstream(&mock);
        let state = test_state();
        let (status, device) =
            body_json(provider_device_code(AxPath("github".into()), query(&[])).await).await;
        assert_eq!(status, StatusCode::OK, "{device}");
        assert_eq!(device["device_code"], "gh-device");
        assert!(device["codeVerifier"].as_str().is_some());

        let poll_body = json!({
            "deviceCode": device["device_code"],
            "codeVerifier": device["codeVerifier"],
            "extraData": Value::Null
        });
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("github".into()),
                axum::body::Bytes::from(poll_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["success"], false);
        assert_eq!(body["error"], "authorization_pending");
        assert_eq!(body["pending"], true);

        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("github".into()),
                axum::body::Bytes::from(poll_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);
        let conns = state
            .store
            .get_provider_connections(Some("github"), None)
            .unwrap();
        assert_eq!(conns.len(), 1);
        assert_eq!(conns[0]["accessToken"], "gh-at");
        assert_eq!(conns[0]["email"], "octo@example.com");
        assert_eq!(
            conns[0]["providerSpecificData"]["copilotToken"],
            "copilot-tok"
        );

        // Replay after success -> expired_token, no new connection.
        let (_, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("github".into()),
                axum::body::Bytes::from(poll_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(body["success"], false);
        assert_eq!(body["error"], "expired_token");
        assert_eq!(
            state
                .store
                .get_provider_connections(Some("github"), None)
                .unwrap()
                .len(),
            1
        );
        clear_upstream();
    }

    #[tokio::test]
    async fn kiro_and_qoder_device_flows() {
        let _guard = env_lock().await;
        let mock = mock_upstream(vec![
            (
                "/client/register",
                vec![(
                    200,
                    json!({"clientId":"kiro-client","clientSecret":"kiro-secret"}).to_string(),
                )],
            ),
            (
                "/device_authorization",
                vec![(
                    200,
                    json!({
                        "deviceCode":"kiro-device","userCode":"KIRO-1",
                        "verificationUri":"https://view.awsapps.com/start",
                        "verificationUriComplete":"https://view.awsapps.com/start?user_code=KIRO-1",
                        "expiresIn":600,"interval":5
                    })
                    .to_string(),
                )],
            ),
            (
                "/oidc.us-east-1.amazonaws.com/token",
                vec![(
                    200,
                    json!({"accessToken":"kiro-at","refreshToken":"kiro-rt","expiresIn":3600})
                        .to_string(),
                )],
            ),
            (
                "ListAvailableProfiles",
                vec![(
                    200,
                    json!({"profiles":[{"arn":"arn:aws:codewhisperer:us-east-1:1:profile/x"}]})
                        .to_string(),
                )],
            ),
            (
                "deviceToken/poll",
                vec![
                    (202, "{}".to_string()),
                    (
                        200,
                        json!({"token":"dt-qoder","refresh_token":"q-rt","user_id":"u-9","expires_in":2592000})
                            .to_string(),
                    ),
                ],
            ),
            (
                "/api/v1/userinfo",
                vec![(
                    200,
                    json!({"name":"Qoder User","email":"q@example.com","organization_id":"org-1"})
                        .to_string(),
                )],
            ),
        ])
        .await;
        set_upstream(&mock);
        let state = test_state();

        // Kiro: register + device authorization; poll threads the
        // client credentials from extraData (modal) or the session.
        let (status, device) =
            body_json(provider_device_code(AxPath("kiro".into()), query(&[])).await).await;
        assert_eq!(status, StatusCode::OK, "{device}");
        assert_eq!(device["_clientId"], "kiro-client");
        assert_eq!(device["_authMethod"], "builder-id");
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("kiro".into()),
                axum::body::Bytes::from(
                    json!({
                        "deviceCode": device["device_code"],
                        "codeVerifier": device["codeVerifier"],
                        "extraData": {
                            "_clientId": device["_clientId"],
                            "_clientSecret": device["_clientSecret"],
                            "_region": device["_region"],
                            "_authMethod": device["_authMethod"],
                            "_startUrl": device["_startUrl"]
                        }
                    })
                    .to_string(),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);
        let conns = state
            .store
            .get_provider_connections(Some("kiro"), None)
            .unwrap();
        assert_eq!(conns[0]["accessToken"], "kiro-at");
        assert_eq!(
            conns[0]["providerSpecificData"]["profileArn"],
            "arn:aws:codewhisperer:us-east-1:1:profile/x"
        );
        assert_eq!(conns[0]["providerSpecificData"]["clientId"], "kiro-client");

        // Invalid AWS region is rejected before any upstream call.
        let (status, body) = body_json(
            provider_device_code(
                AxPath("kiro".into()),
                query(&[("region", "evil.example.com")]),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body["error"], "Invalid region");

        // Qoder: local nonce/verifier, 202 pending, then token.
        let (status, device) =
            body_json(provider_device_code(AxPath("qoder".into()), query(&[])).await).await;
        assert_eq!(status, StatusCode::OK, "{device}");
        assert!(device["verification_uri_complete"]
            .as_str()
            .unwrap()
            .contains("challenge_method=S256"));
        let poll_body = json!({
            "deviceCode": device["device_code"],
            "codeVerifier": device["codeVerifier"],
            "extraData": {
                "_qoderNonce": device["_qoderNonce"],
                "_qoderMachineId": device["_qoderMachineId"],
                "_qoderVerifier": device["codeVerifier"]
            }
        });
        let (_, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("qoder".into()),
                axum::body::Bytes::from(poll_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(body["error"], "authorization_pending");
        assert_eq!(body["pending"], true);
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("qoder".into()),
                axum::body::Bytes::from(poll_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);
        let conns = state
            .store
            .get_provider_connections(Some("qoder"), None)
            .unwrap();
        assert_eq!(conns[0]["accessToken"], "dt-qoder");
        assert_eq!(conns[0]["email"], "q@example.com");
        assert_eq!(
            conns[0]["providerSpecificData"]["machineId"],
            device["_qoderMachineId"]
        );
        clear_upstream();
    }

    #[tokio::test]
    async fn glm_minimax_muse_nous_device_flows() {
        let _guard = env_lock().await;
        let mock = mock_upstream(vec![
            (
                "/oauth/cli/init",
                vec![(
                    200,
                    json!({"code":0,"data":{"flow_id":"flow-1","authorize_url":"https://zcode.z.ai/authorize","poll_interval_sec":3,"expires_at":1893456000}})
                        .to_string(),
                )],
            ),
            (
                "/oauth/cli/poll/",
                vec![
                    (
                        200,
                        json!({"code":0,"data":{"status":"pending"}}).to_string(),
                    ),
                    (
                        200,
                        json!({"code":0,"data":{"status":"ready","token":"zcode-jwt","user":{"name":"Glm User","email":"glm@example.com","user_id":"u1"},"zai":{"access_token":"zai-at","refresh_token":"zai-rt"}}})
                            .to_string(),
                    ),
                ],
            ),
            (
                "/api/auth/z/login",
                vec![(
                    200,
                    json!({"code":0,"data":{"access_token":"business-jwt"}}).to_string(),
                )],
            ),
            (
                "getCustomerInfo",
                vec![(
                    200,
                    json!({"code":0,"data":{"organizations":[{"organizationId":"org1","organizationName":"默认机构","projects":[{"projectId":"proj1","projectName":"默认项目","projectType":"1"}]}]}})
                        .to_string(),
                )],
            ),
            (
                "/api_keys/copy/",
                vec![(
                    200,
                    json!({"code":0,"data":{"secretKey":"secret-1"}}).to_string(),
                )],
            ),
            (
                "/api_keys",
                vec![
                    (200, json!({"code":0,"data":[]}).to_string()),
                    (
                        200,
                        json!({"code":0,"data":{"name":"zcode-api-key","apiKey":"key-1"}})
                            .to_string(),
                    ),
                ],
            ),
            (
                "/account.minimax.io/oauth2/device/code",
                vec![(
                    200,
                    json!({"user_code":"MM-1234","verification_uri":"https://account.minimax.io/activate","expired_in":600,"interval":5000})
                        .to_string(),
                )],
            ),
            (
                "/account.minimax.io/oauth2/token",
                vec![
                    (200, json!({"status":"pending"}).to_string()),
                    (
                        200,
                        json!({"access_token":"mm-at","refresh_token":"mm-rt","expires_in":3600})
                            .to_string(),
                    ),
                ],
            ),
            (
                "/auth.meta.com/oidc/device/authorization/",
                vec![(
                    200,
                    json!({"device_code":"muse-device","user_code":"MUSE-1","verification_uri":"https://auth.meta.com/device","expires_in":600,"interval":5})
                        .to_string(),
                )],
            ),
            (
                "/auth.meta.com/oidc/device/token/",
                vec![(
                    200,
                    json!({"access_token":"muse-oauth-at","expires_in":3600}).to_string(),
                )],
            ),
            (
                "/api.meta.ai/muse-code/key",
                vec![(
                    200,
                    json!({"api_key":"LLM|muse-key","user_email":"Muse@Example.com","subs_tier_name":"pro","is_subs_active":true})
                        .to_string(),
                )],
            ),
            (
                "/portal.nousresearch.com/api/oauth/device/code",
                vec![(
                    200,
                    json!({"device_code":"nous-device","user_code":"NOUS-1","verification_uri":"https://portal.nousresearch.com/device","expires_in":600,"interval":5})
                        .to_string(),
                )],
            ),
            (
                "/portal.nousresearch.com/api/oauth/token",
                vec![(
                    200,
                    json!({"access_token":"nous-at","refresh_token":"nous-rt","expires_in":3600,"scope":"inference:invoke"})
                        .to_string(),
                )],
            ),
            (
                "/api/oauth/agent-key",
                vec![(
                    200,
                    json!({"api_key":"nous-agent-key","key_id":"k1","expires_at":"2027-01-01T00:00:00Z"})
                        .to_string(),
                )],
            ),
        ])
        .await;
        set_upstream(&mock);
        let state = test_state();

        // GLM: modal forwards extraData=null; the server session
        // must supply the poll token.
        let (status, device) =
            body_json(provider_device_code(AxPath("glm".into()), query(&[])).await).await;
        assert_eq!(status, StatusCode::OK, "{device}");
        assert_eq!(device["device_code"], "flow-1");
        let poll_body = json!({
            "deviceCode": device["device_code"],
            "codeVerifier": device["codeVerifier"],
            "extraData": Value::Null
        });
        let (_, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("glm".into()),
                axum::body::Bytes::from(poll_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(body["error"], "authorization_pending");
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("glm".into()),
                axum::body::Bytes::from(poll_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);
        let conns = state
            .store
            .get_provider_connections(Some("glm"), None)
            .unwrap();
        assert_eq!(conns[0]["accessToken"], "key-1.secret-1");
        assert_eq!(conns[0]["email"], "glm@example.com");
        assert_eq!(
            conns[0]["providerSpecificData"]["zaiBusinessToken"],
            "business-jwt"
        );
        // Poll carried the Bearer poll token from device-code time.
        let reqs = mock.requests.lock().unwrap().clone();
        let poll_req = reqs
            .iter()
            .find(|r| r.path.contains("/oauth/cli/poll/"))
            .unwrap();
        assert!(
            poll_req.headers.contains("authorization: bearer "),
            "{}",
            poll_req.headers
        );

        // MiniMax global: user-code poll variant + PKCE verifier.
        let (status, device) =
            body_json(provider_device_code(AxPath("minimax-code-global".into()), query(&[])).await)
                .await;
        assert_eq!(status, StatusCode::OK, "{device}");
        assert_eq!(device["device_code"], "MM-1234");
        assert_eq!(device["interval"], 5);
        let poll_body = json!({
            "deviceCode": device["device_code"],
            "codeVerifier": device["codeVerifier"],
            "extraData": Value::Null
        });
        let (_, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("minimax-code-global".into()),
                axum::body::Bytes::from(poll_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(body["error"], "authorization_pending");
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("minimax-code-global".into()),
                axum::body::Bytes::from(poll_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);
        let reqs = mock.requests.lock().unwrap().clone();
        let token_req = reqs
            .iter()
            .find(|r| r.path.contains("/oauth2/token"))
            .unwrap();
        assert!(
            token_req.body.contains("user_code=MM-1234"),
            "{}",
            token_req.body
        );
        assert!(
            token_req.body.contains("code_verifier="),
            "{}",
            token_req.body
        );

        // Muse: device poll + key mint.
        let (_, device) =
            body_json(provider_device_code(AxPath("muse".into()), query(&[])).await).await;
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("muse".into()),
                axum::body::Bytes::from(
                    json!({"deviceCode":device["device_code"],"codeVerifier":device["codeVerifier"]})
                        .to_string(),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);
        let conns = state
            .store
            .get_provider_connections(Some("muse"), None)
            .unwrap();
        assert_eq!(conns[0]["accessToken"], "LLM|muse-key");
        assert_eq!(conns[0]["email"], "muse@example.com");
        assert_eq!(
            conns[0]["providerSpecificData"]["oauthAccessToken"],
            "muse-oauth-at"
        );

        // Nous: device poll + agent key.
        let (_, device) =
            body_json(provider_device_code(AxPath("nous".into()), query(&[])).await).await;
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("nous".into()),
                axum::body::Bytes::from(
                    json!({"deviceCode":device["device_code"],"codeVerifier":device["codeVerifier"]})
                        .to_string(),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);
        let conns = state
            .store
            .get_provider_connections(Some("nous"), None)
            .unwrap();
        assert_eq!(conns[0]["apiKey"], "nous-agent-key");
        assert_eq!(conns[0]["providerSpecificData"]["agentKeyId"], "k1");
        clear_upstream();
    }

    #[tokio::test]
    async fn kimi_kilocode_codebuddy_grok_device_flows() {
        let _guard = env_lock().await;
        let mock = mock_upstream(vec![
            (
                "/auth.kimi.com/api/oauth/device_authorization",
                vec![(
                    200,
                    json!({"device_code":"kimi-device","user_code":"KIMI-1","expires_in":600,"interval":5})
                        .to_string(),
                )],
            ),
            (
                "/auth.kimi.com/api/oauth/token",
                vec![
                    (200, json!({"error":"authorization_pending"}).to_string()),
                    (
                        200,
                        json!({"access_token":"kimi-at","refresh_token":"kimi-rt","expires_in":3600})
                            .to_string(),
                    ),
                ],
            ),
            (
                "/api.kilo.ai/api/device-auth/codes",
                vec![
                    (
                        200,
                        json!({"code":"kilo-code","verificationUrl":"https://app.kilo.ai/device","expiresIn":300})
                            .to_string(),
                    ),
                    (
                        200,
                        json!({"status":"approved","token":"kilo-at","userEmail":"kilo@example.com"})
                            .to_string(),
                    ),
                ],
            ),
            (
                "/api.kilo.ai/api/profile",
                vec![(200, json!({"organizations":[{"id":"org-k"}]}).to_string())],
            ),
            (
                "/v2/plugin/auth/state",
                vec![(
                    200,
                    json!({"code":0,"data":{"state":"cb-state","authUrl":"https://copilot.tencent.com/login"}})
                        .to_string(),
                )],
            ),
            (
                "/v2/plugin/auth/token",
                vec![
                    (200, json!({"code":11217}).to_string()),
                    (
                        200,
                        json!({"code":0,"data":{"accessToken":"cb-at","refreshToken":"cb-rt","expiresIn":86400}})
                            .to_string(),
                    ),
                ],
            ),
            (
                "/auth.x.ai/oauth2/device/code",
                vec![(
                    200,
                    json!({"device_code":"grok-device","user_code":"GROK-1","verification_uri":"https://auth.x.ai/device","expires_in":600,"interval":5})
                        .to_string(),
                )],
            ),
            (
                "/auth.x.ai/oauth2/token",
                vec![(
                    200,
                    json!({"access_token":"grok-at","refresh_token":"grok-rt","expires_in":2700,"scope":"openid"})
                        .to_string(),
                )],
            ),
            (
                "/cli-chat-proxy.grok.com/v1/user",
                vec![(
                    200,
                    json!({"email":"grok@example.com","userId":"gu1","firstName":"Grok","lastName":"User","hasGrokCodeAccess":true})
                        .to_string(),
                )],
            ),
        ])
        .await;
        set_upstream(&mock);
        let state = test_state();

        // Kimi (via kimi-coding alias): pending is HTTP 200 + error.
        let (status, device) =
            body_json(provider_device_code(AxPath("kimi-coding".into()), query(&[])).await).await;
        assert_eq!(status, StatusCode::OK, "{device}");
        assert_eq!(
            device["verification_uri_complete"],
            "https://www.kimi.com/code/authorize_device?user_code=KIMI-1"
        );
        let poll_body = json!({
            "deviceCode": device["device_code"],
            "codeVerifier": device["codeVerifier"],
            "extraData": Value::Null
        });
        let (_, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("kimi-coding".into()),
                axum::body::Bytes::from(poll_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(body["error"], "authorization_pending");
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("kimi-coding".into()),
                axum::body::Bytes::from(poll_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);
        assert_eq!(body["connection"]["provider"], "kimi");
        let conns = state
            .store
            .get_provider_connections(Some("kimi"), None)
            .unwrap();
        assert_eq!(
            conns[0]["providerSpecificData"]["deviceId"],
            device["_kimiDeviceId"]
        );
        // Same X-Msh-Device-Id on device + poll requests.
        let reqs = mock.requests.lock().unwrap().clone();
        let device_id = device["_kimiDeviceId"].as_str().unwrap().to_lowercase();
        for r in reqs.iter().filter(|r| r.path.contains("auth.kimi.com")) {
            assert!(r.headers.contains(&device_id), "{}", r.headers);
        }

        // KiloCode custom device-auth.
        let (_, device) =
            body_json(provider_device_code(AxPath("kilocode".into()), query(&[])).await).await;
        assert_eq!(device["device_code"], "kilo-code");
        assert_eq!(device["interval"], 3);
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("kilocode".into()),
                axum::body::Bytes::from(
                    json!({"deviceCode":device["device_code"],"codeVerifier":device["codeVerifier"]})
                        .to_string(),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);
        let conns = state
            .store
            .get_provider_connections(Some("kilocode"), None)
            .unwrap();
        assert_eq!(conns[0]["accessToken"], "kilo-at");
        assert_eq!(conns[0]["providerSpecificData"]["orgId"], "org-k");

        // CodeBuddy CN state poll (11217 = pending).
        let (_, device) =
            body_json(provider_device_code(AxPath("codebuddy-cn".into()), query(&[])).await).await;
        assert_eq!(device["device_code"], "cb-state");
        let poll_body = json!({
            "deviceCode": device["device_code"],
            "codeVerifier": device["codeVerifier"]
        });
        let (_, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("codebuddy-cn".into()),
                axum::body::Bytes::from(poll_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(body["error"], "authorization_pending");
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("codebuddy-cn".into()),
                axum::body::Bytes::from(poll_body.to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);
        let conns = state
            .store
            .get_provider_connections(Some("codebuddy-cn"), None)
            .unwrap();
        assert_eq!(conns[0]["accessToken"], "cb-at");

        // Grok CLI device flow + profile post-exchange.
        let (_, device) =
            body_json(provider_device_code(AxPath("grok-cli".into()), query(&[])).await).await;
        let (status, body) = body_json(
            provider_poll(
                State(state.clone()),
                AxPath("grok-cli".into()),
                axum::body::Bytes::from(
                    json!({"deviceCode":device["device_code"],"codeVerifier":device["codeVerifier"]})
                        .to_string(),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["success"], true);
        let conns = state
            .store
            .get_provider_connections(Some("grok-cli"), None)
            .unwrap();
        assert_eq!(conns[0]["email"], "grok@example.com");
        assert_eq!(conns[0]["displayName"], "Grok User");
        assert_eq!(conns[0]["providerSpecificData"]["hasGrokCodeAccess"], true);
        assert!(conns[0]["expiresAt"].as_str().is_some());
        clear_upstream();
    }

    #[tokio::test]
    async fn trae_authorize_callback_and_codex_exchange() {
        let _guard = env_lock().await;
        let id_payload = b64url(
            json!({
                "email": "codex@example.com",
                "https://api.openai.com/auth": {
                    "chatgpt_account_id": "acct-9",
                    "chatgpt_plan_type": "plus"
                }
            })
            .to_string()
            .as_bytes(),
        );
        let id_token = format!("eyJhbGciOiJub25lIn0.{id_payload}.sig");
        let mock = mock_upstream(vec![
            (
                "GetLoginGuidance",
                vec![(
                    200,
                    json!({"Result":{"LoginHost":"https://www.trae.ai"}}).to_string(),
                )],
            ),
            (
                "ExchangeToken",
                vec![(
                    200,
                    json!({"Result":{"AccessToken":"trae-at","RefreshToken":"trae-rt","ExpiresAt":1893456000}})
                        .to_string(),
                )],
            ),
            (
                "GetUserInfo",
                vec![(
                    200,
                    json!({"Result":{"Email":"trae2@example.com","AIRegion":"US"}}).to_string(),
                )],
            ),
            (
                "/auth.openai.com/oauth/token",
                vec![(
                    200,
                    json!({
                        "access_token": "codex-at",
                        "refresh_token": "codex-rt",
                        "id_token": id_token,
                        "expires_in": 3600
                    })
                    .to_string(),
                )],
            ),
        ])
        .await;
        set_upstream(&mock);
        let state = test_state();

        // Trae authorize resolves the login host via guidance; the
        // state is the loginTraceID UUID.
        let (status, auth) = body_json(
            provider_authorize(
                AxPath("trae".into()),
                query(&[("redirect_uri", "http://localhost:2/callback")]),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{auth}");
        let url = auth["authUrl"].as_str().unwrap();
        assert!(
            url.starts_with("https://www.trae.ai/authorization?"),
            "{url}"
        );
        assert!(url.contains(&format!(
            "login_trace_id={}",
            auth["state"].as_str().unwrap()
        )));

        // Trae callback URL exchange over the origin allowlist.
        let callback = "http://localhost:2/callback?isRedirect=true&refreshToken=cb-refresh&loginHost=https://evil.example.com&x-cloudide-token=cloud-tok";
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("trae".into()),
                axum::body::Bytes::from(json!({"code": callback}).to_string()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let conns = state
            .store
            .get_provider_connections(Some("trae"), None)
            .unwrap();
        assert_eq!(conns[0]["accessToken"], "trae-at");
        assert_eq!(conns[0]["refreshToken"], "trae-rt");
        assert_eq!(conns[0]["providerSpecificData"]["authMethod"], "oauth");
        // The callback loginHost was NOT honored (SSRF allowlist).
        let reqs = mock.requests.lock().unwrap().clone();
        assert!(reqs.iter().all(|r| !r.path.contains("evil.example.com")));
        assert!(reqs
            .iter()
            .any(|r| r.path.contains("/api.marscode.com/") && r.path.contains("ExchangeToken")));

        // Codex exchange maps id_token claims.
        let (_, auth) = body_json(
            provider_authorize(
                AxPath("codex".into()),
                query(&[("redirect_uri", "http://localhost:1455/auth/callback")]),
            )
            .await,
        )
        .await;
        let (status, body) = body_json(
            provider_exchange(
                State(state.clone()),
                AxPath("codex".into()),
                axum::body::Bytes::from(
                    json!({
                        "code": "codex-code",
                        "redirectUri": "http://localhost:1455/auth/callback",
                        "codeVerifier": auth["codeVerifier"],
                        "state": auth["state"]
                    })
                    .to_string(),
                ),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["connection"]["email"], "codex@example.com");
        let conns = state
            .store
            .get_provider_connections(Some("codex"), None)
            .unwrap();
        assert_eq!(
            conns[0]["providerSpecificData"]["chatgptAccountId"],
            "acct-9"
        );
        assert!(conns[0]["idToken"].as_str().is_some());
        assert!(conns[0]["lastRefreshAt"].as_str().is_some());
        clear_upstream();
    }
}
