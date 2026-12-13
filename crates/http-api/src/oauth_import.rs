// ===== `rust/api-oauth-codex-bulk-import` (micro-crate `api-oauth-codex-bulk-import`) =====
//! Pure input shaping ported from
//! `src/app/api/oauth/codex/bulk-import/route.js` (body
//! normalization, per-item strip/validate/defaults); the JWT
//! backfill (`extractCodexAccountInfo`) and DB write are
//! caller-supplied. `now_iso` replaces `new Date().toISOString()`.

use serde_json::{Map, Value, json};

fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// Body normalization (`route.js:31-47`): array | `{accounts}` |
/// single object; empty/non-object → `Err("No accounts provided")`.
pub fn normalize_accounts(body: &Value) -> Result<Vec<Value>, String> {
    let accounts: Option<Vec<Value>> = if body.is_array() {
        Some(body.as_array().unwrap().clone())
    } else if body.is_object() {
        match body.get("accounts") {
            Some(Value::Array(items)) => Some(items.clone()),
            _ => Some(vec![body.clone()]),
        }
    } else {
        None
    };
    match accounts {
        Some(v) if !v.is_empty() => Ok(v),
        _ => Err("No accounts provided".to_string()),
    }
}

/// Per-item shaping (`route.js:58-104`): strip server fields,
/// require string `accessToken`, apply defaults. `jwt_info` is the
/// `extractCodexAccountInfo` result the caller computed (or `null`).
/// `expiresAt` needs `now_ms` (JS `Date.now()`), passed in.
pub fn shape_codex_account(
    raw: &Value,
    jwt_info: Option<&Value>,
    now_ms: i64,
    now_iso: &str,
) -> Result<Value, String> {
    if !raw.is_object() {
        return Err("Item is not an object".to_string());
    }
    let mut item = raw.as_object().unwrap().clone();
    for f in ["id", "provider", "authType", "createdAt", "updatedAt"] {
        item.remove(f);
    }
    match item.get("accessToken") {
        Some(Value::String(_)) => {}
        _ => return Err("Missing accessToken".to_string()),
    }
    // providerSpecificData = item.providerSpecificData || {} (:77)
    let mut psd: Map<String, Value> = match item.get("providerSpecificData") {
        Some(v) if js_truthy(Some(v)) => v.as_object().cloned().unwrap_or_default(),
        _ => Map::new(),
    };
    let needs_email = !js_truthy(item.get("email"));
    let needs_account_id = !js_truthy(psd.get("chatgptAccountId"));
    let needs_plan_type = !js_truthy(psd.get("chatgptPlanType"));
    if (needs_email || needs_account_id || needs_plan_type)
        && let Some(info) = jwt_info
    {
        if needs_email && js_truthy(info.get("email")) {
            item.insert("email".into(), info.get("email").unwrap().clone());
        }
        if needs_account_id && js_truthy(info.get("chatgptAccountId")) {
            psd.insert(
                "chatgptAccountId".into(),
                info.get("chatgptAccountId").unwrap().clone(),
            );
        }
        if needs_plan_type && js_truthy(info.get("chatgptPlanType")) {
            psd.insert(
                "chatgptPlanType".into(),
                info.get("chatgptPlanType").unwrap().clone(),
            );
        }
    }
    if !psd.is_empty() {
        item.insert("providerSpecificData".into(), Value::Object(psd));
    }
    // expiresAt from expiresIn (:97-99); ISO formatting of now_ms stays
    // the caller's (JS Date) — here we only signal via ms offset items:
    // ponytail: the caller formats ISO from now_ms + expiresIn*1000.
    if !js_truthy(item.get("expiresAt"))
        && let Some(exp) = item.get("expiresIn").and_then(Value::as_f64)
        && exp > 0.0
        && item.get("expiresIn").is_some_and(|v| v.is_number())
    {
        item.insert("expiresAtMs".into(), json!(now_ms + (exp * 1000.0) as i64));
    }
    if !item.contains_key("testStatus") {
        item.insert("testStatus".into(), json!("active"));
    }
    if !item.contains_key("isActive") {
        item.insert("isActive".into(), Value::Bool(true));
    }
    if !js_truthy(item.get("lastRefreshAt")) {
        item.insert("lastRefreshAt".into(), Value::String(now_iso.to_string()));
    }
    Ok(Value::Object(item))
}

/// Bulk loop result tally (`route.js:49-51,112-120`) over per-item
/// outcomes the caller produced (DB write needs DB).
pub fn bulk_results(outcomes: &[Result<Value, String>]) -> Value {
    let mut success = 0;
    let mut failed = 0;
    let mut results = Vec::new();
    for (i, outcome) in outcomes.iter().enumerate() {
        match outcome {
            Ok(created) => {
                success += 1;
                results.push(json!({"index": i, "ok": true, "id": created.get("id").cloned().unwrap_or(Value::Null)}));
            }
            Err(e) => {
                failed += 1;
                results.push(json!({"index": i, "ok": false, "error": e}));
            }
        }
    }
    json!({"success": success, "failed": failed, "results": results})
}

/// POST handler — needs DB.
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements this import route".into())
}

// ===== `rust/api-oauth-cursor-import` (micro-crate `api-oauth-cursor-import`) =====
// Pure validation/response shaping ported from
// `src/app/api/oauth/cursor/import/route.js`; the token validation
// (`CursorService`) and DB write need DB/network.

/// POST validation (`route.js:17-29`).
pub fn validate_import_input(body: &Value) -> Result<(String, String), Value> {
    match body.get("accessToken") {
        Some(Value::String(_)) => {}
        _ => return Err(json!({"error": "Access token is required", "status": 400})),
    }
    match body.get("machineId") {
        Some(Value::String(_)) => {}
        _ => return Err(json!({"error": "Machine ID is required", "status": 400})),
    }
    Ok((
        body.get("accessToken")
            .and_then(Value::as_str)
            .unwrap()
            .trim()
            .to_string(),
        body.get("machineId")
            .and_then(Value::as_str)
            .unwrap()
            .trim()
            .to_string(),
    ))
}

/// POST DB-payload shaping (`route.js:43-57`) over caller-supplied
/// validated fields (token validation + DB write need DB/network).
/// `expiresAtMs` = `now_ms + tokenData.expiresIn*1000` (`:48`).
pub fn cursor_build_connection_payload(
    token_data: &Value,
    user_info: Option<&Value>,
    now_ms: i64,
) -> Value {
    let email = user_info
        .and_then(|u| u.get("email"))
        .filter(|v| !matches!(v, Value::Null))
        .cloned()
        .unwrap_or(Value::Null);
    let user_id = user_info
        .and_then(|u| u.get("userId"))
        .cloned()
        .unwrap_or(Value::Null);
    let expires_in = token_data
        .get("expiresIn")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    json!({
        "provider": "cursor",
        "authType": "oauth",
        "accessToken": token_data.get("accessToken").cloned().unwrap_or(Value::Null),
        "refreshToken": Value::Null,
        "expiresAtMs": now_ms + (expires_in * 1000.0) as i64,
        "email": email,
        "providerSpecificData": {
            "machineId": token_data.get("machineId").cloned().unwrap_or(Value::Null),
            "authMethod": "imported",
            "provider": "Imported",
            "userId": user_id,
        },
        "testStatus": "active",
    })
}

/// POST success body (`route.js:59-66`).
pub fn cursor_import_success_body(connection: &Value) -> Value {
    json!({"success": true, "connection": {
        "id": connection.get("id").cloned().unwrap_or(Value::Null),
        "provider": connection.get("provider").cloned().unwrap_or(Value::Null),
        "email": connection.get("email").cloned().unwrap_or(Value::Null),
    }})
}

/// GET instructions body (`route.js:81-99`); `instructions` comes
/// from `CursorService.getTokenStorageInstructions()` (JS).
pub fn instructions_body(instructions: &Value) -> Value {
    json!({
        "provider": "cursor",
        "method": "import_token",
        "instructions": instructions,
        "requiredFields": [
            {"name": "accessToken", "label": "Access Token", "description": "From cursorAuth/accessToken in state.vscdb", "type": "textarea"},
            {"name": "machineId", "label": "Machine ID", "description": "From storage.serviceMachineId in state.vscdb", "type": "text"},
        ],
    })
}

/// POST handler — needs DB.
pub async fn post_cursor_import(request: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = (&request, &stdout);
    Err("server-wired: crates/server implements cursor import".into())
}

/// GET handler — static instructions (`route.js` GET +
/// `CursorService.getTokenStorageInstructions()` in cursor.js,
/// paths from `CURSOR_CONFIG.tokenStoragePaths` in oauth.js).
pub async fn get_cursor_import() -> Result<Value, String> {
    let instructions = json!({
        "title": "How to get your Cursor token",
        "steps": [
            "1. Open Cursor IDE and make sure you're logged in",
            "2. Find the state.vscdb file:",
            "   - Linux: ~/.config/Cursor/User/globalStorage/state.vscdb",
            "   - macOS: /Users/<user>/Library/Application Support/Cursor/User/globalStorage/state.vscdb",
            "   - Windows: %APPDATA%\\Cursor\\User\\globalStorage\\state.vscdb",
            "3. Open the database with SQLite browser or CLI:",
            "   sqlite3 state.vscdb \"SELECT value FROM itemTable WHERE key='cursorAuth/accessToken'\"",
            "4. Also get the machine ID:",
            "   sqlite3 state.vscdb \"SELECT value FROM itemTable WHERE key='storage.serviceMachineId'\"",
            "5. Paste both values in the form below",
        ],
        "alternativeMethod": [
            "Or use this one-liner to get both values:",
            "sqlite3 state.vscdb \"SELECT key, value FROM itemTable WHERE key IN ('cursorAuth/accessToken', 'storage.serviceMachineId')\"",
        ],
    });
    Ok(instructions_body(&instructions))
}

// ===== `rust/api-oauth-zed-import` (micro-crate `api-oauth-zed-import`) =====
// Pure input normalisation ported from
// `src/app/api/oauth/zed/import/route.js` (`POST` head); the
// upstream validation/save IO needs DB/network.

fn trim_str(v: Option<&Value>) -> String {
    v.and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// POST input shaping (`route.js:18-21`): `accessToken` (string,
/// trimmed), `userId` (`String(userId).trim()`), `systemId`
/// (trimmed string or the caller-supplied `randomUUID()` fallback).
pub fn normalize_import_input(body: &Value, uuid_fallback: &str) -> Value {
    let access_token = trim_str(body.get("accessToken"));
    let user_id = match body.get("userId") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(_) => "[object Object]".to_string(),
    };
    let system_id = match body.get("systemId") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        _ => uuid_fallback.to_string(),
    };
    json!({"accessToken": access_token, "userId": user_id, "systemId": system_id})
}

/// POST handler — needs network.
pub async fn post_zed_import(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements zed import".into())
}

// ===== `rust/api-oauth-xiaomi-mimo-login-start` (micro-crate `api-oauth-xiaomi-mimo-login-start`) =====
// Pure cores ported from
// `src/app/api/oauth/xiaomi-mimo/login/start/route.js`
// (region selection, egress selection, 502/success bodies,
// session-cookie options, egress log masking) and the session
// constants in `src/lib/mimoLoginSession.js`; upstream hops and
// cookie encoding needs native IO.

/// UA strings (`route.js:19-21`).
pub const API_UA: &str = "miNative PC/Normal Windows_NT/10.0.19045 SDKV/1.0.0 DEVT/PC DEVS/Windows APP/miaccount_desktop APPV/0.1.0";
pub const SSO_UA: &str = "MiClaw/1.0";
/// Local proxy probe ports (`route.js:22`).
pub const LOCAL_PROXY_PORTS: &[i64] = &[10808, 10809, 7890, 7891, 1080, 1081, 8080, 8888];
/// `SESSION_TTL_MS` (`mimoLoginSession.js:23`).
pub const SESSION_TTL_MS: i64 = 15 * 60 * 1000;
/// `SESSION_COOKIE` (`mimoLoginSession.js:22`).
pub const SESSION_COOKIE: &str = "9r_mimo_login";

/// Region selection (`route.js:73-79`): body region lowercased,
/// known clusters only, default `"cn"` (also on parse failure).
pub fn select_region(body_region: Option<&str>) -> String {
    let r = body_region.unwrap_or("").to_lowercase();
    match r.as_str() {
        "cn" | "sgp" | "ams" | "ru" | "in" => r,
        _ => "cn".to_string(),
    }
}

/// Egress selection (`route.js:87-94`): CN is always direct;
/// otherwise the probe result (parameter) wins when present.
pub fn select_egress(region: &str, probed: Option<&str>) -> (Option<String>, &'static str) {
    if region == "cn" {
        (None, "direct")
    } else {
        match probed {
            Some(p) => (Some(p.to_string()), "local-probe"),
            None => (None, "direct"),
        }
    }
}

/// Credential masking for logs (`route.js:125`):
/// `//[^@/]+@` → `//***@`.
pub fn mask_egress(egress: Option<&str>) -> String {
    match egress {
        None => String::new(),
        Some(e) => {
            if let Some(idx) = e.find("//") {
                let after = &e[idx + 2..];
                if let Some(at) = after.find('@')
                    && !after[..at].contains('/')
                {
                    return format!("{}//***@{}", &e[..idx], &after[at + 1..]);
                }
            }
            e.to_string()
        }
    }
}

/// Hop-1 502 body (`route.js:100-104`).
pub fn unexpected_me_body(status: i64) -> (u16, Value) {
    (
        502,
        json!({"error": format!("Unexpected me response ({status}) \u{2014} no account redirect")}),
    )
}

/// Hop-2 502 body (`route.js:111-115`).
pub fn unexpected_login_body(status: i64) -> (u16, Value) {
    (
        502,
        json!({"error": format!("Unexpected serviceLogin response ({status})")}),
    )
}

/// Success body (`route.js:128`).
pub fn xiaomi_success_body(state: &str, page_url: &str, region: &str) -> Value {
    json!({"success": true, "state": state, "pageUrl": page_url, "region": region})
}

/// Session-cookie options (`route.js:129-134`).
pub fn session_cookie_options() -> Value {
    json!({"path": "/", "httpOnly": true, "sameSite": "lax", "maxAge": 15 * 60})
}

/// Catch body (`route.js:138`): message or `"login start failed"`.
pub fn xiaomi_error_body(message: Option<&str>) -> (u16, Value) {
    let m = message
        .filter(|s| !s.is_empty())
        .unwrap_or("login start failed");
    (500, json!({"error": m}))
}

/// POST handler — needs network.
pub async fn post_xiaomi_mimo_login_start(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements xiaomi login".into())
}

// ===== `rust/api-kiro-social-exchange` (micro-crate `api-kiro-social-exchange`) =====
// Pure cores ported from
// `src/app/api/oauth/kiro/social-exchange/route.js` (input
// validation, DB payload shaping, success body); token exchange
// and DB IO need DB/network.

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// POST validation (`route.js:15-27`): `code`+`codeVerifier`
/// required, then `provider` ∈ {google, github} (strict includes).
pub fn validate_exchange_input(body: &Value) -> Result<Value, Value> {
    if !truthy(body.get("code")) || !truthy(body.get("codeVerifier")) {
        return Err(json!({"error": "Missing required fields", "status": 400}));
    }
    let provider = body
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if provider != "google" && provider != "github" {
        return Err(json!({"error": "Invalid provider", "status": 400}));
    }
    Ok(
        json!({"code": body.get("code").cloned().unwrap_or(Value::Null),
              "codeVerifier": body.get("codeVerifier").cloned().unwrap_or(Value::Null),
              "provider": provider}),
    )
}

/// DB payload (`route.js:37-50`): `authMethod` is the raw provider,
/// `provider` label is capitalised-first (`charAt(0).toUpperCase() +
/// slice(1)`). `expiresAtMs` stands in for the `Date.now()` math.
pub fn kiro_build_connection_payload(
    token_data: &Value,
    provider: &str,
    email: Option<&str>,
    expires_at_ms: i64,
) -> Value {
    let cap = {
        let mut chars = provider.chars();
        match chars.next() {
            Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    };
    json!({
        "provider": "kiro",
        "authType": "oauth",
        "accessToken": token_data.get("accessToken").cloned().unwrap_or(Value::Null),
        "refreshToken": token_data.get("refreshToken").cloned().unwrap_or(Value::Null),
        "expiresAtMs": expires_at_ms,
        "email": email.map(|e| json!(e)).unwrap_or(Value::Null),
        "providerSpecificData": {
            "profileArn": token_data.get("profileArn").cloned().unwrap_or(Value::Null),
            "authMethod": provider,
            "provider": cap,
        },
        "testStatus": "active",
    })
}

/// Success body (`route.js:53-61`).
pub fn kiro_success_body(connection: &Value) -> Value {
    json!({"success": true, "connection": {
        "id": connection.get("id").cloned().unwrap_or(Value::Null),
        "provider": connection.get("provider").cloned().unwrap_or(Value::Null),
        "email": connection.get("email").cloned().unwrap_or(Value::Null),
    }})
}

/// POST handler — needs network.
pub async fn post_kiro_social_exchange(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements kiro social exchange".into())
}

// ===== `rust/api-auth-oidc-start` (micro-crate `api-auth-oidc-start`) =====
// Pure cores ported from
// `src/app/api/auth/oidc/start/route.js` and
// `lib/auth/oidc.js` (`getPublicOrigin`, cookie options, error
// redirect); runtime config, discovery fetch and PKCE generation
// need network. `buildOidcAuthorizationUrl` is already ported in
// `rust/lib-auth`.

fn trim_trailing_slashes(s: &str) -> String {
    s.trim_end_matches('/').to_string()
}

/// `getPublicOrigin(request)` (`oidc.js:24`) over explicit inputs:
/// env base URL first (no settings layer here), then forwarded
/// proto/host, then request origin.
pub fn get_public_origin(
    env_base_url: Option<&str>,
    env_next_public_base_url: Option<&str>,
    forwarded_proto: Option<&str>,
    forwarded_host: Option<&str>,
    host: Option<&str>,
    request_origin: Option<&str>,
    request_protocol: Option<&str>,
) -> Option<String> {
    let configured = env_base_url
        .filter(|s| !s.is_empty())
        .or_else(|| env_next_public_base_url.filter(|s| !s.is_empty()));
    if let Some(c) = configured {
        return Some(trim_trailing_slashes(c));
    }
    let host_val = forwarded_host
        .filter(|s| !s.is_empty())
        .or_else(|| host.filter(|s| !s.is_empty()));
    if let Some(h) = host_val {
        let proto_raw = forwarded_proto
            .filter(|s| !s.is_empty())
            .or_else(|| request_protocol.filter(|s| !s.is_empty()))
            .unwrap_or("http:");
        let protocol = proto_raw.strip_suffix(':').unwrap_or(proto_raw);
        return Some(trim_trailing_slashes(&format!("{protocol}://{h}")));
    }
    request_origin.map(trim_trailing_slashes)
}

/// Cookie base options (`route.js:36-43`); `secure` is the
/// `shouldUseSecureCookie` verdict passed in.
pub fn cookie_options(secure: bool) -> Value {
    json!({"httpOnly": true, "secure": secure, "sameSite": "lax", "path": "/", "maxAge": 600})
}

/// Cookie names set at start (`route.js:44-46`).
pub const START_COOKIES: &[&str] = &["oidc_state", "oidc_nonce", "oidc_code_verifier"];

/// Not-configured redirect (`route.js:15`).
pub fn not_configured_redirect(origin: &str) -> String {
    format!(
        "{}/login?error=oidc_not_configured",
        trim_trailing_slashes(origin)
    )
}

/// Error redirect (`route.js:49`).
pub fn error_redirect(origin: &str, message: Option<&str>) -> String {
    let msg = message
        .filter(|m| !m.is_empty())
        .unwrap_or("oidc_start_failed");
    let mut enc = String::new();
    for &b in msg.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                enc.push(b as char)
            }
            _ => enc.push_str(&format!("%{b:02X}")),
        }
    }
    format!("{}/login?error={enc}", trim_trailing_slashes(origin))
}

/// GET handler — needs network.
pub async fn get_oidc_start(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements OIDC start".into())
}
