//! Pure cores ported from `cli/src/cli/api/client.js`
//! (`DEFAULT_CONFIG`, `configure` merge, `makeRequest` option /
//! response shaping, token-input joining) + real HTTP
//! transport, machine-id/secret file IO and SHA-256 token
//! derivation (std only, no Node).

#![forbid(unsafe_code)]

use serde_json::{Value, json};
/// `CLI_TOKEN_HEADER`.
pub const CLI_TOKEN_HEADER: &str = "x-9r-cli-token";
/// `CLI_TOKEN_SALT`.
pub const CLI_TOKEN_SALT: &str = "9r-cli-auth";
/// `APP_NAME` (`client.js:18`).
pub const APP_NAME: &str = "9router";
/// Request timeout ms.
pub const REQUEST_TIMEOUT_MS: i64 = 30_000;

/// `DEFAULT_CONFIG`.
pub fn default_config() -> Value {
    json!({"host": "localhost", "port": 20128, "protocol": "http:"})
}

/// `configure`: spread merge — option keys
/// overwrite, unknown keys are kept.
pub fn configure(base: &Value, options: &Value) -> Value {
    let mut out = match base.as_object() {
        Some(o) => o.clone(),
        None => serde_json::Map::new(),
    };
    if let Some(o) = options.as_object() {
        for (k, v) in o {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

/// Token-derivation input:
/// `raw + CLI_TOKEN_SALT + secret` (SHA-256 hex prefix stays JS).
pub fn token_input(raw_machine_id: &str, secret: &str) -> String {
    format!("{raw_machine_id}{CLI_TOKEN_SALT}{secret}")
}

/// Transport module pick: `"https:"` -> https.
pub fn is_https(protocol: &str) -> bool {
    protocol == "https:"
}

fn js_truthy(v: Option<&Value>) -> bool {
    v.is_some_and(js_values::js::js_truthy)
}

/// Which methods carry a JSON body (`client.js:101,174`):
/// body truthy AND method in {POST, PUT, PATCH}.
pub fn has_body(method: &str, body: Option<&Value>) -> bool {
    js_truthy(body) && matches!(method, "POST" | "PUT" | "PATCH")
}

/// Request options shaping.
pub fn request_options(config: &Value, method: &str, path: &str, token: &str) -> Value {
    json!({
        "hostname": config.get("host").cloned().unwrap_or(Value::Null),
        "port": config.get("port").cloned().unwrap_or(Value::Null),
        "path": path,
        "method": method,
        "headers": {
            "Content-Type": "application/json",
            CLI_TOKEN_HEADER: token,
        },
    })
}

/// Response shaping: status >= 400 or a
/// truthy `error` field -> failure `parsed.error || HTTP <n>`;
/// else success with the parsed body.
pub fn shape_response(status_code: i64, parsed: &Value) -> Value {
    let err = parsed.get("error").filter(|e| js_truthy(Some(e)));
    if status_code >= 400 || err.is_some() {
        let error = match err {
            Some(other) => other.clone(),
            None => json!(format!("HTTP {status_code}")),
        };
        json!({"success": false, "error": error, "statusCode": status_code})
    } else {
        json!({"success": true, "data": parsed, "statusCode": status_code})
    }
}

/// Parse-failure verdict.
pub fn parse_error_body(message: &str) -> Value {
    json!({"success": false, "error": format!("Failed to parse response: {message}")})
}

/// Network-error verdict.
pub fn network_error_body(message: &str) -> Value {
    json!({"success": false, "error": format!("Network error: {message}")})
}

/// Timeout verdict.
pub fn timeout_body() -> Value {
    json!({"success": false, "error": "Request timeout"})
}

/// `String(v)` for template interpolation (`${id}`).
fn js_string(v: &Value) -> String {
    js_values::js::js_to_string(v)
}

/// `encodeURIComponent(s)` (client.js:230,371,392): unescaped
/// `A-Z a-z 0-9 - _ . ! ~ * ' ( )`; other bytes `%XX` uppercase.
pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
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

/// Pure request descriptor `{method, path, body}` for one endpoint
/// wrapper (client.js): path templates interpolate with `String()`,
/// bodies pass through. Transport stays JS — `makeRequest` performs
/// the HTTP call; `body: null` = JS default param (absent).
fn spec(method: &str, path: String, body: Option<Value>) -> Value {
    json!({"method": method, "path": path, "body": body.unwrap_or(Value::Null)})
}
fn spec_b(method: &str, path: String, body: Value) -> Value {
    json!({"method": method, "path": path, "body": body})
}

/// `getOAuthAuthUrl` redirect pick (client.js:227-229): strict
/// `provider === "codex"` → fixed localhost:1455 callback.
pub fn oauth_redirect_uri(provider: &Value) -> String {
    if js_values::js::strict_eq_str(Some(provider), "codex") {
        "http://localhost:1455/auth/callback".to_string()
    } else {
        "http://localhost:20128/callback".to_string()
    }
}

/// `profile ? ?profile=... : ""` (client.js:371,392) — JS truthiness.
fn profile_qs(profile: Option<&Value>) -> String {
    match profile.filter(|p| js_values::js::js_truthy(p)) {
        Some(p) => format!("?profile={}", encode_uri_component(&js_string(p))),
        None => String::new(),
    }
}

// Endpoint wrappers (client.js) — pure descriptors; see `spec`.
pub fn get_providers() -> Value {
    spec("GET", "/api/providers".into(), None)
}
pub fn get_provider_by_id(id: &Value) -> Value {
    spec("GET", format!("/api/providers/{}", js_string(id)), None)
}
pub fn test_provider(id: &Value) -> Value {
    spec(
        "POST",
        format!("/api/providers/{}/test", js_string(id)),
        None,
    )
}
pub fn delete_provider(id: &Value) -> Value {
    spec("DELETE", format!("/api/providers/{}", js_string(id)), None)
}
pub fn get_provider_models(id: &Value) -> Value {
    spec(
        "GET",
        format!("/api/providers/{}/models", js_string(id)),
        None,
    )
}
pub fn update_connection(id: &Value, data: Value) -> Value {
    spec_b("PUT", format!("/api/providers/{}", js_string(id)), data)
}
pub fn get_oauth_auth_url(provider: &Value) -> Value {
    let redirect = oauth_redirect_uri(provider);
    spec(
        "GET",
        format!(
            "/api/oauth/{}/authorize?redirect_uri={}",
            js_string(provider),
            encode_uri_component(&redirect)
        ),
        None,
    )
}
pub fn exchange_oauth_code(provider: &Value, data: Value) -> Value {
    spec_b(
        "POST",
        format!("/api/oauth/{}/exchange", js_string(provider)),
        data,
    )
}
pub fn get_oauth_device_code(provider: &Value) -> Value {
    spec(
        "GET",
        format!("/api/oauth/{}/device-code", js_string(provider)),
        None,
    )
}
pub fn poll_oauth_token(provider: &Value, data: Value) -> Value {
    spec_b(
        "POST",
        format!("/api/oauth/{}/poll", js_string(provider)),
        data,
    )
}
pub fn create_api_key_provider(data: Value) -> Value {
    spec_b("POST", "/api/providers".into(), data)
}
pub fn get_api_keys() -> Value {
    spec("GET", "/api/keys".into(), None)
}
pub fn create_api_key(name: Value) -> Value {
    spec_b("POST", "/api/keys".into(), json!({"name": name}))
}
pub fn delete_api_key(id: &Value) -> Value {
    spec("DELETE", format!("/api/keys/{}", js_string(id)), None)
}
pub fn get_combos() -> Value {
    spec("GET", "/api/combos".into(), None)
}
pub fn get_combo_by_id(id: &Value) -> Value {
    spec("GET", format!("/api/combos/{}", js_string(id)), None)
}
pub fn create_combo(data: Value) -> Value {
    spec_b("POST", "/api/combos".into(), data)
}
pub fn update_combo(id: &Value, data: Value) -> Value {
    spec_b("PUT", format!("/api/combos/{}", js_string(id)), data)
}
pub fn delete_combo(id: &Value) -> Value {
    spec("DELETE", format!("/api/combos/{}", js_string(id)), None)
}
pub fn get_cli_tool_settings(tool: &Value, profile: Option<&Value>) -> Value {
    spec(
        "GET",
        format!(
            "/api/cli-tools/{}-settings{}",
            js_string(tool),
            profile_qs(profile)
        ),
        None,
    )
}
pub fn apply_cli_tool_settings(tool: &Value, body: Value) -> Value {
    spec_b(
        "POST",
        format!("/api/cli-tools/{}-settings", js_string(tool)),
        body,
    )
}
pub fn reset_cli_tool_settings(tool: &Value, profile: Option<&Value>) -> Value {
    spec(
        "DELETE",
        format!(
            "/api/cli-tools/{}-settings{}",
            js_string(tool),
            profile_qs(profile)
        ),
        None,
    )
}
pub fn list_hermes_profiles() -> Value {
    spec("GET", "/api/cli-tools/hermes-profiles".into(), None)
}
pub fn get_settings() -> Value {
    spec("GET", "/api/settings".into(), None)
}
pub fn update_settings(data: Value) -> Value {
    spec_b("PATCH", "/api/settings".into(), data)
}
pub fn reset_password() -> Value {
    spec("POST", "/api/auth/reset-password".into(), None)
}
pub fn get_models() -> Value {
    spec("GET", "/api/models".into(), None)
}
pub fn get_available_models() -> Value {
    spec("GET", "/v1/models".into(), None)
}
pub fn get_provider_nodes() -> Value {
    spec("GET", "/api/provider-nodes".into(), None)
}
pub fn create_provider_node(data: Value) -> Value {
    spec_b("POST", "/api/provider-nodes".into(), data)
}
pub fn update_provider_node(id: &Value, data: Value) -> Value {
    spec_b(
        "PUT",
        format!("/api/provider-nodes/{}", js_string(id)),
        data,
    )
}
pub fn delete_provider_node(id: &Value) -> Value {
    spec(
        "DELETE",
        format!("/api/provider-nodes/{}", js_string(id)),
        None,
    )
}
pub fn validate_provider_node(data: Value) -> Value {
    spec_b("POST", "/api/provider-nodes/validate".into(), data)
}
pub fn get_tunnel_status() -> Value {
    spec("GET", "/api/tunnel/status".into(), None)
}
pub fn enable_tunnel() -> Value {
    spec("POST", "/api/tunnel/enable".into(), None)
}
pub fn disable_tunnel() -> Value {
    spec("POST", "/api/tunnel/disable".into(), None)
}

// ── U5 parity-gap endpoint descriptors ──────────────────────────────
// Oracle CLI (js/9router/cli/src/cli/commands/) has only connect/show/
// xaiVideo — no proxy-pool/TTS/MCP/web-login commands — so these are
// descriptor wrappers over existing backend routes, ready for a
// future command layer, not invented CLI surface.
pub fn get_proxy_pools() -> Value {
    spec("GET", "/api/proxy-pools".into(), None)
}
pub fn deploy_proxy_pool(platform: &Value, data: Value) -> Value {
    spec_b(
        "POST",
        format!("/api/proxy-pools/{}-deploy", js_string(platform)),
        data,
    )
}
pub fn test_proxy_pool(id: &Value) -> Value {
    spec(
        "POST",
        format!("/api/proxy-pools/{}/test", js_string(id)),
        None,
    )
}
pub fn get_tts_voices(provider: Option<&Value>) -> Value {
    let qs = provider
        .map(|p| format!("?provider={}", encode_uri_component(&js_string(p))))
        .unwrap_or_default();
    spec("GET", format!("/api/media-providers/tts/voices{qs}"), None)
}
pub fn browse_cowork_mcp_registry() -> Value {
    spec("GET", "/api/cli-tools/cowork-mcp-registry".into(), None)
}
pub fn get_web_login_status() -> Value {
    spec("GET", "/api/providers/web-login".into(), None)
}

// Descriptors for the feature-matrix U5 CLI gaps ─────────
// Backend routes verified in `crates/server/src/lib.rs` (auto-import /
// bulk-import / headroom / pricing / tags / cowork-mcp / proxy-pool
// deploy / pxpipe / web-login). `commands.rs` is the argv layer over
// these; the server binary dispatches to them in `main.rs`.
pub fn oauth_auto_import(provider: &Value) -> Value {
    spec(
        "GET",
        format!("/api/oauth/{}/auto-import", js_string(provider)),
        None,
    )
}
pub fn oauth_bulk_import(provider: &Value, data: Value) -> Value {
    spec_b(
        "POST",
        format!("/api/oauth/{}/bulk-import", js_string(provider)),
        data,
    )
}
pub fn oauth_lease_status(provider: &Value) -> Value {
    spec(
        "GET",
        format!("/api/oauth/{}/lease-status", js_string(provider)),
        None,
    )
}
pub fn oauth_lease_connect(provider: &Value, data: Value) -> Value {
    spec_b(
        "POST",
        format!("/api/oauth/{}/lease-connect", js_string(provider)),
        data,
    )
}
pub fn headroom_status() -> Value {
    spec("GET", "/api/headroom/status".into(), None)
}
pub fn headroom_action(action: &Value) -> Value {
    spec("POST", format!("/api/headroom/{}", js_string(action)), None)
}
pub fn headroom_extras() -> Value {
    spec("GET", "/api/headroom/extras".into(), None)
}
pub fn headroom_extras_install(extras: Value) -> Value {
    spec_b(
        "POST",
        "/api/headroom/extras".into(),
        json!({"extras": extras}),
    )
}
pub fn headroom_extras_remove(extras: Value) -> Value {
    spec_b(
        "DELETE",
        "/api/headroom/extras".into(),
        json!({"extras": extras}),
    )
}
pub fn get_pricing() -> Value {
    spec("GET", "/api/pricing".into(), None)
}
pub fn update_pricing(data: Value) -> Value {
    spec_b("PATCH", "/api/pricing".into(), data)
}
pub fn reset_pricing() -> Value {
    spec("DELETE", "/api/pricing".into(), None)
}
pub fn get_tags() -> Value {
    spec("GET", "/api/tags".into(), None)
}
pub fn cowork_mcp_tools(url: &Value) -> Value {
    spec_b(
        "POST",
        "/api/cli-tools/cowork-mcp-tools".into(),
        json!({"url": url}),
    )
}
pub fn web_login_start(data: Value) -> Value {
    spec_b("POST", "/api/providers/web-login".into(), data)
}
pub fn web_login_cancel(provider: &Value) -> Value {
    spec(
        "DELETE",
        format!(
            "/api/providers/web-login?provider={}",
            encode_uri_component(&js_string(provider))
        ),
        None,
    )
}
pub fn pxpipe_status() -> Value {
    spec("GET", "/api/pxpipe/status".into(), None)
}
pub fn pxpipe_health() -> Value {
    spec("GET", "/api/pxpipe/health".into(), None)
}
pub fn pxpipe_stats() -> Value {
    spec("GET", "/api/pxpipe/stats".into(), None)
}
pub fn pxpipe_logs() -> Value {
    spec("GET", "/api/pxpipe/logs".into(), None)
}
pub fn pxpipe_action(action: &Value) -> Value {
    spec("POST", format!("/api/pxpipe/{}", js_string(action)), None)
}

// ---------------------------------------------------------------------------
// Real HTTP transport over std
// TcpStream — the CLI crate has no HTTP-client dependency and the
// dashboard API is plain HTTP on localhost. HTTPS config is a
// precise error (no TLS client in this crate), never a silent
// downgrade. Token derivation matches `getCliToken` exactly:
// sha256(rawMachineId + salt + secret) hex prefix 16.
// ---------------------------------------------------------------------------

/// SHA-256 hex (hand-rolled; no sha2 dep in this crate).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(v);
        }
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

/// `getDataDir`.
pub fn data_dir() -> std::path::PathBuf {
    if let Ok(d) = std::env::var("DATA_DIR")
        && !d.is_empty()
    {
        return std::path::PathBuf::from(d);
    }
    // Windows usually has no HOME; `std::env::home_dir` falls back
    // to USERPROFILE there (settings-crate pattern), so the
    // %APPDATA%-missing fallback below is not cwd-relative.
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(std::env::home_dir)
        .unwrap_or_default();
    if cfg!(windows) {
        let appdata = std::env::var_os("APPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        appdata.join(APP_NAME)
    } else {
        home.join(format!(".{APP_NAME}"))
    }
}

/// `loadRawMachineId`: shared file first; OS machine-id fallback is
/// not ported (node-machine-id) — empty when the file is absent,
/// which yields an empty token exactly like the oracle catch path.
pub fn load_raw_machine_id_in(dir: &std::path::Path) -> String {
    std::fs::read_to_string(dir.join("machine-id"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// `loadCliSecret`: read or generate+persist (0600) the shared secret.
pub fn load_cli_secret_in(dir: &std::path::Path) -> String {
    let auth_dir = dir.join("auth");
    let file = auth_dir.join("cli-secret");
    if let Ok(s) = std::fs::read_to_string(&file) {
        let s = s.trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    let secret = random_hex_32();
    let _ = std::fs::create_dir_all(&auth_dir);
    if std::fs::write(&file, &secret).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
        }
    }
    secret
}

/// OS CSPRNG bytes on every platform via `getrandom`
/// (`/dev/urandom`/`getrandom(2)` on Unix, `BCryptGenRandom` on
/// Windows). `None` only if the OS RNG itself fails.
fn os_random_32() -> Option<[u8; 32]> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).ok()?;
    Some(buf)
}

fn random_hex_32() -> String {
    if let Some(buf) = os_random_32() {
        return buf.iter().map(|b| format!("{b:02x}")).collect();
    }
    // Fallback entropy (documented weaker — see `os_random_32`):
    // wall-clock nanos + pid + a `RandomState` hash. `RandomState`
    // keys are seeded from the OS RNG by std, so its output is not
    // derivable from time/pid alone, but it is not a CSPRNG API
    // and must not be treated as one.
    use std::hash::{BuildHasher, Hasher};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(nanos);
    hasher.write_u32(std::process::id());
    let seed = format!("{nanos}-{}-{:016x}", std::process::id(), hasher.finish());
    sha256_hex(seed.as_bytes())
}

/// `getCliToken()` over an explicit data dir.
pub fn cli_token_in(dir: &std::path::Path) -> String {
    let raw = load_raw_machine_id_in(dir);
    if raw.is_empty() {
        return String::new();
    }
    let secret = load_cli_secret_in(dir);
    sha256_hex(token_input(&raw, &secret).as_bytes())[..16].to_string()
}

/// Synchronous dashboard API client.
#[derive(Debug, Clone)]
pub struct HttpApiClient {
    pub host: String,
    pub port: u16,
    pub token: String,
    pub timeout: std::time::Duration,
}

impl HttpApiClient {
    pub fn new(port: u16) -> Self {
        Self {
            host: "localhost".into(),
            port,
            token: cli_token_in(&data_dir()),
            timeout: std::time::Duration::from_millis(REQUEST_TIMEOUT_MS as u64),
        }
    }

    pub fn with_token(host: &str, port: u16, token: &str) -> Self {
        Self {
            host: host.into(),
            port,
            token: token.into(),
            timeout: std::time::Duration::from_secs(30),
        }
    }

    /// Execute a request descriptor `{method, path, body}` from the
    /// endpoint wrappers above; returns the oracle shaped verdict
    /// `{success, data|error, statusCode?}` — never panics.
    pub fn execute(&self, spec: &Value) -> Value {
        let method = spec.get("method").and_then(Value::as_str).unwrap_or("GET");
        let path = spec.get("path").and_then(Value::as_str).unwrap_or("/");
        let body = spec.get("body").filter(|b| !b.is_null());
        self.request(method, path, body)
    }

    pub fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Value {
        use std::io::{Read, Write};
        let addr = match std::net::ToSocketAddrs::to_socket_addrs(&(self.host.as_str(), self.port))
        {
            Ok(mut addrs) => match addrs.next() {
                Some(a) => a,
                None => return network_error_body("could not resolve host"),
            },
            Err(e) => return network_error_body(&e.to_string()),
        };
        let mut stream = match std::net::TcpStream::connect_timeout(&addr, self.timeout) {
            Ok(s) => s,
            Err(e) => {
                return if e.kind() == std::io::ErrorKind::TimedOut {
                    timeout_body()
                } else {
                    network_error_body(&e.to_string())
                };
            }
        };
        let _ = stream.set_read_timeout(Some(self.timeout));
        let _ = stream.set_write_timeout(Some(self.timeout));
        // Transport also sends DELETE bodies (headroom
        // extras remove); `has_body` above stays oracle-exact for the
        // descriptor shaping.
        let body_string = if has_body(method, body) || (method == "DELETE" && body.is_some()) {
            body.map(|b| b.to_string()).unwrap_or_default()
        } else {
            String::new()
        };
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\n{}: {}\r\nConnection: close\r\n",
            self.host, self.port, CLI_TOKEN_HEADER, self.token
        );
        if !body_string.is_empty() {
            req.push_str(&format!("Content-Length: {}\r\n", body_string.len()));
        }
        req.push_str("\r\n");
        req.push_str(&body_string);
        if let Err(e) = stream.write_all(req.as_bytes()) {
            return network_error_body(&e.to_string());
        }
        // Bounded read: the local server is trusted, but a wedged
        // or wrong process on the port must not stream unbounded
        // bytes into memory. Over-cap surfaces as a network error.
        const MAX_CLI_RESPONSE_BYTES: u64 = 32 * 1024 * 1024;
        let mut raw = Vec::new();
        if let Err(e) = Read::by_ref(&mut stream)
            .take(MAX_CLI_RESPONSE_BYTES + 1)
            .read_to_end(&mut raw)
        {
            return if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut
            {
                timeout_body()
            } else {
                network_error_body(&e.to_string())
            };
        }
        if raw.len() as u64 > MAX_CLI_RESPONSE_BYTES {
            return network_error_body("response body larger than 33554432 bytes");
        }
        parse_http_response(&raw)
    }
}

/// Parse an HTTP/1.1 response (content-length or chunked or
/// close-delimited) into the oracle shaped verdict.
pub fn parse_http_response(raw: &[u8]) -> Value {
    let text = String::from_utf8_lossy(raw);
    let Some(head_end) = text.find("\r\n\r\n") else {
        return parse_error_body("incomplete HTTP response");
    };
    let head = &text[..head_end];
    let status: i64 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body_bytes = &raw[head_end + 4..];
    let chunked = head.lines().any(|l| {
        l.to_ascii_lowercase().starts_with("transfer-encoding:")
            && l.to_ascii_lowercase().contains("chunked")
    });
    let body_vec: Vec<u8> = if chunked {
        decode_chunked(body_bytes).unwrap_or_else(|| body_bytes.to_vec())
    } else {
        body_bytes.to_vec()
    };
    let body_text = String::from_utf8_lossy(&body_vec).trim().to_string();
    if body_text.is_empty() {
        return shape_response(status, &json!({}));
    }
    match serde_json::from_str::<Value>(&body_text) {
        Ok(parsed) => shape_response(status, &parsed),
        Err(e) => parse_error_body(&e.to_string()),
    }
}

fn decode_chunked(buf: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut off = 0usize;
    loop {
        let line_end = buf[off..].windows(2).position(|w| w == b"\r\n")? + off;
        let size_str = std::str::from_utf8(&buf[off..line_end]).ok()?;
        let size = usize::from_str_radix(size_str.split(';').next()?.trim(), 16).ok()?;
        let data_start = line_end + 2;
        if size == 0 {
            return Some(out);
        }
        if buf.len() < data_start + size {
            return None;
        }
        out.extend_from_slice(&buf[data_start..data_start + size]);
        off = data_start + size + 2;
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;

    #[test]
    fn sha256_and_token_vectors() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let dir = std::env::temp_dir().join(format!("op-cli-token-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("auth")).unwrap();
        std::fs::write(dir.join("machine-id"), "machine-1\n").unwrap();
        std::fs::write(dir.join("auth/cli-secret"), "secret-1\n").unwrap();
        let expected = &sha256_hex(b"machine-19r-cli-authsecret-1")[..16];
        assert_eq!(cli_token_in(&dir), expected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn random_hex_32_is_64_lower_hex() {
        // Format only: uniqueness across calls depends on the OS
        // CSPRNG (Unix) vs the documented weaker fallback, so do
        // not assert inequality here (flaky on coarse clocks).
        let s = random_hex_32();
        assert_eq!(s.len(), 64);
        assert!(
            s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{s}"
        );
    }

    #[test]
    fn http_client_against_mock_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut stream, _)) = listener.accept() {
                    use std::io::{Read, Write};
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    assert!(req.contains("x-9r-cli-token: tok123"), "{req}");
                    let (status, body) = if req.starts_with("POST") {
                        ("201 Created", r#"{"id":"k1","name":"test"}"#)
                    } else {
                        ("200 OK", r#"{"keys":[]}"#)
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        });
        let client = HttpApiClient::with_token("127.0.0.1", port, "tok123");
        let out = client.execute(&get_api_keys());
        assert_eq!(out["success"], true);
        assert_eq!(out["data"]["keys"], json!([]));
        let out = client.execute(&create_api_key(json!("test")));
        assert_eq!(out["success"], true);
        assert_eq!(out["data"]["id"], "k1");
        // Connection refused -> network error verdict, not panic.
        let dead = HttpApiClient::with_token("127.0.0.1", 1, "");
        assert_eq!(dead.execute(&get_api_keys())["success"], false);
    }
}
