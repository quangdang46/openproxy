#![forbid(unsafe_code)]

//! The Rust port of `src/lib/auth/`.
//!

use serde_json::{Value, json};

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => {
            if let Some(f) = js_values::js::as_number(v) {
                return f != 0.0 && !f.is_nan();
            }
            if let Some(u) = js_values::js::string_units(v) {
                return !u.is_empty();
            }
            !is_undef(v)
        }
    }
}

/// A `{"$function": name}` marker — the wire shape recordings use for a JS
/// function value (same convention as `rust/embedding-providers`).
fn func_marker(name: &str) -> Value {
    json!({ "$function": name })
}

fn is_func_marker(v: &Value) -> Option<String> {
    v.as_object().and_then(|o| {
        if o.len() == 1 {
            o.get("$function")?.as_str().map(str::to_string)
        } else {
            None
        }
    })
}

fn proto_fn(name: &str) -> Value {
    func_marker(name)
}

/// Prototype members reachable through `obj[key]` on primitives and plain
/// objects. Only names that can collide with real lookups are needed; the
/// tables list the standard built-ins whose `.name` equals the key (except
/// `constructor`, whose function name is the constructor's).
fn object_proto_get(key: &str) -> Option<Value> {
    Some(match key {
        "constructor" => proto_fn("Object"),
        "toString"
        | "toLocaleString"
        | "valueOf"
        | "hasOwnProperty"
        | "isPrototypeOf"
        | "propertyIsEnumerable"
        | "__defineGetter__"
        | "__defineSetter__"
        | "__lookupGetter__"
        | "__lookupSetter__" => proto_fn(key),
        "__proto__" => json!({}),
        _ => return None,
    })
}

fn array_proto_get(key: &str) -> Option<Value> {
    Some(match key {
        "constructor" => proto_fn("Array"),
        "length" => json!(0),
        "at" | "concat" | "copyWithin" | "entries" | "every" | "fill" | "filter" | "find"
        | "findIndex" | "findLast" | "findLastIndex" | "flat" | "flatMap" | "forEach"
        | "includes" | "indexOf" | "join" | "keys" | "lastIndexOf" | "map" | "pop" | "push"
        | "reduce" | "reduceRight" | "reverse" | "shift" | "slice" | "some" | "sort" | "splice"
        | "toLocaleString" | "toReversed" | "toSorted" | "toSpliced" | "toString" | "unshift"
        | "values" | "with" | "group" | "groupToMap" => proto_fn(key),
        _ => return None,
    })
}

fn string_proto_get(key: &str) -> Option<Value> {
    Some(match key {
        "constructor" => proto_fn("String"),
        "length" => json!(0),
        "anchor" | "at" | "big" | "blink" | "bold" | "charAt" | "charCodeAt" | "codePointAt"
        | "concat" | "endsWith" | "fixed" | "fontcolor" | "fontsize" | "includes" | "indexOf"
        | "isWellFormed" | "italics" | "lastIndexOf" | "link" | "localeCompare" | "match"
        | "matchAll" | "normalize" | "padEnd" | "padStart" | "repeat" | "replace"
        | "replaceAll" | "search" | "slice" | "small" | "split" | "strike" | "sub" | "substr"
        | "substring" | "sup" | "toLocaleLowerCase" | "toLocaleUpperCase" | "toLowerCase"
        | "toString" | "toUpperCase" | "toWellFormed" | "trim" | "trimEnd" | "trimStart"
        | "valueOf" => proto_fn(key),
        _ => return None,
    })
}

fn number_proto_get(key: &str) -> Option<Value> {
    Some(match key {
        "constructor" => proto_fn("Number"),
        "toExponential" | "toFixed" | "toLocaleString" | "toPrecision" | "toString" | "valueOf" => {
            proto_fn(key)
        }
        _ => return None,
    })
}

fn bool_proto_get(key: &str) -> Option<Value> {
    Some(match key {
        "constructor" => proto_fn("Boolean"),
        "toString" | "valueOf" => proto_fn(key),
        _ => return None,
    })
}

/// Canonical array-index check: `"0"`, `"1"`, … but not `"01"` or `"-0"`.
fn array_index(key: &str) -> Option<usize> {
    if key.is_empty() || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    if !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.parse::<usize>().ok().filter(|&i| i < u32::MAX as usize)
}

/// JS `v[key]` property read including primitive boxing and the prototype
/// chain (the subset JSON-representable inputs can reach). `undefined` own
/// values read as absent.
fn js_get(v: &Value, key: &str) -> Option<Value> {
    match v {
        Value::Object(m) => {
            if let Some(x) = m.get(key) {
                return if is_undef(x) { None } else { Some(x.clone()) };
            }
            object_proto_get(key)
        }
        Value::Array(a) => {
            if let Some(i) = array_index(key) {
                return a.get(i).map(|x| {
                    if is_undef(x) {
                        js_values::js::undefined()
                    } else {
                        x.clone()
                    }
                });
            }
            if key == "length" {
                return Some(json!(a.len()));
            }
            array_proto_get(key)
        }
        Value::String(s) => {
            // String exotic object: canonical indices and `length` first.
            if let Some(i) = array_index(key) {
                // UTF-16 code-unit indexing, not bytes/chars.
                let units: Vec<u16> = s.encode_utf16().collect();
                return units.get(i).map(|&u| js_values::js::utf16_string(&[u]));
            }
            if key == "length" {
                return Some(json!(s.encode_utf16().count()));
            }
            string_proto_get(key)
        }
        Value::Number(_) => number_proto_get(key),
        Value::Bool(_) => bool_proto_get(key),
        _ => None,
    }
}

/// JS `String(v)` / template-literal coercion (subset: no Map/Set/Date/BigInt).
fn js_to_string(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    if let Some(name) = is_func_marker(v) {
        // V8 native-function source shape.
        return format!("function {name}() {{ [native code] }}");
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() || is_undef(x) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(x) = js_values::js::as_number(v) {
                    return js_values::js::number_to_string(x);
                }
                if let Some(u) = js_values::js::string_units(v) {
                    return String::from_utf16_lossy(&u);
                }
            }
            "[object Object]".to_string()
        }
    }
}

/// `EXPR || ""` then `.trim()`: falsy input yields `""`; a truthy non-string
/// has no `.trim` and throws a TypeError whose message names `err_expr`.
fn trim_or_empty(v: Option<&Value>, err_expr: &str) -> Result<String, String> {
    let v = match v {
        Some(v) if !is_undef(v) && js_truthy(v) => v,
        _ => return Ok(String::new()),
    };
    match v {
        Value::String(s) => Ok(s.trim().to_string()),
        _ => Err(format!("TypeError: {err_expr}.trim is not a function")),
    }
}

/// `(value || "").trim().replace(/\/+$/, "")` — the `trimTrailingSlashes`
/// helper (`value` is its parameter name).
fn trim_trailing_slashes(v: Option<&Value>) -> Result<String, String> {
    Ok(trim_or_empty(v, "(value || \"\")")?
        .trim_end_matches('/')
        .to_string())
}

/// `fn (x = {})` default parameter: `undefined` (the `$undefined` marker)
/// becomes `{}`; `null` stays `null`.
fn default_empty_object(v: Value) -> Value {
    if is_undef(&v) { json!({}) } else { v }
}

// ---------------------------------------------------------------------------
// dashboardSession.js — HS256 JWT (real port; HMAC-SHA256 via hmac+sha2,
// secret from JWT_SECRET env or DATA_DIR/jwt-secret persisted file).
// ---------------------------------------------------------------------------

const SESSION_MAX_AGE_SEC: u64 = 24 * 60 * 60;

/// `loadJwtSecret`: `JWT_SECRET` env wins;
/// else read `DATA_DIR/jwt-secret` (trimmed); else generate 32 random
/// bytes hex, persist (0600 on Unix), return it. Errors inside the
/// try only skip the read; the write is best-effort here because this
/// port is sync (the JS throws on mkdir/write failure — callers treat
/// Err as a 500, same net effect for the login route).
pub fn load_jwt_secret() -> String {
    if let Ok(v) = std::env::var("JWT_SECRET")
        && !v.is_empty()
    {
        return v;
    }
    let dir = jwt_data_dir();
    let file = dir.join("jwt-secret");
    if let Ok(text) = std::fs::read_to_string(&file) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let generated = random_hex_bytes(32);
    let _ = std::fs::create_dir_all(&dir);
    // Create exclusively with 0600 from the first byte (oracle
    // `writeFileSync(file, generated, {mode: 0o600})`): no
    // world-readable window between write and chmod, and two
    // processes racing first boot cannot each keep a different
    // secret — the loser re-reads the winner's file.
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    match opts.open(&file) {
        Ok(mut f) => {
            use std::io::Write as _;
            let _ = f.write_all(generated.as_bytes());
            generated
        }
        Err(_) => match std::fs::read_to_string(&file)
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
        {
            Some(existing) => existing,
            // Pre-existing empty/unreadable file: persist the new
            // secret (0600) instead of minting a different one on
            // every call, which would invalidate each session as
            // soon as the next request verified it.
            None => {
                let _ = std::fs::write(&file, &generated);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
                }
                generated
            }
        },
    }
}

fn jwt_data_dir() -> std::path::PathBuf {
    if let Ok(v) = std::env::var("DATA_DIR")
        && !v.is_empty()
    {
        return std::path::PathBuf::from(v);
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

fn random_hex_bytes(bytes: usize) -> String {
    // Oracle: `crypto.randomBytes(32).toString("hex")`
    // (dashboardSession.js:19). This MUST be a CSPRNG: the previous
    // port hashed `time_nanos:pid:counter` with SHA-256, so anyone
    // who could guess the first-boot time (and pid) could recompute
    // the dashboard JWT signing secret offline and forge sessions.
    // `rand::rng()` is the OS-seeded ChaCha CSPRNG (same source the
    // PKCE/UUID helpers in this crate already use).
    use rand::RngCore as _;
    let mut buf = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn b64url_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[n as usize & 63] as char);
        }
    }
    out
}

fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'-' => Some(62),
            b'_' => Some(63),
            _ => None,
        }
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4 + 3);
    let mut acc: u32 = 0;
    let mut nbits = 0u32;
    for &c in bytes {
        acc = (acc << 6) | val(c)?;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push((acc >> nbits) as u8);
        }
    }
    Some(out)
}

fn hs256_sign(secret: &[u8], data: &[u8]) -> Vec<u8> {
    use hmac::{Hmac, Mac};
    let mut mac =
        <Hmac<sha2::Sha256> as Mac>::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// `createDashboardAuthToken(claims = {})`: HS256 JWT with
/// `{authenticated: true, ...claims}` payload, `iat` now, `exp` +24h.
pub async fn create_dashboard_auth_token(
    claims: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let now = now_ms() / 1000;
    let mut payload = serde_json::Map::new();
    payload.insert("authenticated".into(), Value::Bool(true));
    if let Some(Value::Object(extra)) = claims {
        for (k, v) in extra {
            payload.insert(k, v);
        }
    }
    payload.insert("iat".into(), Value::from(now));
    payload.insert("exp".into(), Value::from(now + SESSION_MAX_AGE_SEC as i64));
    let header = b64url_encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let body = b64url_encode(
        serde_json::to_string(&Value::Object(payload))
            .map_err(|e| e.to_string())?
            .as_bytes(),
    );
    let signing = format!("{header}.{body}");
    let sig = b64url_encode(&hs256_sign(
        load_jwt_secret().as_bytes(),
        signing.as_bytes(),
    ));
    Ok(Value::String(format!("{signing}.{sig}")))
}

fn verify_jwt(token: &str) -> Option<Value> {
    // Bound attacker-controlled input before any decoding work; a
    // dashboard session JWT is a few hundred bytes.
    if token.len() > 8192 {
        return None;
    }
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    // Header alg must be exactly HS256 (jose `jwtVerify` with a
    // symmetric key rejects other algs; the HMAC below is computed
    // as HS256 regardless, but pinning the header removes any
    // alg-confusion ambiguity for future maintainers).
    let header: Value = serde_json::from_slice(&b64url_decode(parts[0])?).ok()?;
    if header.get("alg").and_then(Value::as_str) != Some("HS256") {
        return None;
    }
    let signing = format!("{}.{}", parts[0], parts[1]);
    let expected = hs256_sign(load_jwt_secret().as_bytes(), signing.as_bytes());
    let given = b64url_decode(parts[2])?;
    if given.len() != expected.len() {
        return None;
    }
    // Constant-time compare (lengths already equal-checked above).
    let mut diff: u8 = 0;
    for (a, b) in expected.iter().zip(given.iter()) {
        diff |= a ^ b;
    }
    if diff != 0 {
        return None;
    }
    let payload_bytes = b64url_decode(parts[1])?;
    let payload: Value = serde_json::from_slice(&payload_bytes).ok()?;
    // jose jwtVerify rejects expired tokens (exp claim) and
    // not-yet-valid tokens (nbf). `exp` must be a NumericDate:
    // previously a non-integer exp (float/string) read as `None`
    // via as_i64 and the token never expired. A missing exp is
    // also rejected — create_dashboard_auth_token always sets one,
    // so a signed token without it did not come from the login
    // flow and must not become a non-expiring session.
    let now = now_ms() / 1000;
    match payload.get("exp").and_then(Value::as_f64) {
        Some(exp) if (now as f64) < exp => {}
        _ => return None,
    }
    if let Some(nbf) = payload.get("nbf") {
        match nbf.as_f64() {
            Some(nbf) if (now as f64) >= nbf => {}
            _ => return None,
        }
    }
    Some(payload)
}

/// `verifyDashboardAuthToken`: true iff the JWT verifies (and unexpired).
/// Falsy token -> false (JS `if (!token) return false`).
pub async fn verify_dashboard_auth_token(
    token: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if !js_truthy(&token) {
        return Ok(Value::Bool(false));
    }
    let Some(t) = token.as_str() else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(verify_jwt(t).is_some()))
}

/// `getDashboardAuthSession`: payload on success, null otherwise.
pub async fn get_dashboard_auth_session(
    token: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if !js_truthy(&token) {
        return Ok(Value::Null);
    }
    let Some(t) = token.as_str() else {
        return Ok(Value::Null);
    };
    Ok(verify_jwt(t).unwrap_or(Value::Null))
}

/// `shouldUseSecureCookie(request)`:
/// `AUTH_COOKIE_SECURE=true` or `x-forwarded-proto: https`.
pub fn should_use_secure_cookie(forwarded_proto: Option<&str>) -> bool {
    std::env::var("AUTH_COOKIE_SECURE").as_deref() == Ok("true") || forwarded_proto == Some("https")
}

/// Cookie attributes for `setDashboardAuthCookie` (Next `cookieStore.set`
/// options): httpOnly, secure per `should_use_secure_cookie`,
/// sameSite lax, path /, maxAge 86400.
pub fn auth_cookie_attrs(secure: bool) -> (bool, &'static str, &'static str, &'static str, u64) {
    (
        true,
        if secure { "Secure" } else { "" },
        "lax",
        "/",
        SESSION_MAX_AGE_SEC,
    )
}

/// `setDashboardAuthCookie` shaping: mint the token and return it with
/// its cookie attrs (the HTTP layer owns the actual Set-Cookie header;
/// the JS cookie store is Next-bound and has no Rust equivalent).
pub async fn set_dashboard_auth_cookie(
    cookie_store: &mut serde_json::Value,
    request: serde_json::Value,
    claims: Option<serde_json::Value>,
) -> Result<(), String> {
    let _ = (&cookie_store, &request);
    let token = create_dashboard_auth_token(claims).await?;
    let secure = should_use_secure_cookie(
        request
            .get("headers")
            .and_then(|h| h.get("x-forwarded-proto"))
            .and_then(Value::as_str),
    );
    let (_, secure_attr, _, _, _) = auth_cookie_attrs(secure);
    *cookie_store = json!({
        "name": "auth_token",
        "value": token,
        "httpOnly": true,
        "secure": secure_attr == "Secure",
        "sameSite": "lax",
        "path": "/",
        "maxAge": SESSION_MAX_AGE_SEC,
    });
    Ok(())
}

/// Port of `clearDashboardAuthCookie`:
/// `cookieStore.delete("auth_token")` over the wire-shaped store —
/// object key removed, or array entry with that name dropped.
pub fn clear_dashboard_auth_cookie(cookie_store: &mut serde_json::Value) -> Result<(), String> {
    match cookie_store {
        Value::Object(m) => {
            m.remove("auth_token");
        }
        Value::Array(a) => {
            a.retain(|c| c.get("name").and_then(Value::as_str) != Some("auth_token"));
        }
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// loginLimiter.js — in-memory attempt map (real port; resets on restart,
// same as the JS module state it replaces).
// ---------------------------------------------------------------------------

const MAX_FAILS_BEFORE_LOCK: i64 = 5;
/// Hard cap on tracked login-limiter buckets. The oracle's JS `Map`
/// grows without bound (entries are only swept when the same ip is
/// seen again after the fail window); with per-ip buckets an
/// attacker rotating source addresses (or spoofed buckets where a
/// caller trusts a header) grows server memory indefinitely.
const MAX_LOGIN_BUCKETS: usize = 10_000;

/// Make room for a new bucket: drop window-expired entries first,
/// then the oldest unlocked entries, then (only if every bucket is
/// actively locked) the oldest entries overall. Evicting an
/// unlocked bucket merely resets its fail count; evicting a locked
/// one would shorten a lockout, so locked buckets go last.
fn prune_login_buckets(
    map: &mut std::collections::HashMap<String, LoginAttempt>,
    now: i64,
    cap: usize,
) {
    if map.len() < cap {
        return;
    }
    map.retain(|_, e| {
        !(e.last_fail_at != 0
            && now - e.last_fail_at > FAIL_WINDOW_MS
            && (e.lock_until == 0 || now >= e.lock_until))
    });
    while map.len() >= cap {
        let victim = map
            .iter()
            .filter(|(_, e)| e.lock_until == 0 || now >= e.lock_until)
            .min_by_key(|(_, e)| e.last_fail_at)
            .map(|(k, _)| k.clone())
            .or_else(|| {
                map.iter()
                    .min_by_key(|(_, e)| e.last_fail_at)
                    .map(|(k, _)| k.clone())
            });
        match victim {
            Some(k) => {
                map.remove(&k);
            }
            None => break,
        }
    }
}
const LOCK_STEPS_MS: [i64; 4] = [30_000, 120_000, 600_000, 1_800_000];
const FAIL_WINDOW_MS: i64 = 60 * 60 * 1000;

#[derive(Clone, Default)]
struct LoginAttempt {
    fails: i64,
    lock_until: i64,
    lock_level: usize,
    last_fail_at: i64,
}

fn login_attempts() -> &'static std::sync::Mutex<std::collections::HashMap<String, LoginAttempt>> {
    static ATTEMPTS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, LoginAttempt>>,
    > = std::sync::OnceLock::new();
    ATTEMPTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `getEntry`: expired-window entries are deleted
/// and read as absent (only when not currently locked).
fn login_get_entry(
    map: &mut std::collections::HashMap<String, LoginAttempt>,
    ip: &str,
    now: i64,
) -> Option<LoginAttempt> {
    let e = map.get(ip)?.clone();
    if e.last_fail_at != 0
        && now - e.last_fail_at > FAIL_WINDOW_MS
        && (e.lock_until == 0 || now >= e.lock_until)
    {
        map.remove(ip);
        return None;
    }
    Some(e)
}

trait DivCeilMs {
    fn div_ceil_ms(self) -> i64;
}
impl DivCeilMs for i64 {
    fn div_ceil_ms(self) -> i64 {
        self.div_euclid(1000) + i64::from(self.rem_euclid(1000) != 0)
    }
}

pub fn check_lock(ip: serde_json::Value) -> Result<serde_json::Value, String> {
    let key = js_to_string(&ip);
    let now = now_ms();
    let mut map = login_attempts().lock().unwrap_or_else(|p| p.into_inner());
    let e = login_get_entry(&mut map, &key, now);
    match e {
        Some(e) if e.lock_until != 0 => {
            let remaining = e.lock_until - now;
            if remaining <= 0 {
                Ok(json!({"locked": false}))
            } else {
                Ok(json!({"locked": true, "retryAfter": remaining.div_ceil_ms()}))
            }
        }
        _ => Ok(json!({"locked": false})),
    }
}

/// `recordSuccess`: clears the ip bucket entirely.
pub fn record_success(ip: serde_json::Value) -> Result<serde_json::Value, String> {
    let key = js_to_string(&ip);
    let mut map = login_attempts().lock().unwrap_or_else(|p| p.into_inner());
    map.remove(&key);
    Ok(Value::Null)
}

/// `getClientIp`: trusted peer header (stamped by
/// custom-server.js from the TCP socket, proven by
/// `NINEROUTER_PEER_TOKEN`) -> `TRUST_PROXY=true` XFF first hop ->
/// single `"unknown"` bucket. NEVER trusts bare client XFF.
pub fn get_client_ip(
    peer_token_header: Option<&str>,
    x_9r_real_ip: Option<&str>,
    x_forwarded_for: Option<&str>,
) -> String {
    let env_token = std::env::var("NINEROUTER_PEER_TOKEN").unwrap_or_default();
    if !env_token.is_empty()
        && peer_token_header.is_some_and(|h| constant_time_eq(h, &env_token))
        && let Some(ip) = x_9r_real_ip
        && !ip.is_empty()
    {
        return ip.to_string();
    }
    if std::env::var("TRUST_PROXY").as_deref() == Ok("true")
        && let Some(xff) = x_forwarded_for
    {
        let first = xff.split(',').next().unwrap_or("").trim();
        if !first.is_empty() {
            return first.to_string();
        }
    }
    "unknown".to_string()
}

/// Client IP when the caller *is* the peer stamper (the Rust server
/// deriving the peer from its own TCP socket, the `custom-server.js`
/// role). This is the correct entry point for server handlers:
/// `get_client_ip(Some("server"), …)` does NOT forge proof — it only
/// returns the peer when `NINEROUTER_PEER_TOKEN` literally equals
/// `"server"`, so every login otherwise collapses into the single
/// `"unknown"` bucket (one attacker's 5 fails lock out everyone).
/// `TRUST_PROXY=true` XFF handling is intentionally not applied
/// here: a socket peer behind a trusted proxy is the proxy, and
/// that deployment must go through `get_client_ip` with the real
/// peer-token proof instead.
pub fn client_ip_from_peer(peer_ip: &str) -> String {
    if peer_ip.is_empty() {
        "unknown".to_string()
    } else {
        peer_ip.to_string()
    }
}

/// Constant-time string equality for token comparisons (CLI token,
/// peer token, API keys). Length mismatch still returns early —
/// token lengths are not secret — but equal-length candidates are
/// compared without data-dependent early exit, unlike `==`.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// `isLoopbackHostname`: loopback hostnames with
/// bracket/colon stripping and `::ffff:` unwrapping.
pub fn is_loopback_hostname(h: &str) -> bool {
    let mut name = h.trim().to_lowercase();
    if name.starts_with('[') {
        let Some(end) = name.find(']') else {
            return false;
        };
        name = name[1..end].to_string();
    } else if name.matches(':').count() == 1
        && let Some((host, _)) = name.split_once(':')
    {
        name = host.to_string();
    }
    let name = name.strip_prefix("::ffff:").unwrap_or(&name);
    matches!(name, "localhost" | "127.0.0.1" | "::1")
}

/// `isLocalRequest` over explicit header inputs.
/// The Rust server derives the peer from the TCP socket and stamps
/// `x-9r-real-ip` itself, so the trusted-peer path is the norm; the
/// development Host fallback mirrors the JS dev-only branch.
pub fn is_local_request(
    via_proxy: bool,
    trusted_peer: bool,
    real_ip: Option<&str>,
    host: Option<&str>,
    origin: Option<&str>,
) -> bool {
    if via_proxy {
        return false;
    }
    let loopback_peer = if trusted_peer {
        real_ip.is_some_and(is_loopback_hostname)
    } else if std::env::var("NODE_ENV").as_deref() == Ok("development") {
        host.is_some_and(is_loopback_hostname)
    } else {
        false
    };
    if !loopback_peer {
        return false;
    }
    if let Some(origin) = origin {
        let hostname = origin
            .split("://")
            .nth(1)
            .unwrap_or("")
            .split('/')
            .next()
            .unwrap_or("")
            .split('@')
            .next_back()
            .unwrap_or("");
        let hostname = if hostname.starts_with('[') {
            hostname.split(']').next().unwrap_or("")
        } else {
            hostname.split(':').next().unwrap_or(hostname)
        };
        if hostname.is_empty() || !is_loopback_hostname(hostname) {
            return false;
        }
    }
    true
}

/// bool view over a settings object (the route's `oidcConfigured`
/// field; mirrors `is_oidc_configured_value`). Distinct name from the
/// `Result<Value, String>` twin at the bottom of this file.
pub fn oidc_configured_bool(settings: &Value) -> bool {
    is_oidc_configured_value(settings.clone())
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

pub fn record_fail(ip: serde_json::Value) -> Result<serde_json::Value, String> {
    let key = js_to_string(&ip);
    let now = now_ms();
    let mut map = login_attempts().lock().unwrap_or_else(|p| p.into_inner());
    if !map.contains_key(&key) {
        prune_login_buckets(&mut map, now, MAX_LOGIN_BUCKETS);
    }
    let mut e = login_get_entry(&mut map, &key, now).unwrap_or_default();
    e.fails += 1;
    e.last_fail_at = now;
    if e.fails >= MAX_FAILS_BEFORE_LOCK {
        let step = LOCK_STEPS_MS[e.lock_level.min(LOCK_STEPS_MS.len() - 1)];
        e.lock_until = now + step;
        e.lock_level += 1;
        e.fails = 0;
    }
    let remaining = (MAX_FAILS_BEFORE_LOCK - e.fails).max(0);
    map.insert(key, e);
    Ok(json!({"remainingBeforeLock": remaining}))
}

// ---------------------------------------------------------------------------
// oidc.js
// ---------------------------------------------------------------------------

pub fn is_oidc_configured_value(settings: serde_json::Value) -> Result<serde_json::Value, String> {
    let issuer = trim_trailing_slashes(js_get(&settings, "oidcIssuerUrl").as_ref())?;
    let client_id = trim_or_empty(
        js_get(&settings, "oidcClientId").as_ref(),
        "(settings?.oidcClientId || \"\")",
    )?;
    let client_secret = trim_or_empty(
        js_get(&settings, "oidcClientSecret").as_ref(),
        "(settings?.oidcClientSecret || \"\")",
    )?;
    Ok(Value::Bool(
        !issuer.is_empty() && !client_id.is_empty() && !client_secret.is_empty(),
    ))
}

/// Default settings-database path (mirrors
/// `crates/server/src/main.rs` `resolve_db_path` over the data dir:
/// `DATA_DIR` env, else `~/.openproxy` / `~/.9router` (compat),
/// else `~/.openproxy`; `openproxy.db`, falling back to the JS
/// layout `db/data.sqlite` when that file already exists).
fn default_db_path() -> std::path::PathBuf {
    let dir = if let Ok(dir) = std::env::var("DATA_DIR") {
        if !dir.is_empty() {
            std::path::PathBuf::from(dir)
        } else {
            std::path::PathBuf::from(".openproxy")
        }
    } else if let Some(home) = std::env::var_os("HOME") {
        let home = std::path::PathBuf::from(home);
        let openproxy = home.join(".openproxy");
        if openproxy.exists() {
            openproxy
        } else {
            let nine_router = home.join(".9router");
            if nine_router.exists() {
                nine_router
            } else {
                openproxy
            }
        }
    } else {
        std::path::PathBuf::from(".openproxy")
    };
    let preferred = dir.join("openproxy.db");
    if preferred.exists() {
        return preferred;
    }
    let js_layout = dir.join("db").join("data.sqlite");
    if js_layout.exists() {
        return js_layout;
    }
    preferred
}

/// Reads settings from the default store and returns the runtime
/// config, or JSON `null` when `authMode` is not `"oidc"`/`"both"`
/// or OIDC is not configured. `get_oidc_runtime_config_with_store`
/// is the injection entry point (tests / server-owned store).
pub async fn get_oidc_runtime_config() -> Result<serde_json::Value, String> {
    let store = openproxy_db::sqlite_store::SqliteStore::open(&default_db_path())?;
    get_oidc_runtime_config_with_store(&store).await
}

/// `getOidcRuntimeConfig` over an injected store.
pub async fn get_oidc_runtime_config_with_store(
    store: &openproxy_db::sqlite_store::SqliteStore,
) -> Result<serde_json::Value, String> {
    get_oidc_runtime_config_from_settings(store.get_settings()?)
}

/// `getOidcRuntimeConfig` over already-read settings.
pub fn get_oidc_runtime_config_from_settings(
    settings: serde_json::Value,
) -> Result<serde_json::Value, String> {
    const DEFAULT_SCOPES: &str = "openid profile email";
    const DEFAULT_LOGIN_LABEL: &str = "Sign in with OIDC";
    let auth_mode = js_get(&settings, "authMode")
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    if auth_mode != "oidc" && auth_mode != "both" {
        return Ok(Value::Null);
    }
    if !is_oidc_configured_value(settings.clone())?
        .as_bool()
        .unwrap_or(false)
    {
        return Ok(Value::Null);
    }
    let issuer_url = trim_trailing_slashes(js_get(&settings, "oidcIssuerUrl").as_ref())?;
    let client_id = trim_or_empty(
        js_get(&settings, "oidcClientId").as_ref(),
        "(settings?.oidcClientId || \"\")",
    )?;
    let client_secret = trim_or_empty(
        js_get(&settings, "oidcClientSecret").as_ref(),
        "(settings?.oidcClientSecret || \"\")",
    )?;
    // `normalizeScopes`: `(value || DEFAULT_SCOPES).trim() || DEFAULT_SCOPES`.
    let scopes = {
        let t = trim_or_empty(
            js_get(&settings, "oidcScopes").as_ref(),
            "(value || DEFAULT_SCOPES)",
        )?;
        if t.is_empty() {
            DEFAULT_SCOPES.to_string()
        } else {
            t
        }
    };
    // `(settings.oidcLoginLabel || DEFAULT_LOGIN_LABEL).trim() || DEFAULT_LOGIN_LABEL`.
    let login_label = {
        let t = trim_or_empty(
            js_get(&settings, "oidcLoginLabel").as_ref(),
            "(settings.oidcLoginLabel || DEFAULT_LOGIN_LABEL)",
        )?;
        if t.is_empty() {
            DEFAULT_LOGIN_LABEL.to_string()
        } else {
            t
        }
    };
    Ok(json!({
        "issuerUrl": issuer_url,
        "clientId": client_id,
        "clientSecret": client_secret,
        "scopes": scopes,
        "loginLabel": login_label,
    }))
}

/// Port of `fetchOidcDiscovery` — not wired (discovery HTTP fetch).
#[deprecated(
    note = "server-wired: crates/server/src/auth_extra_routes.rs fetch_oidc_discovery implements discovery fetch"
)]
pub async fn fetch_oidc_discovery(
    issuer_url: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = &issuer_url;
    Err("server-wired: crates/server implements fetchOidcDiscovery".into())
}

/// JS `new URL(input)`: ToString the input, WHATWG-parse, `Invalid URL` on
/// failure.
fn js_url_parse(input: &Value) -> Result<url::Url, String> {
    url::Url::parse(&js_to_string(input)).map_err(|_| "TypeError: Invalid URL".to_string())
}

/// Serialize query pairs exactly like `URL.searchParams` does
/// (application/x-www-form-urlencoded).
fn serialize_query(pairs: &[(String, String)]) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        ser.append_pair(k, v);
    }
    ser.finish()
}

pub fn build_oidc_authorization_url_value(
    arg0: serde_json::Value,
) -> Result<serde_json::Value, String> {
    const DEFAULT_SCOPES: &str = "openid profile email";
    // Destructuring `undefined`/`null` throws before any URL work.
    if is_undef(&arg0) {
        return Err(
            "TypeError: Cannot destructure property 'authorizationEndpoint' of 'undefined' as it is undefined."
                .to_string(),
        );
    }
    if arg0.is_null() {
        return Err(
            "TypeError: Cannot destructure property 'authorizationEndpoint' of 'object null' as it is null."
                .to_string(),
        );
    }
    // Destructured properties read through the prototype chain too
    // (`({authorizationEndpoint} = "x")` boxes the string).
    let get = |k: &str| js_get(&arg0, k);
    let authorization_endpoint = get("authorizationEndpoint");
    let client_id = get("clientId");
    let redirect_uri = get("redirectUri");
    let scopes = get("scopes");
    let state = get("state");
    let nonce = get("nonce");
    let code_challenge = get("codeChallenge");

    // `new URL(authorizationEndpoint)` — absent/`undefined` ToStrings to
    // "undefined" and fails to parse.
    let mut url = match &authorization_endpoint {
        Some(v) => js_url_parse(v)?,
        None => js_url_parse(&Value::String("undefined".to_string()))?,
    };

    // `normalizeScopes`: `(value || DEFAULT_SCOPES).trim() || DEFAULT_SCOPES`.
    // `scopes = DEFAULT_SCOPES` applies only for `undefined`.
    let scopes_eff = match scopes {
        Some(v) if !is_undef(&v) => v,
        _ => Value::String(DEFAULT_SCOPES.to_string()),
    };
    let scope_val = {
        let inner = if js_truthy(&scopes_eff) {
            match &scopes_eff {
                Value::String(_) => js_to_string(&scopes_eff),
                _ => {
                    return Err(
                        "TypeError: (value || DEFAULT_SCOPES).trim is not a function".to_string(),
                    );
                }
            }
        } else {
            DEFAULT_SCOPES.to_string()
        };
        let trimmed = inner.trim();
        if trimmed.is_empty() {
            DEFAULT_SCOPES.to_string()
        } else {
            trimmed.to_string()
        }
    };

    // `url.searchParams.set(k, v)` ×8 in source order. `set` replaces the
    // first occurrence in place and drops later duplicates; absent keys are
    // appended. Values are ToString'd; absent params are `undefined`.
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let undef_str = "undefined".to_string();
    let tostr = |v: &Option<Value>| {
        v.as_ref()
            .filter(|x| !is_undef(x))
            .map(js_to_string)
            .unwrap_or_else(|| undef_str.clone())
    };
    let sets: [(&str, String); 8] = [
        ("response_type", "code".to_string()),
        ("client_id", tostr(&client_id)),
        ("redirect_uri", tostr(&redirect_uri)),
        ("scope", scope_val),
        ("state", tostr(&state)),
        ("nonce", tostr(&nonce)),
        ("code_challenge", tostr(&code_challenge)),
        ("code_challenge_method", "S256".to_string()),
    ];
    for (name, value) in sets {
        if let Some(pos) = pairs.iter().position(|(k, _)| k == name) {
            pairs[pos].1 = value;
            let mut seen = false;
            pairs.retain(|(k, _)| {
                if k == name {
                    if seen {
                        return false;
                    }
                    seen = true;
                }
                true
            });
        } else {
            pairs.push((name.to_string(), value));
        }
    }
    let query = serialize_query(&pairs);
    url.set_query(if query.is_empty() {
        None
    } else {
        Some(query.as_str())
    });
    Ok(Value::String(url.to_string()))
}

/// Port of `exchangeOidcCode`:
/// POST the authorization-code grant to the token endpoint and
/// return the parsed token JSON. A non-2xx response throws with
/// `error_description` || `error` ||
/// `OIDC token exchange failed (<status>)`. `exchange_oidc_code_with`
/// is the injection entry point (tests pass a client pointed at a
/// local test server; no real provider endpoint is ever contacted
/// by tests).
pub async fn exchange_oidc_code(arg0: serde_json::Value) -> Result<serde_json::Value, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    exchange_oidc_code_with(&client, arg0).await
}

/// Read a JSON response body under a hard size cap, with the
/// JSON-depth scan before parsing. OIDC discovery/JWKS/token
/// endpoints are admin-configured but fetched on unauthenticated
/// callback paths; `Response::json()` buffers unboundedly and
/// serde_json's workspace-wide `unbounded_depth` recurses on a
/// deeply nested body — a hostile or compromised IdP endpoint
/// could OOM/abort the process. Real discovery/JWKS/token
/// documents are a few KB.
pub async fn read_response_json_capped(
    mut res: reqwest::Response,
    max_bytes: usize,
) -> Result<Value, String> {
    if res
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(format!("response body larger than {max_bytes} bytes"));
    }
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
        if bytes.len() + chunk.len() > max_bytes {
            return Err(format!("response body larger than {max_bytes} bytes"));
        }
        bytes.extend_from_slice(&chunk);
    }
    crate::json_depth::check_json_depth(&bytes)
        .map_err(|_| "response JSON nesting too deep".to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// Cap for OIDC discovery/JWKS/token JSON documents.
pub const MAX_OIDC_JSON_BYTES: usize = 1024 * 1024;

/// `exchangeOidcCode` over an injected HTTP client.
pub async fn exchange_oidc_code_with(
    client: &reqwest::Client,
    arg0: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // JS `URLSearchParams` stringifies every value (`undefined` →
    // `"undefined"`, `null` → `"null"`); mirror that via `js_to_string`.
    let get = |k: &str| match arg0.get(k) {
        Some(v) => js_to_string(v),
        None => "undefined".to_string(),
    };
    let token_endpoint = get("tokenEndpoint");
    url::Url::parse(&token_endpoint).map_err(|_| "TypeError: Invalid URL".to_string())?;
    let mut pairs: Vec<(String, String)> = vec![
        ("grant_type".to_string(), "authorization_code".to_string()),
        ("client_id".to_string(), get("clientId")),
        ("code".to_string(), get("code")),
        ("redirect_uri".to_string(), get("redirectUri")),
        ("code_verifier".to_string(), get("codeVerifier")),
    ];
    // JS `if (clientSecret) body.set("client_secret", ...)` — only a
    // truthy secret is sent (absent/empty/`undefined` → omitted).
    if let Some(secret) = arg0.get("clientSecret").filter(|v| js_truthy(v)) {
        pairs.push(("client_secret".to_string(), js_to_string(secret)));
    }
    let res = client
        .post(&token_endpoint)
        .form(&pairs)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = res.status();
    // `res.json().catch(() => ({}))`, bounded (see
    // read_response_json_capped).
    let data: Value = read_response_json_capped(res, MAX_OIDC_JSON_BYTES)
        .await
        .unwrap_or_else(|_| json!({}));
    if !status.is_success() {
        let message = data
            .get("error_description")
            .or_else(|| data.get("error"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("OIDC token exchange failed ({})", status.as_u16()));
        return Err(message);
    }
    Ok(data)
}

/// Port of `probeOidcClientSecret` — not wired (token endpoint HTTP POST).
#[deprecated(
    note = "server-wired: crates/server/src/auth_extra_routes.rs probe_oidc_client_secret implements the token-endpoint probe"
)]
pub async fn probe_oidc_client_secret(
    arg0: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = &arg0;
    Err("server-wired: crates/server implements probeOidcClientSecret".into())
}

/// Port of `verifyOidcIdToken`:
/// fetch the JWKS from `jwksUri`, verify the RS256 signature with
/// the matching JWK, and validate `iss` / `aud` / `nonce` (plus
/// `exp` when present), returning the payload. Only RS256 is
/// supported — the RSA algorithm `jose` uses for RSA keys here.
/// `verify_oidc_id_token_with` / `verify_oidc_id_token_with_jwks`
/// are the injection entry points (tests use a generated keypair
/// and a local JWKS server; no real provider is contacted).
pub async fn verify_oidc_id_token(arg0: serde_json::Value) -> Result<serde_json::Value, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    verify_oidc_id_token_with(&client, arg0).await
}

/// `verifyOidcIdToken` over an injected HTTP client.
pub async fn verify_oidc_id_token_with(
    client: &reqwest::Client,
    arg0: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let get_str = |k: &str| arg0.get(k).and_then(Value::as_str).map(str::to_string);
    let id_token = get_str("idToken").ok_or_else(|| "Missing idToken".to_string())?;
    let jwks_uri = get_str("jwksUri").ok_or_else(|| "Missing jwksUri".to_string())?;
    let jwks: Value = client
        .get(&jwks_uri)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    verify_oidc_id_token_with_jwks(
        &jwks,
        &id_token,
        get_str("issuer").as_deref(),
        get_str("audience").as_deref(),
        get_str("nonce").as_deref(),
    )
}

/// Pure RS256 JWT verification over an already-fetched JWKS document.
pub fn verify_oidc_id_token_with_jwks(
    jwks: &Value,
    id_token: &str,
    issuer: Option<&str>,
    audience: Option<&str>,
    nonce: Option<&str>,
) -> Result<serde_json::Value, String> {
    if id_token.len() > 128 * 1024 {
        return Err("JWT too large".to_string());
    }
    let parts: Vec<&str> = id_token.split('.').collect();
    if parts.len() != 3 {
        return Err("Invalid JWT: expected three parts".to_string());
    }
    let header: Value = serde_json::from_slice(
        &b64url_decode(parts[0]).ok_or_else(|| "Invalid base64url in JWT header".to_string())?,
    )
    .map_err(|_| "Invalid JWT header".to_string())?;
    if header.get("alg").and_then(Value::as_str) != Some("RS256") {
        return Err(format!(
            "Unsupported JWT alg: {}",
            header.get("alg").map(|v| v.to_string()).unwrap_or_default()
        ));
    }
    let kid = header.get("kid").and_then(Value::as_str);
    let keys = jwks
        .get("keys")
        .and_then(Value::as_array)
        .ok_or_else(|| "JWKS document has no keys array".to_string())?;
    let key = match kid {
        Some(k) => keys
            .iter()
            .find(|j| j.get("kid").and_then(Value::as_str) == Some(k)),
        // No `kid`: usable only when the JWKS holds a single key.
        None => {
            if keys.len() == 1 {
                keys.first()
            } else {
                None
            }
        }
    }
    .ok_or_else(|| "No matching JWK found".to_string())?;
    let n = b64url_decode(key.get("n").and_then(Value::as_str).unwrap_or_default())
        .ok_or_else(|| "Invalid base64url in JWK n".to_string())?;
    let e = b64url_decode(key.get("e").and_then(Value::as_str).unwrap_or_default())
        .ok_or_else(|| "Invalid base64url in JWK e".to_string())?;
    // Bound RSA verification work: an attacker-influenced JWKS with
    // a multi-megabyte modulus/exponent turns one login attempt
    // into a CPU DoS. 8192-bit modulus / 64-bit exponent ceilings
    // are far above any real IdP key.
    if n.len() > 1024 || e.len() > 8 || n.is_empty() || e.is_empty() {
        return Err("Invalid RSA JWK: key size out of bounds".to_string());
    }
    let pubkey = rsa::PublicKey::new(
        rsa::BoxedUint::from_be_slice_vartime(&n),
        rsa::BoxedUint::from_be_slice_vartime(&e),
    )
    .map_err(|e| e.to_string())?;
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    let signature =
        b64url_decode(parts[2]).ok_or_else(|| "Invalid base64url in JWT signature".to_string())?;
    {
        use sha2::Digest;
        let hashed = sha2::Sha256::digest(signing_input.as_bytes());
        pubkey
            .verify(
                rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha256>(),
                &hashed,
                &signature,
            )
            .map_err(|e| format!("JWT signature verification failed: {e}"))?;
    }
    let payload: Value = serde_json::from_slice(
        &b64url_decode(parts[1]).ok_or_else(|| "Invalid base64url in JWT payload".to_string())?,
    )
    .map_err(|_| "Invalid JWT payload".to_string())?;
    if let Some(iss) = issuer
        && payload.get("iss").and_then(Value::as_str) != Some(iss)
    {
        return Err("JWT issuer mismatch".to_string());
    }
    if let Some(aud) = audience {
        let ok = match payload.get("aud") {
            Some(Value::String(s)) => s == aud,
            Some(Value::Array(a)) => a.iter().any(|v| v.as_str() == Some(aud)),
            _ => false,
        };
        if !ok {
            return Err("JWT audience mismatch".to_string());
        }
    }
    if let Some(n) = nonce
        && payload.get("nonce").and_then(Value::as_str) != Some(n)
    {
        return Err("JWT nonce mismatch".to_string());
    }
    // OIDC ID tokens must carry a NumericDate `exp` (OIDC Core
    // §2); a missing/non-numeric exp previously verified forever.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    match payload.get("exp").and_then(Value::as_f64) {
        Some(exp) if now < exp => {}
        Some(_) => return Err("JWT expired".to_string()),
        None => return Err("JWT has no valid exp claim".to_string()),
    }
    if let Some(nbf) = payload.get("nbf") {
        match nbf.as_f64() {
            Some(nbf) if now >= nbf => {}
            _ => return Err("JWT not yet valid (nbf)".to_string()),
        }
    }
    Ok(payload)
}

pub fn pick_oidc_display_name_value(
    payload: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let payload = default_empty_object(payload);
    if payload.is_null() {
        return Err(
            "TypeError: Cannot read properties of null (reading 'preferred_username')".to_string(),
        );
    }
    for key in ["preferred_username", "email", "name", "given_name", "sub"] {
        if let Some(v) = js_get(&payload, key).filter(js_truthy) {
            return Ok(v);
        }
    }
    Ok(Value::String("OIDC user".to_string()))
}

pub fn pick_oidc_email_value(payload: serde_json::Value) -> Result<serde_json::Value, String> {
    let payload = default_empty_object(payload);
    if payload.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'email')".to_string());
    }
    match js_get(&payload, "email") {
        Some(v) if js_truthy(&v) => Ok(v),
        _ => Ok(Value::String(String::new())),
    }
}

// ---------------------------------------------------------------------------
// saml.js
// ---------------------------------------------------------------------------

pub fn format_x509_certificate(cert_str: String) -> Result<String, String> {
    if cert_str.is_empty() {
        return Ok(String::new());
    }
    // Strip PEM armor (case-insensitive), then every char outside the base64
    // alphabet. Both steps are ASCII-only so byte ops are exact.
    let armor = regex::Regex::new(r"(?i)-----BEGIN CERTIFICATE-----|-----END CERTIFICATE-----")
        .map_err(|e| e.to_string())?;
    let stripped = armor.replace_all(&cert_str, "");
    let mut clean = String::with_capacity(stripped.len());
    for c in stripped.chars() {
        if c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=' {
            clean.push(c);
        }
    }
    if clean.is_empty() {
        return Ok(String::new());
    }
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for (i, chunk) in clean.as_bytes().chunks(64).enumerate() {
        if i > 0 {
            out.push('\n');
        }
        // INFALLIBLE: `clean` only holds ASCII.
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
    }
    out.push_str("\n-----END CERTIFICATE-----");
    Ok(out)
}

pub fn is_saml_configured_value(settings: serde_json::Value) -> Result<bool, String> {
    let entry = js_get(&settings, "samlEntryPoint");
    let cert = js_get(&settings, "samlCert");
    Ok(entry.as_ref().is_some_and(js_truthy) && cert.as_ref().is_some_and(js_truthy))
}

/// Reads settings from the default store and returns
/// `{ configured, settings }`. `get_saml_runtime_config_with_store`
/// is the injection entry point (tests / server-owned store).
pub async fn get_saml_runtime_config() -> Result<serde_json::Value, String> {
    let store = openproxy_db::sqlite_store::SqliteStore::open(&default_db_path())?;
    get_saml_runtime_config_with_store(&store).await
}

/// `getSamlRuntimeConfig` over an injected store.
pub async fn get_saml_runtime_config_with_store(
    store: &openproxy_db::sqlite_store::SqliteStore,
) -> Result<serde_json::Value, String> {
    get_saml_runtime_config_from_settings(store.get_settings()?)
}

/// `getSamlRuntimeConfig` over already-read settings.
pub fn get_saml_runtime_config_from_settings(
    settings: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let configured = is_saml_configured_value(settings.clone())?;
    Ok(json!({ "configured": configured, "settings": settings }))
}

/// The oracle's dummy fallback cert. Kept only as a
/// named reference to the oracle literal: never emitted —
/// the server generates/persists a real SP cert
/// (`auth_extra_routes::saml_sp_identity`) and metadata generation
/// here errors instead of substituting the dummy.
#[deprecated(note = "oracle dummy cert; never emit — generate a real SP cert")]
pub const SAML_DUMMY_FALLBACK_CERT: &str =
    "-----BEGIN CERTIFICATE-----\nMIIC...DUMMY...\n-----END CERTIFICATE-----";

/// There is no `@node-saml/node-saml` in Rust (no SAML crate in the
/// workspace `Cargo.lock`), so the "instance" is the exact
/// configuration object `new SAML({...})` receives — entry point,
/// issuer, certs, callback URL and the security defaults. That is
/// AuthnRequest generation/signing and IdP response validation live
/// in the server/auth crates, not in this config object.
pub fn create_saml_instance_value(
    settings: serde_json::Value,
    origin: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let cert_raw = js_get(&settings, "samlCert")
        .map(|v| js_to_string(&v))
        .unwrap_or_default();
    let idp_cert = format_x509_certificate(cert_raw)?;
    // SP cert: operator-configured `samlSpCert` wins; the oracle
    // reused the IdP cert as `cert` — keep that only when no SP cert
    // is configured, and never substitute the dummy cert.
    let sp_raw = js_get(&settings, "samlSpCert")
        .map(|v| js_to_string(&v))
        .unwrap_or_default();
    let sp_formatted = format_x509_certificate(sp_raw)?;
    let cert = if sp_formatted.is_empty() {
        idp_cert.clone()
    } else {
        sp_formatted
    };
    let entry_point = js_get(&settings, "samlEntryPoint")
        .filter(js_truthy)
        .map(|v| js_to_string(&v))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://example.com/sso".to_string());
    let issuer = js_get(&settings, "samlIssuer")
        .filter(js_truthy)
        .map(|v| js_to_string(&v))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "urn:9router:sp".to_string());
    let origin_str = js_to_string(&origin);
    Ok(json!({
        "entryPoint": entry_point,
        "issuer": issuer,
        "idpCert": idp_cert,
        "cert": cert,
        "callbackUrl": format!("{origin_str}/api/auth/saml/acs"),
        "acceptedClockSkewMs": 60000,
        "wantAssertionsSigned": true,
        "validateInResponseTo": "never",
        "requestIdExpirationMs": 28800000,
    }))
}

/// XML-escape for attribute values in generated SAML metadata.
fn xml_escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// Port of `generateSamlMetadata`:
/// standard SAML 2.0 SP metadata built from the same inputs
/// `@node-saml`'s `generateServiceProviderMetadata()` uses —
/// `entityID` = the SP issuer, the POST assertion-consumer service
/// at `<origin>/api/auth/saml/acs`, and the (PEM-armor-stripped) SP
/// certificate. The exact `@node-saml` serialization is not pinned
/// (no node-saml in this workspace to diff against); the document
/// carries the same entityID, ACS URL and certificate.
pub fn generate_saml_metadata_value(
    origin: String,
    settings: serde_json::Value,
) -> Result<String, String> {
    let cfg = create_saml_instance_value(settings, Value::String(origin))?;
    let entity_id = cfg
        .get("issuer")
        .and_then(Value::as_str)
        .unwrap_or("urn:9router:sp");
    let acs = cfg
        .get("callbackUrl")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let cert_body: String = cfg
        .get("cert")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .replace("-----BEGIN CERTIFICATE-----", "")
        .replace("-----END CERTIFICATE-----", "")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if cert_body.is_empty() {
        return Err(
            "No SAML SP certificate configured (samlSpCert); the server route generates and persists one instead of emitting the oracle dummy cert"
                .to_string(),
        );
    }
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <EntityDescriptor xmlns=\"urn:oasis:names:tc:SAML:2.0:metadata\" xmlns:ds=\"http://www.w3.org/2000/09/xmldsig#\" entityID=\"{entity}\">\n\
         <SPSSODescriptor AuthnRequestsSigned=\"false\" WantAssertionsSigned=\"true\" protocolSupportEnumeration=\"urn:oasis:names:tc:SAML:2.0:protocol\">\n\
         <KeyDescriptor use=\"signing\"><ds:KeyInfo><ds:X509Data><ds:X509Certificate>{cert}</ds:X509Certificate></ds:X509Data></ds:KeyInfo></KeyDescriptor>\n\
         <KeyDescriptor use=\"encryption\"><ds:KeyInfo><ds:X509Data><ds:X509Certificate>{cert}</ds:X509Certificate></ds:X509Data></ds:KeyInfo></KeyDescriptor>\n\
         <NameIDFormat>urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress</NameIDFormat>\n\
         <AssertionConsumerService Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" Location=\"{acs}\" index=\"1\"/>\n\
         </SPSSODescriptor>\n\
         </EntityDescriptor>",
        entity = xml_escape_attr(entity_id),
        acs = xml_escape_attr(acs),
        cert = cert_body,
    ))
}

/// `Array.isArray(val) ? val[0] : String(val)` — the raw picked value (may be
/// `undefined`, a number, a function marker, …), exactly as JS returns it.
fn pick_value(val: &Value) -> Value {
    if let Value::Array(a) = val {
        a.first()
            .cloned()
            .map(|x| {
                if is_undef(&x) {
                    js_values::js::undefined()
                } else {
                    x
                }
            })
            .unwrap_or_else(js_values::js::undefined)
    } else {
        Value::String(js_to_string(val))
    }
}

/// Shared claim scan for `pickSamlEmail` and the `pickSamlDisplayName`
/// fallback. `profile`/`settings` are the default-normalized values.
fn saml_pick_email(profile: &Value, settings: &Value) -> Result<Value, String> {
    if settings.is_null() {
        return Err(
            "TypeError: Cannot read properties of null (reading 'samlAttributeEmail')".into(),
        );
    }
    // 1. Configured custom attribute — `profile[customAttr]` uses the dynamic
    //    key, so prototype members are reachable.
    if let Some(attr) = js_get(settings, "samlAttributeEmail").filter(js_truthy)
        && let Some(val) = js_get(profile, &js_to_string(&attr)).filter(js_truthy)
    {
        return Ok(pick_value(&val));
    }
    // 2. Common email claims.
    const EMAIL_KEYS: [&str; 9] = [
        "email",
        "emailAddress",
        "mail",
        "nameID",
        "nameId",
        "upn",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/emailaddress",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/nameidentifier",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/upn",
    ];
    for key in EMAIL_KEYS {
        if let Some(val) = js_get(profile, key).filter(js_truthy) {
            return Ok(pick_value(&val));
        }
    }
    // 3. `profile.attributes` fallback.
    if let Some(attrs) = js_get(profile, "attributes").filter(js_truthy) {
        for key in EMAIL_KEYS {
            if let Some(val) = js_get(&attrs, key).filter(js_truthy) {
                return Ok(pick_value(&val));
            }
        }
    }
    Ok(Value::String(String::new()))
}

pub fn pick_saml_email_value(
    profile: serde_json::Value,
    settings: serde_json::Value,
) -> Result<Value, String> {
    let profile = default_empty_object(profile);
    if !js_truthy(&profile) {
        return Ok(Value::String(String::new()));
    }
    let settings = default_empty_object(settings);
    saml_pick_email(&profile, &settings)
}

pub fn pick_saml_display_name_value(
    profile: serde_json::Value,
    settings: serde_json::Value,
) -> Result<Value, String> {
    let profile = default_empty_object(profile);
    if !js_truthy(&profile) {
        return Ok(Value::String(String::new()));
    }
    let settings = default_empty_object(settings);
    if settings.is_null() {
        return Err(
            "TypeError: Cannot read properties of null (reading 'samlAttributeName')".into(),
        );
    }

    // 1. Configured custom attribute.
    if let Some(attr) = js_get(&settings, "samlAttributeName").filter(js_truthy)
        && let Some(val) = js_get(&profile, &js_to_string(&attr)).filter(js_truthy)
    {
        return Ok(pick_value(&val));
    }
    // 2. Common name claims.
    const NAME_KEYS: [&str; 6] = [
        "displayName",
        "name",
        "cn",
        "commonName",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/name",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/givenname",
    ];
    for key in NAME_KEYS {
        if let Some(val) = js_get(&profile, key).filter(js_truthy) {
            return Ok(pick_value(&val));
        }
    }
    // 3. `profile.givenName || profile.sn || profile.surname` gate, then
    //    `${givenName || ""} ${sn || surname || ""}`.trim().
    let any_name_part = ["givenName", "sn", "surname"]
        .iter()
        .any(|k| js_get(&profile, k).as_ref().is_some_and(js_truthy));
    if any_name_part {
        let pick = |keys: &[&str]| -> Value {
            for k in keys {
                if let Some(v) = js_get(&profile, k).filter(js_truthy) {
                    return v;
                }
            }
            Value::String(String::new())
        };
        let given = pick(&["givenName"]);
        let surname = pick(&["sn", "surname"]);
        let combined = format!("{} {}", js_to_string(&given), js_to_string(&surname))
            .trim()
            .to_string();
        if !combined.is_empty() {
            return Ok(Value::String(combined));
        }
    }
    // 4. Fallback to email — same normalized args.
    saml_pick_email(&profile, &settings)
}

// JS-semantics scaffold. Typed API delegates to the graduated
// plain dependency (`port.rs` uses `js_values::js` helpers).
// Rate-limit helpers `checkLock`/`recordFail` keep the JS module-level
// attempt map in-process (see the loginLimiter section above).

/// `isOidcConfigured(settings)`.
pub fn is_oidc_configured(settings: &Value) -> Result<Value, String> {
    is_oidc_configured_value(settings.clone())
}

/// `buildOidcAuthorizationUrl(arg0)`.
pub fn build_oidc_authorization_url(arg0: &Value) -> Result<Value, String> {
    build_oidc_authorization_url_value(arg0.clone())
}

/// `pickOidcDisplayName(payload)`.
pub fn pick_oidc_display_name(payload: &Value) -> Result<Value, String> {
    pick_oidc_display_name_value(payload.clone())
}

/// `pickOidcEmail(payload)`.
pub fn pick_oidc_email(payload: &Value) -> Result<Value, String> {
    pick_oidc_email_value(payload.clone())
}

/// `isSamlConfigured(settings)`.
pub fn is_saml_configured(settings: &Value) -> Result<bool, String> {
    is_saml_configured_value(settings.clone())
}

/// `pickSamlEmail(profile, settings)`.
pub fn pick_saml_email(profile: &Value, settings: &Value) -> Result<Value, String> {
    pick_saml_email_value(profile.clone(), settings.clone())
}

/// `pickSamlDisplayName(profile, settings)`.
pub fn pick_saml_display_name(profile: &Value, settings: &Value) -> Result<Value, String> {
    pick_saml_display_name_value(profile.clone(), settings.clone())
}

/// `createSamlInstance(settings, origin)` — no corpus rows; via ``.
pub fn create_saml_instance(settings: &Value, origin: &Value) -> Result<Value, String> {
    create_saml_instance_value(settings.clone(), origin.clone())
}

/// `generateSamlMetadata(origin, settings)` — no corpus rows; via ``.
pub fn generate_saml_metadata(origin: String, settings: &Value) -> Result<String, String> {
    generate_saml_metadata_value(origin, settings.clone())
}

// ---------------------------------------------------------------------------
// dashboardGuard.js — route classification tables + pure predicates.
// The axum guard layer (crates/server) applies these in order:
// local-only -> always-protected -> public-LLM -> /api deny-by-default
// -> /dashboard page gate.
// ---------------------------------------------------------------------------

/// `PUBLIC_API_PATHS` — no auth required.
pub const PUBLIC_API_PATHS: &[&str] = &[
    "/api/health",
    "/api/init",
    "/api/locale",
    "/api/auth/login",
    "/api/auth/logout",
    "/api/auth/status",
    "/api/auth/oidc",
    "/api/auth/saml",
    "/api/version",
    "/api/settings/require-login",
    // Static provider/model metadata; web catalogStore auto-loads it
    // on module import (pre-login pages included), no secrets in payload.
    "/api/catalog",
];

/// `PUBLIC_PREFIXES` — LLM API endpoints with their own API key auth.
pub const PUBLIC_PREFIXES: &[&str] = &[
    "/v1",
    "/v1beta",
    "/api/v1",
    "/api/v1beta",
    "/codex",
    "/responses",
];

/// `ALWAYS_PROTECTED` — valid JWT or CLI token regardless of settings.
pub const ALWAYS_PROTECTED: &[&str] = &[
    "/api/shutdown",
    "/api/settings/database",
    "/api/version/shutdown",
    "/api/version/update",
    "/api/oauth/cursor/auto-import",
    "/api/oauth/kiro/auto-import",
    "/api/oauth/zed/auto-import",
    "/api/oauth/minimax-code/lease",
    "/api/oauth/minimax-code-global/lease",
];

/// `LOCAL_ONLY_PATHS` — spawn-capable / host-secret routes.
pub const LOCAL_ONLY_PATHS: &[&str] = &[
    "/api/cli-tools/cowork-settings",
    "/api/cli-tools/antigravity-mitm",
    "/api/mcp/",
    "/api/tunnel/tailscale-install",
    "/api/tunnel/tailscale-enable",
    "/api/tunnel/tailscale-disable",
    "/api/tunnel/tailscale-check",
    "/api/tunnel/enable",
    "/api/tunnel/disable",
    "/api/oauth/cursor/auto-import",
    "/api/oauth/kiro/auto-import",
    "/api/oauth/zed/auto-import",
    "/api/oauth/minimax-code/lease",
    "/api/oauth/minimax-code-global/lease",
    "/api/auth/reset-password",
    "/api/headroom/start",
    "/api/headroom/stop",
    "/api/headroom/proxy",
];

/// `isPublicLlmApi(pathname)`: exact or `${prefix}/…`.
pub fn is_public_llm_api(pathname: &str) -> bool {
    PUBLIC_PREFIXES
        .iter()
        .any(|p| pathname == *p || pathname.starts_with(&format!("{p}/")))
}

/// `isPublicApi(pathname)`: public LLM api, or allow-listed path/prefix.
pub fn is_public_api(pathname: &str) -> bool {
    if is_public_llm_api(pathname) {
        return true;
    }
    PUBLIC_API_PATHS
        .iter()
        .any(|p| pathname == *p || pathname.starts_with(&format!("{p}/")))
}

/// `extractApiKey(request)`: the
/// Authorization spelling first, then `x-api-key`, `x-goog-api-key`,
/// else the `key` query param. A `Bearer ` prefix returns the
/// remainder immediately — even when empty (`Bearer ` yields
/// `Some("")` and `x-api-key` is NOT consulted; callers treat `""`
/// as missing, matching JS `!apiKey`). The later spellings fall
/// through when empty (JS `if (header)` / `|| null`).
pub fn extract_api_key(
    authorization: Option<&str>,
    x_api_key: Option<&str>,
    x_goog_api_key: Option<&str>,
    query_key: Option<&str>,
) -> Option<String> {
    if let Some(auth) = authorization
        && let Some(rest) = auth.strip_prefix("Bearer ")
    {
        return Some(rest.to_string());
    }
    for cand in [x_api_key, x_goog_api_key, query_key] {
        if let Some(v) = cand
            && !v.is_empty()
        {
            return Some(v.to_string());
        }
    }
    None
}

#[cfg(test)]
mod extract_api_key_tests {
    use super::extract_api_key;

    #[test]
    fn empty_bearer_stops_like_oracle() {
        // dashboardGuard.js:147: `Bearer ` returns "" immediately;
        // x-api-key / query are not consulted.
        assert_eq!(
            extract_api_key(Some("Bearer "), Some("sk-x"), None, Some("sk-q")),
            Some(String::new())
        );
        assert_eq!(
            extract_api_key(Some("Bearer sk-1"), Some("sk-x"), None, None),
            Some("sk-1".to_string())
        );
        // Later spellings fall through when empty.
        assert_eq!(
            extract_api_key(None, Some(""), Some("sk-g"), Some("sk-q")),
            Some("sk-g".to_string())
        );
        assert_eq!(extract_api_key(None, Some(""), None, Some("")), None);
        assert_eq!(extract_api_key(Some("Basic abc"), None, None, None), None);
    }
}

/// `getConsistentMachineId("9r-cli-auth")` CLI token (dashboardGuard):
/// sha256 over the persisted raw machine id with the CLI salt (and the
/// persisted cli-secret extra — see `consistent_machine_id` in the db
/// crate for the default-salt branch; here the env-salt form with no
/// extra secret, matching processes that never rotated the salt file).
pub fn cli_token_for_raw(raw_machine_id: &str) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(format!("{raw_machine_id}9r-cli-auth").as_bytes());
    digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()[..16]
        .to_string()
}

#[cfg(test)]
mod lockout_tests {
    use super::*;

    #[test]
    fn lockout_progression_and_clear_cookie() {
        let ip = |s: &str| Value::String(s.to_string());
        assert_eq!(
            check_lock(ip("lockout-test-a")).unwrap(),
            json!({"locked": false})
        );
        for expected in [4, 3, 2, 1] {
            assert_eq!(
                record_fail(ip("lockout-test-a")).unwrap(),
                json!({"remainingBeforeLock": expected})
            );
        }
        // 5th fail locks for the first step (30s) and resets the counter.
        assert_eq!(
            record_fail(ip("lockout-test-a")).unwrap(),
            json!({"remainingBeforeLock": 5})
        );
        let lock = check_lock(ip("lockout-test-a")).unwrap();
        assert_eq!(lock["locked"], json!(true));
        let retry = lock["retryAfter"].as_i64().unwrap();
        assert!((1..=30).contains(&retry), "retryAfter={retry}");
        // A different ip has its own bucket.
        assert_eq!(
            check_lock(ip("lockout-test-b")).unwrap(),
            json!({"locked": false})
        );
        // clearDashboardAuthCookie shaping: object key + array entry.
        let mut store = json!({"auth_token": "x", "other": "y"});
        clear_dashboard_auth_cookie(&mut store).unwrap();
        assert_eq!(store, json!({"other": "y"}));
        let mut arr = json!([{"name": "auth_token"}, {"name": "keep"}]);
        clear_dashboard_auth_cookie(&mut arr).unwrap();
        assert_eq!(arr, json!([{"name": "keep"}]));
    }

    #[test]
    fn login_buckets_are_bounded_and_locked_buckets_survive_prune() {
        let now = 10_000_000i64;
        let mut map: std::collections::HashMap<String, LoginAttempt> =
            std::collections::HashMap::new();
        // One actively locked bucket (oldest), the rest unlocked.
        map.insert(
            "locked".into(),
            LoginAttempt {
                fails: 0,
                lock_until: now + 60_000,
                lock_level: 1,
                last_fail_at: now - 1_000,
            },
        );
        for i in 0..20 {
            map.insert(
                format!("ip-{i}"),
                LoginAttempt {
                    fails: 1,
                    lock_until: 0,
                    lock_level: 0,
                    last_fail_at: now - 500 + i,
                },
            );
        }
        prune_login_buckets(&mut map, now, 10);
        assert!(map.len() < 10, "len {}", map.len());
        assert!(map.contains_key("locked"), "locked bucket evicted");
        // Window-expired entries are swept before any eviction.
        let mut stale: std::collections::HashMap<String, LoginAttempt> =
            std::collections::HashMap::new();
        for i in 0..20 {
            stale.insert(
                format!("old-{i}"),
                LoginAttempt {
                    fails: 1,
                    lock_until: 0,
                    lock_level: 0,
                    last_fail_at: now - FAIL_WINDOW_MS - 1,
                },
            );
        }
        prune_login_buckets(&mut stale, now, 10);
        assert!(stale.is_empty());
    }

    #[test]
    fn jwt_secret_material_is_csprng_shaped_and_unique() {
        let a = random_hex_bytes(32);
        let b = random_hex_bytes(32);
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn constant_time_eq_and_peer_ip_helpers() {
        assert!(constant_time_eq("token", "token"));
        assert!(!constant_time_eq("token", "tokem"));
        assert!(!constant_time_eq("token", "token2"));
        assert_eq!(client_ip_from_peer("192.0.2.1"), "192.0.2.1");
        assert_eq!(client_ip_from_peer(""), "unknown");
    }
}
