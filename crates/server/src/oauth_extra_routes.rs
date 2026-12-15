//! Remaining `/api/oauth/*` endpoints not covered by `oauth_routes.rs`.
//!
//! Loopback callback proxies (codex/xai/zed) bind real
//! 127.0.0.1 listeners with server-side exchange + poll-status, and
//! Zed authorize generates a real RSA-2048 keypair (see the proxy
//! section near the end of this file). Generic provider
//! authorize/device-code/exchange/poll for all oracle providers
//! lives in `generic_oauth_routes.rs`; the exchange/poll handlers
//! below delegate to it. Local
//! auto-imports (cursor/kiro/zed/xiaomi-mimo), bulk imports, and
//! MiniMax lease-connect/status are implemented against the SQLite
//! store / OS secret store / desktop broker.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::{
    extract::{Path as AxPath, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Map, Value};

use openproxy_core::upstream_body::{read_json_capped, read_text_capped, MAX_UPSTREAM_BODY_BYTES};

use crate::AppState;

/// Generic OAuth subsystem (authorize/device-code/exchange/poll for
/// all oracle providers). Declared here so lib.rs only needs the
/// two new route registrations (authorize + device-code); the
/// exchange/poll routes already point at the delegating handlers
/// below. Coordinator snippet:
///   .route("/api/oauth/{provider}/authorize",
///          get(oauth_extra_routes::provider_authorize))
///   .route("/api/oauth/{provider}/device-code",
///          get(oauth_extra_routes::provider_device_code))
#[path = "generic_oauth_routes.rs"]
pub mod generic_oauth_routes;
pub use generic_oauth_routes::{provider_authorize, provider_device_code};

fn bad_request(msg: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": msg.into() })),
    )
        .into_response()
}

fn ok_json(v: Value) -> Response {
    (StatusCode::OK, Json(v)).into_response()
}

fn now_iso() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    format_iso_from_ms(secs * 1000)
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

fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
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

fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

fn home_dir() -> PathBuf {
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(h) = std::env::var(var) {
            if !h.is_empty() {
                return PathBuf::from(h);
            }
        }
    }
    PathBuf::new()
}

fn parse_body_bytes(body: axum::body::Bytes) -> Result<Value, Response> {
    if body.is_empty() {
        return Err(bad_request("Invalid JSON body: empty body"));
    }
    serde_json::from_slice::<Value>(&body)
        .map_err(|e| bad_request(format!("Invalid JSON body: {e}")))
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((26 + c - b'a') as u32),
            b'0'..=b'9' => Some((52 + c - b'0') as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            b'=' => Some(64),
            _ => None,
        }
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut i = 0usize;
    while i + 4 <= bytes.len() {
        let a = val(bytes[i])?;
        let b = val(bytes[i + 1])?;
        let c = val(bytes[i + 2])?;
        let d = val(bytes[i + 3])?;
        i += 4;
        if a == 64 || b == 64 {
            return None;
        }
        out.push(((a << 2) | (b >> 4)) as u8);
        if c == 64 {
            break;
        }
        out.push(((b << 4) | (c >> 2)) as u8);
        if d == 64 {
            break;
        }
        out.push(((c << 6) | d) as u8);
    }
    Some(out)
}

pub(crate) fn decode_jwt_payload(token: &str) -> Option<Value> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() < 2 {
        return None;
    }
    let payload = parts[1].replace('-', "+").replace('_', "/");
    let pad = (4 - (payload.len() % 4)) % 4;
    let padded = format!("{}{}", payload, "=".repeat(pad));
    let bytes = base64_decode(&padded)?;
    serde_json::from_slice::<Value>(&bytes).ok()
}

fn extract_codex_jwt_info(token: &str) -> Option<Value> {
    let payload = decode_jwt_payload(token)?;
    let auth = payload
        .get("https://api.openai.com/auth")
        .cloned()
        .unwrap_or(Value::Null);
    let mut m = Map::new();
    if let Some(e) = payload
        .get("email")
        .and_then(Value::as_str)
        .or_else(|| auth.get("email").and_then(Value::as_str))
    {
        m.insert("email".into(), Value::String(e.to_string()));
    }
    if let Some(p) = payload
        .get("chatgpt_plan_type")
        .and_then(Value::as_str)
        .or_else(|| auth.get("chatgpt_plan_type").and_then(Value::as_str))
    {
        m.insert("chatgptPlanType".into(), Value::String(p.to_string()));
    }
    if let Some(a) = payload
        .get("chatgpt_account_id")
        .and_then(Value::as_str)
        .or_else(|| auth.get("chatgpt_account_id").and_then(Value::as_str))
    {
        m.insert("chatgptAccountId".into(), Value::String(a.to_string()));
    }
    if m.is_empty() {
        None
    } else {
        Some(Value::Object(m))
    }
}

fn normalize_accounts(body: &Value) -> Result<Vec<Value>, String> {
    let accounts = if body.is_array() {
        body.as_array().cloned().unwrap_or_default()
    } else if body.is_object() {
        if let Some(arr) = body.get("accounts").and_then(Value::as_array) {
            arr.clone()
        } else {
            vec![body.clone()]
        }
    } else {
        return Err("No accounts provided".to_string());
    };
    if accounts.is_empty() {
        return Err("No accounts provided".to_string());
    }
    Ok(accounts)
}

// ---------------------------------------------------------------------------
// codex bulk-import — local body parse + DB write only; no network.
// ---------------------------------------------------------------------------

/// POST /api/oauth/codex/bulk-import
pub async fn codex_bulk_import(State(state): State<AppState>, body: axum::body::Bytes) -> Response {
    let body_val = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let accounts = match normalize_accounts(&body_val) {
        Ok(a) => a,
        Err(e) => return bad_request(e),
    };
    let store: &Arc<openproxy_db::sqlite_store::SqliteStore> = &state.store;
    let now = now_iso();
    let mut success: i64 = 0;
    let mut failed: i64 = 0;
    let mut results: Vec<Value> = Vec::new();
    for (i, raw) in accounts.iter().enumerate() {
        let res: Result<Value, String> = (|| {
            if !raw.is_object() {
                return Err("Item is not an object".to_string());
            }
            let mut obj = raw.as_object().unwrap().clone();
            for f in ["id", "provider", "authType", "createdAt", "updatedAt"] {
                obj.remove(f);
            }
            let access_token = match obj.get("accessToken") {
                Some(Value::String(s)) => s.clone(),
                _ => return Err("Missing accessToken".to_string()),
            };
            let mut psd: Map<String, Value> = match obj.get("providerSpecificData") {
                Some(Value::Object(m)) => m.clone(),
                _ => Map::new(),
            };
            let needs_email = !js_truthy(obj.get("email"));
            let needs_account_id = !js_truthy(psd.get("chatgptAccountId"));
            let needs_plan = !js_truthy(psd.get("chatgptPlanType"));
            if needs_email || needs_account_id || needs_plan {
                let token_src = obj
                    .get("idToken")
                    .and_then(Value::as_str)
                    .unwrap_or(&access_token)
                    .to_string();
                if let Some(info) = extract_codex_jwt_info(&token_src) {
                    if needs_email {
                        if let Some(e) = info.get("email") {
                            obj.insert("email".into(), e.clone());
                        }
                    }
                    if needs_account_id {
                        if let Some(v) = info.get("chatgptAccountId") {
                            psd.insert("chatgptAccountId".into(), v.clone());
                        }
                    }
                    if needs_plan {
                        if let Some(v) = info.get("chatgptPlanType") {
                            psd.insert("chatgptPlanType".into(), v.clone());
                        }
                    }
                }
            }
            if !psd.is_empty() {
                obj.insert("providerSpecificData".into(), Value::Object(psd));
            }
            if !obj.contains_key("testStatus") || obj.get("testStatus").is_none() {
                obj.insert("testStatus".into(), Value::String("active".to_string()));
            }
            if !obj.contains_key("isActive") {
                obj.insert("isActive".into(), Value::Bool(true));
            }
            if !js_truthy(obj.get("lastRefreshAt")) {
                obj.insert("lastRefreshAt".into(), Value::String(now.clone()));
            }
            if !js_truthy(obj.get("expiresAt")) {
                if let Some(exp) = obj.get("expiresIn").and_then(Value::as_f64) {
                    if exp > 0.0 {
                        let ms = now_ms() + (exp * 1000.0) as i64;
                        obj.insert("expiresAt".into(), Value::String(format_iso_from_ms(ms)));
                    }
                }
            }
            obj.insert("provider".into(), Value::String("codex".to_string()));
            obj.insert("authType".into(), Value::String("oauth".to_string()));
            store.create_provider_connection(&Value::Object(obj))
        })();
        match res {
            Ok(created) => {
                success += 1;
                results.push(json!({
                    "index": i,
                    "ok": true,
                    "id": created.get("id").cloned().unwrap_or(Value::Null)
                }));
            }
            Err(e) => {
                failed += 1;
                results.push(json!({"index": i, "ok": false, "error": e}));
            }
        }
    }
    ok_json(json!({"success": success, "failed": failed, "results": results}))
}

// ---------------------------------------------------------------------------
// grok-cli bulk-import — local body parse + DB write only; no network.
// ---------------------------------------------------------------------------

/// POST /api/oauth/grok-cli/bulk-import
pub async fn grok_cli_bulk_import(
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> Response {
    let body_val = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let accounts = match normalize_accounts(&body_val) {
        Ok(a) => a,
        Err(e) => return bad_request(e),
    };
    let store: &Arc<openproxy_db::sqlite_store::SqliteStore> = &state.store;
    let mut success: i64 = 0;
    let mut failed: i64 = 0;
    let mut results: Vec<Value> = Vec::new();
    for (i, raw) in accounts.iter().enumerate() {
        let res: Result<Value, String> = (|| {
            if !raw.is_object() {
                return Err("Item is not an object".to_string());
            }
            let get2 = |keys: &[&str]| -> Option<Value> {
                keys.iter()
                    .find_map(|k| raw.get(*k))
                    .filter(|v| js_truthy(Some(v)))
                    .cloned()
            };
            let access_token_val = get2(&["access_token", "accessToken"]);
            let access_token = match &access_token_val {
                Some(Value::String(s)) => s.clone(),
                _ => return Err("Missing access_token / accessToken".to_string()),
            };
            let refresh_token = get2(&["refresh_token", "refreshToken"]);
            let id_token = get2(&["id_token", "idToken"]);
            let mut email = get2(&["email"]);
            if email.is_none() {
                if let Some(it) = id_token.as_ref().and_then(Value::as_str) {
                    if let Some(p) = decode_jwt_payload(it) {
                        if let Some(e) = p.get("email") {
                            if js_truthy(Some(e)) {
                                email = Some(e.clone());
                            }
                        }
                    }
                }
                if email.is_none() {
                    if let Some(p) = decode_jwt_payload(&access_token) {
                        if let Some(e) = p.get("email") {
                            if js_truthy(Some(e)) {
                                email = Some(e.clone());
                            }
                        }
                    }
                }
            }
            let mut expires_at = get2(&["expires_at", "expiresAt"]);
            if expires_at.is_none() {
                let exp_in = get2(&["expires_in", "expiresIn"]).and_then(|v| v.as_f64());
                if let Some(sec) = exp_in {
                    if sec > 0.0 {
                        let ms = now_ms() + (sec * 1000.0) as i64;
                        expires_at = Some(Value::String(format_iso_from_ms(ms)));
                    }
                }
            }
            let mut conn = Map::new();
            conn.insert("provider".into(), Value::String("grok-cli".to_string()));
            conn.insert("authType".into(), Value::String("oauth".to_string()));
            conn.insert("accessToken".into(), Value::String(access_token));
            if let Some(rt) = refresh_token {
                conn.insert("refreshToken".into(), rt);
            }
            if let Some(it) = id_token {
                conn.insert("idToken".into(), it);
            }
            conn.insert("email".into(), email.unwrap_or(Value::Null));
            conn.insert("expiresAt".into(), expires_at.unwrap_or(Value::Null));
            conn.insert("testStatus".into(), Value::String("active".to_string()));
            conn.insert("isActive".into(), Value::Bool(true));
            store.create_provider_connection(&Value::Object(conn))
        })();
        match res {
            Ok(created) => {
                success += 1;
                results.push(json!({
                    "index": i,
                    "ok": true,
                    "id": created.get("id").cloned().unwrap_or(Value::Null)
                }));
            }
            Err(e) => {
                failed += 1;
                results.push(json!({"index": i, "ok": false, "error": e}));
            }
        }
    }
    ok_json(json!({"success": success, "failed": failed, "results": results}))
}

// ---------------------------------------------------------------------------
// kiro import-cli-proxy — pure normalize + DB write; no network in oracle.
// ---------------------------------------------------------------------------

/// POST /api/oauth/kiro/import-cli-proxy
pub async fn kiro_import_cli_proxy(
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> Response {
    let body_val = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let raw_auth = body_val
        .get("cliProxyAuth")
        .or_else(|| body_val.get("auth"))
        .or_else(|| body_val.get("json"))
        .cloned()
        .unwrap_or(body_val.clone());
    let normalized =
        match openproxy_providers::kiro_external_idp::normalize_kiro_external_idp_auth(&raw_auth) {
            Ok(n) => n,
            Err(e) => return bad_request(e),
        };
    let mut conn = Map::new();
    conn.insert("provider".into(), Value::String("kiro".to_string()));
    conn.insert("authType".into(), Value::String("oauth".to_string()));
    conn.insert(
        "accessToken".into(),
        Value::String(normalized.access_token.clone()),
    );
    conn.insert(
        "refreshToken".into(),
        Value::String(normalized.refresh_token.clone()),
    );
    conn.insert(
        "expiresAt".into(),
        Value::String(normalized.expires_at.clone()),
    );
    conn.insert(
        "email".into(),
        normalized.email.clone().unwrap_or(Value::Null),
    );
    conn.insert(
        "providerSpecificData".into(),
        normalized.provider_specific_data.to_value(),
    );
    conn.insert("testStatus".into(), Value::String("active".to_string()));
    match state.store.create_provider_connection(&Value::Object(conn)) {
        Ok(created) => ok_json(json!({
            "success": true,
            "connection": {
                "id": created.get("id").cloned().unwrap_or(Value::Null),
                "provider": created.get("provider").cloned().unwrap_or(Value::Null),
                "email": created.get("email").cloned().unwrap_or(Value::Null),
            }
        })),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
}

// ---------------------------------------------------------------------------
// Auto-imports — local file reads only.
// ---------------------------------------------------------------------------

fn read_json_file(path: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// GET /api/oauth/kiro/auto-import — reads ~/.aws/sso/cache (oracle:
/// kiro/auto-import/route.js). Secret fields are returned as in the oracle;
/// this endpoint lives under the dashboard guard like the JS original.
pub async fn kiro_auto_import() -> Response {
    let home = home_dir();
    let cache_path = home.join(".aws").join("sso").join("cache");
    let files = match std::fs::read_dir(&cache_path) {
        Ok(rd) => rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect::<Vec<String>>(),
        Err(_) => {
            return ok_json(json!({
                "found": false,
                "error": "AWS SSO cache not found. Please login to Kiro IDE first."
            }));
        }
    };
    let mut refresh_token: Option<Value> = None;
    let mut found_file: Option<String> = None;
    let mut token_data: Value = Value::Null;
    let try_file = |name: &str, cache_path: &Path| -> Option<Value> {
        let data = read_json_file(&cache_path.join(name))?;
        let rt = data.get("refreshToken")?;
        if let Value::String(s) = rt {
            if s.starts_with("aorAAAAAG") {
                return Some(data);
            }
        }
        None
    };
    if files.iter().any(|f| f == "kiro-auth-token.json") {
        if let Some(data) = try_file("kiro-auth-token.json", &cache_path) {
            refresh_token = data.get("refreshToken").cloned();
            found_file = Some("kiro-auth-token.json".to_string());
            token_data = data;
        }
    }
    if refresh_token.is_none() {
        for f in &files {
            if !f.ends_with(".json") {
                continue;
            }
            if let Some(data) = try_file(f, &cache_path) {
                refresh_token = data.get("refreshToken").cloned();
                found_file = Some(f.clone());
                token_data = data;
                break;
            }
        }
    }
    let Some(refresh_token) = refresh_token else {
        return ok_json(json!({
            "found": false,
            "error": "Kiro token not found in AWS SSO cache. Please login to Kiro IDE first."
        }));
    };
    let mut client_id: Value = Value::Null;
    let mut client_secret: Value = Value::Null;
    if let Some(hash) = token_data.get("clientIdHash").and_then(Value::as_str) {
        let client_file = format!("{hash}.json");
        if let Some(client_data) = read_json_file(&cache_path.join(&client_file)) {
            if js_truthy(client_data.get("clientId")) && js_truthy(client_data.get("clientSecret"))
            {
                client_id = client_data.get("clientId").cloned().unwrap_or(Value::Null);
                client_secret = client_data
                    .get("clientSecret")
                    .cloned()
                    .unwrap_or(Value::Null);
            }
        }
    }
    let region = token_data.get("region").cloned().unwrap_or(Value::Null);
    let auth_method = token_data.get("authMethod").cloned().unwrap_or(Value::Null);
    let mut profile_arn: Value = Value::Null;
    let appdata = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData").join("Roaming"));
    let profile_paths = vec![
        appdata
            .join("Kiro")
            .join("User")
            .join("globalStorage")
            .join("kiro.kiroagent")
            .join("profile.json"),
        home.join(".config")
            .join("Kiro")
            .join("User")
            .join("globalStorage")
            .join("kiro.kiroagent")
            .join("profile.json"),
    ];
    for p in &profile_paths {
        if let Some(data) = read_json_file(p) {
            if let Some(arn) = data.get("arn").and_then(Value::as_str) {
                // Normalize region to us-east-1 (oracle regex replace).
                let normalized = normalize_kiro_arn_region(arn);
                profile_arn = Value::String(normalized);
                break;
            }
        }
    }
    ok_json(json!({
        "found": true,
        "refreshToken": refresh_token,
        "source": found_file.unwrap_or_default(),
        "clientId": client_id,
        "clientSecret": client_secret,
        "region": region,
        "authMethod": auth_method,
        "profileArn": profile_arn,
    }))
}

fn normalize_kiro_arn_region(arn: &str) -> String {
    // arn:aws:codewhisperer:<region>:... -> arn:aws:codewhisperer:us-east-1:...
    let prefix = "arn:aws:codewhisperer:";
    if let Some(rest) = arn.strip_prefix(prefix) {
        if let Some(pos) = rest.find(':') {
            return format!("{prefix}us-east-1:{}", &rest[pos + 1..]);
        }
    }
    arn.to_string()
}

/// GET /api/oauth/xiaomi-mimo/auto-import — reads mimocode auth.json
/// (oracle: xiaomi-mimo/auto-import/route.js) plus the Desktop
/// passToken cookie-store read (oracle `readDesktopPassToken`,
/// best-effort: fields stay null when Desktop is absent/locked).
pub async fn xiaomi_mimo_auto_import() -> Response {
    let home = home_dir();
    let mut paths: Vec<PathBuf> = Vec::new();
    paths.push(
        home.join(".local")
            .join("share")
            .join("mimocode")
            .join("auth.json"),
    );
    if cfg!(windows) {
        let appdata = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        paths.push(appdata.join("Xiaomi MiMo").join("auth.json"));
    }
    if cfg!(target_os = "macos") {
        paths.push(
            home.join("Library")
                .join("Application Support")
                .join("mimocode")
                .join("auth.json"),
        );
    }
    let checked = paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let Some(auth_path) = paths
        .iter()
        .find(|p| std::fs::metadata(p.as_path()).is_ok())
    else {
        return ok_json(json!({
            "found": false,
            "error": format!(
                "Xiaomi MiMo Desktop auth file not found. Checked:\n{checked}\n\nMake sure Xiaomi MiMo Desktop is installed and you are signed in."
            )
        }));
    };
    let auth = match read_json_file(auth_path) {
        Some(v) => v,
        None => {
            return ok_json(json!({
                "found": false,
                "error": "auth.json is not valid JSON. Please sign in to Xiaomi MiMo Desktop again."
            }));
        }
    };
    let xiaomi = auth.get("xiaomi").cloned().unwrap_or(Value::Null);
    if !js_truthy(xiaomi.get("key")) {
        return ok_json(json!({
            "found": false,
            "error": "No Xiaomi credentials found in auth.json. Please sign in to Xiaomi MiMo Desktop."
        }));
    }
    let key_raw = xiaomi.get("key").cloned().unwrap_or(Value::Null);
    let key = match &key_raw {
        Value::String(s) => s.trim().to_string(),
        other => other.to_string().trim_matches('"').to_string(),
    };
    if !key.starts_with("sk-") {
        return ok_json(json!({
            "found": false,
            "error": "Xiaomi key does not appear to be a valid API key (expected sk- prefix)."
        }));
    }
    let metadata = xiaomi.get("metadata").cloned().unwrap_or(Value::Null);
    let uid = metadata.get("uid").cloned().unwrap_or(Value::Null);
    let base_url = metadata
        .get("base_url")
        .cloned()
        .unwrap_or_else(|| Value::String("https://api.xiaomimimo.com/v1".to_string()));
    let desktop = crate::usage_routes::read_mimo_desktop_cookies();
    let jar_str = |name: &str| {
        desktop
            .as_ref()
            .and_then(|jar| jar.get(name))
            .filter(|v| !v.is_empty())
            .map(|v| Value::String(v.clone()))
            .unwrap_or(Value::Null)
    };
    ok_json(json!({
        "found": true,
        "apiKey": key,
        "uid": uid,
        "baseUrl": base_url,
        "source": auth_path.display().to_string(),
        "mimoPassToken": jar_str("passToken"),
        "mimoUserId": jar_str("userId"),
        "mimoCUserId": jar_str("cUserId"),
    }))
}

/// GET /api/oauth/cursor/auto-import — oracle reads Cursor's state.vscdb
/// via better-sqlite3/sqlite3 CLI; Rust reads it directly via rusqlite
/// (`extract_cursor_tokens`). No candidate DB → oracle found:false body;
/// DB present but tokens missing → oracle windowsManual shape.
pub async fn cursor_auto_import() -> Response {
    let home = home_dir();
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        let appdata = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        candidates.push(
            appdata
                .join("Cursor")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb"),
        );
        candidates.push(
            appdata
                .join("Cursor - Insiders")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb"),
        );
        candidates.push(
            local
                .join("Cursor")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb"),
        );
        candidates.push(
            local
                .join("Programs")
                .join("Cursor")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb"),
        );
    } else if cfg!(target_os = "macos") {
        candidates.push(
            home.join("Library")
                .join("Application Support")
                .join("Cursor")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb"),
        );
        candidates.push(
            home.join("Library")
                .join("Application Support")
                .join("Cursor - Insiders")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb"),
        );
    } else {
        candidates.push(
            home.join(".config")
                .join("Cursor")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb"),
        );
        candidates.push(
            home.join(".config")
                .join("cursor")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb"),
        );
    }
    let exists = candidates
        .iter()
        .find(|p| std::fs::metadata(p.as_path()).is_ok());
    match exists {
        None => {
            let checked = candidates
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("\n");
            ok_json(json!({
                "found": false,
                "error": format!(
                    "Cursor database not found. Checked locations:\n{checked}\n\nMake sure Cursor IDE is installed and opened at least once."
                )
            }))
        }
        Some(db_path) => match extract_cursor_tokens(db_path) {
            Ok(Some((access_token, machine_id))) => ok_json(json!({
                "found": true,
                "accessToken": access_token,
                "machineId": machine_id,
            })),
            _ => ok_json(json!({
                "found": false,
                "windowsManual": true,
                "dbPath": db_path.display().to_string(),
            })),
        },
    }
}

fn cursor_normalize_value(v: String) -> Option<String> {
    let v = v.trim().to_string();
    if v.is_empty() {
        return None;
    }
    if let Ok(Value::String(s)) = serde_json::from_str::<Value>(&v) {
        return Some(s);
    }
    Some(v)
}

/// Open a Cursor `state.vscdb` **read-only** and extract the access token +
/// machine id (mirrors the oracle's better-sqlite3 extraction:
/// `SELECT value FROM itemTable WHERE key=?`, JSON-unwrap string values).
/// Returns `Some((accessToken, machineId))` only when both are found.
fn extract_cursor_tokens(db_path: &Path) -> Result<Option<(String, String)>, String> {
    use rusqlite::{params, Connection, OpenFlags};
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;
    let query = |key: &str| -> Option<String> {
        let mut stmt = conn
            .prepare("SELECT value FROM itemTable WHERE key=? LIMIT 1")
            .ok()?;
        let row: Result<Option<String>, _> = stmt.query_row(params![key], |r| r.get(0));
        match row {
            Ok(Some(v)) if !v.trim().is_empty() => Some(v),
            _ => None,
        }
    };
    let mut access_token = None;
    for k in ["cursorAuth/accessToken", "cursorAuth/token"] {
        if let Some(v) = query(k).and_then(cursor_normalize_value) {
            access_token = Some(v);
            break;
        }
    }
    let mut machine_id = None;
    for k in [
        "storage.serviceMachineId",
        "storage.machineId",
        "telemetry.machineId",
    ] {
        if let Some(v) = query(k).and_then(cursor_normalize_value) {
            machine_id = Some(v);
            break;
        }
    }
    match (access_token, machine_id) {
        (Some(a), Some(m)) => Ok(Some((a, m))),
        _ => Ok(None),
    }
}

/// GET /api/oauth/zed/auto-import — oracle
/// `zed/auto-import/route.js` + `lib/oauth/utils/zedCredentials.js`:
/// read the signed-in Zed IDE session from the OS secret store
/// (Linux secret-tool / macOS Keychain / Windows Credential Manager)
/// plus `system_id` from Zed's local kv_store.
pub async fn zed_auto_import() -> Response {
    // Secret-store probes shell out (oracle execFile, 8-15s timeouts);
    // keep them off the async runtime threads.
    let result = tokio::task::spawn_blocking(read_zed_ide_credentials).await;
    match result {
        Ok(Ok(v)) => ok_json(v),
        Ok(Err((status, v))) => (status, Json(v)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"found": false, "error": e.to_string()})),
        )
            .into_response(),
    }
}

fn zed_settings_paths() -> Vec<PathBuf> {
    let home = home_dir();
    if cfg!(target_os = "macos") {
        vec![home.join("Library/Application Support/Zed/settings.json")]
    } else if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        vec![local.join("Zed").join("settings.json")]
    } else {
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        vec![xdg.join("zed").join("settings.json")]
    }
}

fn resolve_zed_credentials_url() -> String {
    for path in zed_settings_paths() {
        if let Some(settings) = read_json_file(&path) {
            for key in ["credentials_url", "server_url"] {
                if let Some(url) = settings.get(key).and_then(Value::as_str) {
                    if !url.is_empty() {
                        return url.trim_end_matches('/').to_string();
                    }
                }
            }
        }
    }
    "https://zed.dev".to_string()
}

fn zed_global_db_paths() -> Vec<PathBuf> {
    let home = home_dir();
    let base = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Zed/db")
    } else if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        local.join("Zed").join("db")
    } else {
        let xdg = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"));
        xdg.join("zed").join("db")
    };
    ["0-global", "0-stable", "0-preview"]
        .iter()
        .map(|c| base.join(c).join("db.sqlite"))
        .collect()
}

fn read_zed_system_id() -> Option<String> {
    for db_path in zed_global_db_paths() {
        if !db_path.exists() {
            continue;
        }
        let value = (|| {
            let conn = rusqlite::Connection::open_with_flags(
                &db_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .ok()?;
            let mut stmt = conn
                .prepare("SELECT value FROM kv_store WHERE key = ? LIMIT 1")
                .ok()?;
            stmt.query_row(["system_id"], |r| r.get::<_, String>(0))
                .ok()
        })();
        if let Some(v) = value {
            let v = v.trim().to_string();
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

/// Whether `program` resolves to an existing file the way
/// `Command::new` would look it up: as a path when it contains a
/// separator, otherwise searched in `PATH` (with the usual
/// executable extensions on Windows). Only used to classify a
/// spawn failure after the fact — see [`run_capture`].
fn program_resolvable(program: &str) -> bool {
    let path = Path::new(program);
    let candidates: Vec<PathBuf> = if program.contains(['/', '\\']) {
        vec![path.to_path_buf()]
    } else {
        std::env::var_os("PATH")
            .map(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join(program))
                    .collect()
            })
            .unwrap_or_default()
    };
    candidates.iter().any(|candidate| {
        candidate.is_file()
            || (cfg!(windows)
                && candidate.extension().is_none()
                && ["exe", "cmd", "bat"]
                    .iter()
                    .any(|ext| candidate.with_extension(ext).is_file()))
    })
}

/// Run a command with a timeout, returning (stdout, stderr, success).
/// `Err(NotFound)` when the binary is missing (oracle ENOENT branch).
///
/// Delegates to `proc_util::run_capped`, which drains stdout and
/// stderr concurrently while waiting — the previous wait-then-read
/// loop deadlocked (until the timeout kill) whenever a child
/// filled a pipe buffer (~64 KiB) before exiting. Captured output
/// is capped per stream at `DEFAULT_OUTPUT_CAP` (excess drained
/// and discarded; credential-helper output is far below it),
/// stdin is null instead of inherited, and a timeout tree-kills
/// the child. The historical timeout result
/// `("", "timeout", false)` is preserved. `run_capped` reports
/// spawn failure as a string, so the `NotFound` distinction
/// callers rely on is recovered by checking whether the program
/// resolves at all; any other failure is `Other`.
fn run_capture(
    program: &str,
    args: &[&str],
    timeout: std::time::Duration,
) -> Result<(String, String, bool), std::io::ErrorKind> {
    let argv: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    match openproxy_gateway::proc_util::run_capped(
        program,
        &argv,
        None,
        timeout,
        openproxy_gateway::proc_util::DEFAULT_OUTPUT_CAP,
        None,
    ) {
        Ok(out) if out.timed_out => Ok((String::new(), "timeout".to_string(), false)),
        Ok(out) => Ok((out.stdout, out.stderr, out.success)),
        Err(_) if !program_resolvable(program) => Err(std::io::ErrorKind::NotFound),
        Err(_) => Err(std::io::ErrorKind::Other),
    }
}

/// First username/label/secret triple.
fn parse_secret_tool_search(
    text: &str,
) -> Option<(Option<String>, Option<String>, Option<String>)> {
    let mut username = None;
    let mut label = None;
    let mut secret = None;
    for line in text.lines() {
        let line = line.trim();
        if username.is_none() {
            if let Some(rest) = line.strip_prefix("attribute.username") {
                if let Some((_, v)) = rest.split_once('=') {
                    username = v.split_whitespace().next().map(str::to_string);
                }
            }
        }
        if label.is_none() {
            if let Some(rest) = line.strip_prefix("label") {
                if let Some((_, v)) = rest.split_once('=') {
                    label = Some(v.trim().to_string());
                }
            }
        }
        if secret.is_none() {
            if let Some(rest) = line.strip_prefix("secret") {
                if let Some((_, v)) = rest.split_once('=') {
                    secret = Some(v.trim().to_string());
                }
            }
        }
    }
    if username.is_none() && label.is_none() && secret.is_none() {
        None
    } else {
        Some((label, username, secret))
    }
}

fn read_zed_linux_credentials(url: &str) -> Result<(String, String), String> {
    let timeout = std::time::Duration::from_secs(8);
    match run_capture("secret-tool", &["search", "--all", "url", url], timeout) {
        Err(std::io::ErrorKind::NotFound) => {
            return Err("secret-tool not found (install libsecret / secret-tools)".into());
        }
        Err(e) => return Err(format!("Failed to read Linux keyring: {e:?}")),
        Ok((stdout, stderr, _)) => {
            let merged = format!("{stderr}\n{stdout}");
            if let Some((_, Some(user), Some(secret))) = parse_secret_tool_search(&merged) {
                if !secret.is_empty() {
                    return Ok((user, secret));
                }
            }
        }
    }
    // Fallback: lookup for the secret, search for the username.
    let (stdout, stderr, _) = run_capture("secret-tool", &["lookup", "url", url], timeout)
        .map_err(|e| {
            if e == std::io::ErrorKind::NotFound {
                "secret-tool not found (install libsecret / secret-tools)".to_string()
            } else {
                format!("Failed to read Linux keyring: {e:?}")
            }
        })?;
    let access_token = stdout.trim().to_string();
    if access_token.is_empty() {
        return Err(if stderr.trim().is_empty() {
            "Empty Zed keyring secret".to_string()
        } else {
            stderr.trim().to_string()
        });
    }
    let (stdout, stderr, _) = run_capture("secret-tool", &["search", "--all", "url", url], timeout)
        .map_err(|e| format!("Failed to read Linux keyring: {e:?}"))?;
    let merged = format!("{stderr}\n{stdout}");
    let user_id = parse_secret_tool_search(&merged)
        .and_then(|(_, u, _)| u)
        .ok_or_else(|| "Zed keyring entry missing username (user id)".to_string())?;
    Ok((user_id, access_token))
}

/// Oracle `parseSecurityPassword` + acct extraction.
fn parse_security_output(text: &str) -> (Option<String>, Option<String>) {
    let mut password = None;
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("password:") {
            let rest = rest.trim();
            if rest.is_empty() {
                password = Some(String::new());
            } else if rest.starts_with('"') && rest.ends_with('"') && rest.len() >= 2 {
                let inner = &rest[1..rest.len() - 1];
                let mut out = String::new();
                let mut chars = inner.chars();
                while let Some(c) = chars.next() {
                    if c == '\\' {
                        if let Some(next) = chars.next() {
                            out.push(next);
                        }
                    } else {
                        out.push(c);
                    }
                }
                password = Some(out);
            }
        }
    }
    let account = text
        .split("\"acct\"<blob>=")
        .nth(1)
        .and_then(|rest| {
            let rest = rest.trim_start();
            if let Some(quoted) = rest.strip_prefix('"') {
                quoted.split('"').next().map(str::to_string)
            } else {
                // 0x<hex>  "account" form
                rest.split('"').nth(1).map(str::to_string)
            }
        })
        .filter(|s| !s.is_empty());
    (account, password)
}

fn read_zed_mac_credentials(url: &str) -> Result<(String, String), String> {
    let stripped = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url)
        .trim_end_matches('/');
    let mut servers: Vec<&str> = vec![url, stripped, "zed.dev"];
    servers.dedup();
    let mut last_error = None;
    for server in servers {
        match run_capture(
            "security",
            &["find-internet-password", "-s", server, "-g"],
            std::time::Duration::from_secs(8),
        ) {
            Ok((stdout, stderr, _)) => {
                let combined = format!("{stdout}\n{stderr}");
                let (account, password) = parse_security_output(&combined);
                match (account, password) {
                    (Some(user), Some(pass)) if !pass.is_empty() => return Ok((user, pass)),
                    (None, Some(pass)) if !pass.is_empty() => {
                        last_error =
                            Some("Found Zed keychain password but missing account (user id)".into())
                    }
                    _ => {
                        if !stderr.trim().is_empty() {
                            last_error = Some(stderr.trim().to_string());
                        }
                    }
                }
            }
            Err(e) => last_error = Some(format!("{e:?}")),
        }
    }
    Err(last_error.unwrap_or_else(|| "Zed credentials not found in macOS Keychain".into()))
}

fn read_zed_windows_credentials(url: &str) -> Result<(String, String), String> {
    // Oracle PowerShell CredRead script (target `zed:url=<url>`).
    let target = format!("zed:url={url}");
    let target_json = serde_json::to_string(&target).unwrap_or_else(|_| "\"\"".into());
    let script = format!(
        r#"$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public class ZedCred {{
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  public struct CREDENTIAL {{
    public uint Flags; public uint Type; public string TargetName; public string Comment;
    public System.Runtime.InteropServices.ComTypes.FILETIME LastWritten;
    public uint CredentialBlobSize; public IntPtr CredentialBlob; public uint Persist;
    public uint AttributeCount; public IntPtr Attributes; public string TargetAlias; public string UserName;
  }}
  [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  public static extern bool CredRead(string target, uint type, uint reservedFlag, out IntPtr credentialPtr);
  [DllImport("advapi32.dll", SetLastError = true)]
  public static extern void CredFree(IntPtr buffer);
  public static string Read(string target) {{
    IntPtr p;
    if (!CredRead(target, 1, 0, out p)) return null;
    try {{
      var c = (CREDENTIAL)Marshal.PtrToStructure(p, typeof(CREDENTIAL));
      string secret = "";
      if (c.CredentialBlob != IntPtr.Zero && c.CredentialBlobSize > 0) {{
        byte[] bytes = new byte[c.CredentialBlobSize];
        Marshal.Copy(c.CredentialBlob, bytes, 0, (int)c.CredentialBlobSize);
        secret = Encoding.UTF8.GetString(bytes);
      }}
      return (c.UserName ?? "") + "\n" + secret;
    }} finally {{ CredFree(p); }}
  }}
}}
"@
$r = [ZedCred]::Read({target_json})
if ($null -eq $r) {{ exit 2 }}
Write-Output $r"#
    );
    let (stdout, stderr, success) = run_capture(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", &script],
        std::time::Duration::from_secs(15),
    )
    .map_err(|e| format!("Failed to read Windows credentials: {e:?}"))?;
    if !success {
        return Err(if stderr.trim().is_empty() {
            "Zed credentials not found in Windows Credential Manager".into()
        } else {
            stderr.trim().to_string()
        });
    }
    let text = stdout.trim_start_matches('\u{feff}');
    let Some((user_id, secret)) = text.split_once('\n') else {
        return Err("Malformed Windows credential payload".into());
    };
    let user_id = user_id.trim().to_string();
    let access_token = secret.trim_end_matches(['\r', '\n']).to_string();
    if user_id.is_empty() || access_token.is_empty() {
        return Err("Windows Credential Manager entry missing username or secret".into());
    }
    Ok((user_id, access_token))
}

fn read_zed_ide_credentials() -> Result<Value, (StatusCode, Value)> {
    let credentials_url = resolve_zed_credentials_url();
    let pair = if cfg!(target_os = "linux") {
        read_zed_linux_credentials(&credentials_url)
    } else if cfg!(target_os = "macos") {
        read_zed_mac_credentials(&credentials_url)
    } else if cfg!(windows) {
        read_zed_windows_credentials(&credentials_url)
    } else {
        return Ok(json!({
            "found": false,
            "error": format!("Zed auto-import is not supported on platform {}", std::env::consts::OS),
            "credentialsUrl": credentials_url,
        }));
    };
    match pair {
        Ok((user_id, access_token)) => {
            let system_id = read_zed_system_id().unwrap_or_else(|| {
                // Oracle randomUUID fallback.
                let mut b = [0u8; 16];
                let seed = now_ms() as u64 ^ (std::process::id() as u64) << 32;
                b[..8].copy_from_slice(&seed.to_be_bytes());
                b[8..].copy_from_slice(&(seed.rotate_left(32) ^ 0x9e3779b97f4a7c15).to_be_bytes());
                b[6] = (b[6] & 0x0f) | 0x40;
                b[8] = (b[8] & 0x3f) | 0x80;
                format!(
                    "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                    b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11],
                    b[12], b[13], b[14], b[15]
                )
            });
            Ok(json!({
                "found": true,
                "userId": user_id,
                "accessToken": access_token,
                "systemId": system_id,
                "credentialsUrl": credentials_url,
            }))
        }
        Err(error) => Ok(json!({
            "found": false,
            "error": error,
            "credentialsUrl": credentials_url,
        })),
    }
}

// ---------------------------------------------------------------------------
// Validation-preserving handlers (oracle 400s) + 501 for unwired actions.
// ---------------------------------------------------------------------------

fn body_obj(body: &Value, required_msg: &str) -> Result<Map<String, Value>, Response> {
    match body.as_object() {
        Some(o) => Ok(o.clone()),
        None => Err(bad_request(required_msg.to_string())),
    }
}

/// POST /api/oauth/cursor/import — oracle
/// (`js/9router/src/app/api/oauth/cursor/import/route.js` +
/// `lib/oauth/services/cursor.js:validateImportToken`): NO network call —
/// Cursor tokens are protobuf-validated at use time; import only checks
/// token length >= 50 and machine-id UUID-ish format, extracts JWT user
/// info if present, then saves the connection.
pub async fn cursor_import(State(state): State<AppState>, body: axum::body::Bytes) -> Response {
    let v = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let obj = body_obj(&v, "Access token is required").unwrap_or_default();
    let access_token = match obj.get("accessToken") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        _ => return bad_request("Access token is required"),
    };
    let machine_id = match obj.get("machineId") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        _ => return bad_request("Machine ID is required"),
    };
    if access_token.len() < 50 {
        return bad_request("Invalid token format. Token appears too short.");
    }
    {
        let stripped: String = machine_id.chars().filter(|c| *c != '-').collect();
        let uuidish = stripped.len() >= 32 && stripped.chars().all(|c| c.is_ascii_hexdigit());
        if !uuidish {
            return bad_request("Invalid machine ID format. Expected UUID format.");
        }
    }
    let (email, user_id) = extract_cursor_jwt_user_info(&access_token);
    let expires_at = {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| (d.as_millis() + 86400 * 1000) as i64)
            .unwrap_or(0);
        format_iso_from_ms(now_ms)
    };
    let conn = json!({
        "provider": "cursor",
        "authType": "oauth",
        "accessToken": access_token,
        "refreshToken": Value::Null,
        "expiresAt": expires_at,
        "email": email,
        "testStatus": "active",
        "providerSpecificData": {
            "machineId": machine_id,
            "authMethod": "imported",
            "provider": "Imported",
            "userId": user_id,
        },
    });
    match state.store.create_provider_connection(&conn) {
        Ok(created) => ok_json(json!({
            "success": true,
            "connection": {
                "id": created.get("id").cloned().unwrap_or(Value::Null),
                "provider": created.get("provider").cloned().unwrap_or(json!("cursor")),
                "email": created.get("email").cloned().unwrap_or(Value::Null),
            }
        })),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e })),
        )
            .into_response(),
    }
}

fn extract_cursor_jwt_user_info(token: &str) -> (Option<String>, Option<String>) {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return (None, None);
    }
    fn b64url_decode(s: &str) -> Option<Vec<u8>> {
        let mut s = s.replace('-', "+").replace('_', "/");
        while !s.len().is_multiple_of(4) {
            s.push('=');
        }
        // minimal base64 decode (std alphabet with padding)
        let mut table = [255u8; 256];
        // build lazily each call (tiny input)
        for (i, c) in b"AABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
            .iter()
            .enumerate()
        {
            table[*c as usize] = i as u8;
        }
        let mut out = Vec::new();
        let bytes = s.as_bytes();
        let mut i = 0;
        while i + 4 <= bytes.len() {
            let chunk = &bytes[i..i + 4];
            let mut vals = [0u8; 4];
            let mut pad = 0;
            for (j, &b) in chunk.iter().enumerate() {
                if b == b'=' {
                    pad += 1;
                    vals[j] = 0;
                } else if table[b as usize] == 255 {
                    return None;
                } else {
                    vals[j] = table[b as usize];
                }
            }
            out.push((vals[0] << 2) | (vals[1] >> 4));
            if pad < 2 {
                out.push(((vals[1] & 0x0f) << 4) | (vals[2] >> 2));
            }
            if pad < 1 {
                out.push(((vals[2] & 0x03) << 6) | vals[3]);
            }
            i += 4;
        }
        Some(out)
    }
    let Some(raw) = b64url_decode(parts[1]) else {
        return (None, None);
    };
    let Ok(payload) = serde_json::from_slice::<Value>(&raw) else {
        return (None, None);
    };
    let email = payload
        .get("email")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            payload
                .get("sub")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    let user_id = payload
        .get("sub")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            payload
                .get("user_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    (email, user_id)
}

/// GET /api/oauth/cursor/import — oracle
/// (`js/9router/src/lib/oauth/services/cursor.js:getTokenStorageInstructions`,
/// `js/9router/src/app/api/oauth/cursor/import/route.js` GET): returns the
/// static token-storage instructions. No network, no DB.
pub async fn cursor_import_instructions() -> Response {
    ok_json(json!({
        "provider": "cursor",
        "method": "import_token",
        "instructions": {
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
                "5. Paste both values in the form below"
            ],
            "alternativeMethod": [
                "Or use this one-liner to get both values:",
                "sqlite3 state.vscdb \"SELECT key, value FROM itemTable WHERE key IN ('cursorAuth/accessToken', 'storage.serviceMachineId')\""
            ]
        },
        "requiredFields": [
            {
                "name": "accessToken",
                "label": "Access Token",
                "description": "From cursorAuth/accessToken in state.vscdb",
                "type": "textarea"
            },
            {
                "name": "machineId",
                "label": "Machine ID",
                "description": "From storage.serviceMachineId in state.vscdb",
                "type": "text"
            }
        ]
    }))
}

/// POST /api/oauth/gitlab/pat — oracle
/// `js/9router/src/app/api/oauth/gitlab/pat/route.js`: verifies the PAT via
/// `GET {base}/api/v4/user` (`Private-Token` header), then creates the
/// connection. Plain HTTPS with a user-supplied PAT — no browser/device flow.
pub async fn gitlab_pat(State(state): State<AppState>, body: axum::body::Bytes) -> Response {
    let v = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(_) => return bad_request("Invalid request body"),
    };
    let token = v.get("token").and_then(Value::as_str).unwrap_or("").trim();
    if token.is_empty() {
        return bad_request("Personal Access Token is required");
    }
    let base = v
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://gitlab.com")
        .trim_end_matches('/')
        .to_string();
    let url = format!("{base}/api/v4/user");

    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let resp = match client
        .get(&url)
        .header("Private-Token", token)
        .header("Accept", "application/json")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    if !resp.status().is_success() {
        let err_text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or_default();
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": format!("GitLab token verification failed: {err_text}") })),
        )
            .into_response();
    }
    let user: Value = match read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(u) => u,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let email = user
        .get("email")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| user.get("public_email").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let username = user
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let display_name = user
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if !username.is_empty() {
                username.clone()
            } else {
                email.clone()
            }
        });
    let conn = json!({
        "provider": "gitlab",
        "authType": "oauth",
        "accessToken": token,
        "refreshToken": Value::Null,
        "expiresAt": Value::Null,
        "email": email,
        "displayName": display_name,
        "testStatus": "active",
        "providerSpecificData": {
            "username": username,
            "email": email,
            "name": user.get("name").and_then(Value::as_str).unwrap_or(""),
            "baseUrl": base,
            "authKind": "personal_access_token",
        },
    });
    match state.store.create_provider_connection(&conn) {
        Ok(_) => ok_json(json!({ "success": true })),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e })),
        )
            .into_response(),
    }
}

/// POST /api/oauth/iflow/cookie — oracle: GET key info, POST refresh,
/// save BXAuth-only cookie + apiKey. 400s preserved.
pub async fn iflow_cookie(State(state): State<AppState>, body: axum::body::Bytes) -> Response {
    let v = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let cookie = match v.get("cookie").and_then(Value::as_str) {
        Some(s) if !s.is_empty() => s.trim().to_string(),
        _ => return bad_request("Cookie is required"),
    };
    if !cookie.contains("BXAuth=") {
        return bad_request("Cookie must contain BXAuth field");
    }
    let mut normalized = cookie.clone();
    if !normalized.ends_with(';') {
        normalized.push(';');
    }
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36";
    let get_resp = match client
        .get("https://platform.iflow.cn/api/openapi/apikey")
        .header("Cookie", &normalized)
        .header("Accept", "application/json, text/plain, */*")
        .header("User-Agent", ua)
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .header("Accept-Encoding", "gzip, deflate, br")
        .header("Connection", "keep-alive")
        .header("Sec-Fetch-Dest", "empty")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Site", "same-origin")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    if !get_resp.status().is_success() {
        let status = get_resp.status();
        let text = read_text_capped(get_resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or_default();
        return (
            status,
            Json(json!({"error": format!("Failed to fetch API key info: {text}")})),
        )
            .into_response();
    }
    let get_result: Value = match read_json_capped(get_resp, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    if get_result.get("success") != Some(&Value::Bool(true)) {
        let msg = get_result
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        return bad_request(format!("API key fetch failed: {msg}"));
    }
    let key_data = get_result.get("data").cloned().unwrap_or(json!({}));
    let Some(name) = key_data
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return bad_request("Missing name in API key info");
    };
    let post_resp = match client
        .post("https://platform.iflow.cn/api/openapi/apikey")
        .header("Cookie", &normalized)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/plain, */*")
        .header("User-Agent", ua)
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .header("Accept-Encoding", "gzip, deflate, br")
        .header("Connection", "keep-alive")
        .header("Origin", "https://platform.iflow.cn")
        .header("Referer", "https://platform.iflow.cn/")
        .json(&json!({"name": name}))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    if !post_resp.status().is_success() {
        let status = post_resp.status();
        let text = read_text_capped(post_resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or_default();
        return (
            status,
            Json(json!({"error": format!("Failed to refresh API key: {text}")})),
        )
            .into_response();
    }
    let post_result: Value = match read_json_capped(post_resp, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    if post_result.get("success") != Some(&Value::Bool(true)) {
        let msg = post_result
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        return bad_request(format!("API key refresh failed: {msg}"));
    }
    let refreshed = post_result.get("data").cloned().unwrap_or(json!({}));
    let Some(api_key) = refreshed
        .get("apiKey")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return bad_request("Missing API key in response");
    };
    // extract BXAuth only
    let bx = normalized
        .split(';')
        .find_map(|p| {
            let p = p.trim();
            p.strip_prefix("BXAuth=").map(|v| v.to_string())
        })
        .unwrap_or_default();
    let cookie_to_save = if bx.is_empty() {
        String::new()
    } else {
        format!("BXAuth={bx};")
    };
    let conn = json!({
        "provider":"iflow","authType":"cookie",
        "name": refreshed.get("name").and_then(Value::as_str).unwrap_or(&name),
        "email": refreshed.get("name").and_then(Value::as_str).unwrap_or(&name),
        "apiKey": api_key,
        "providerSpecificData": {"cookie": cookie_to_save, "expireTime": refreshed.get("expireTime").cloned().unwrap_or(Value::Null)},
        "testStatus":"active","isActive": true
    });
    match state.store.create_provider_connection(&conn) {
        Ok(created) => {
            // oracle: `${apiKey.substring(0, 10)}...` (always appends ellipsis)
            let prefix: String = api_key.chars().take(10).collect();
            let masked = format!("{prefix}...");
            ok_json(
                json!({"success":true,"connection":{"id":created.get("id").cloned().unwrap_or(Value::Null),"provider":created.get("provider").cloned().unwrap_or(json!("iflow")),"email":created.get("email").cloned().unwrap_or(Value::Null),"apiKey":masked,"expireTime":refreshed.get("expireTime").cloned().unwrap_or(Value::Null)}}),
            )
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
}

/// POST /api/oauth/kiro/api-key — oracle `kiro.js:validateApiKey` +
/// `listAvailableApiKeyModels`: GET
/// `https://q.{region}.amazonaws.com/ListAvailableModels?origin=AI_EDITOR`
/// with bearer + `TokenType: API_KEY`, require non-empty models list,
/// then store (expiresAt now+365d, authMethod api_key). Errors redacted
/// to "API key validation failed" (oracle route catch).
pub async fn kiro_api_key(State(state): State<AppState>, body: axum::body::Bytes) -> Response {
    let v = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let api_key = match v.get("apiKey").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ => return bad_request("API key is required"),
    };
    let region_raw = v
        .get("region")
        .and_then(Value::as_str)
        .unwrap_or("us-east-1")
        .trim();
    // conservative region guard (SSRF/path injection); oracle assertValidAwsRegion.
    let region_ok = !region_raw.is_empty()
        && region_raw.len() <= 32
        && region_raw
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    let region = if region_ok { region_raw } else { "us-east-1" };

    let endpoint = format!("https://q.{region}.amazonaws.com/ListAvailableModels?origin=AI_EDITOR");
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":"API key validation failed"})),
            )
                .into_response();
        }
    };
    let resp = match client
        .get(&endpoint)
        .header("Authorization", format!("Bearer {api_key}"))
        .header("TokenType", "API_KEY")
        .header("Accept", "application/json")
        .header("User-Agent", "AWS-SDK-JS/3.0.0 kiro-ide/1.0.0")
        .header("X-Amz-User-Agent", "aws-sdk-js/3.0.0 kiro-ide/1.0.0")
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":"API key validation failed"})),
            )
                .into_response();
        }
    };
    if !resp.status().is_success() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"API key validation failed"})),
        )
            .into_response();
    }
    let data: Value = read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(Value::Null);
    let models = data.get("models").and_then(Value::as_array);
    if models.map(|a| a.is_empty()).unwrap_or(true) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"API key validation failed"})),
        )
            .into_response();
    }

    // email from JWT if present (best-effort, oracle does same)
    let email = extract_cursor_jwt_user_info(&api_key).0;
    let expires_at = format_iso_from_ms(now_ms().saturating_add(365 * 24 * 60 * 60 * 1000));
    let connection = json!({
        "provider":"kiro",
        "authType":"api_key",
        "accessToken":api_key,
        "refreshToken":Value::Null,
        "expiresAt": expires_at,
        "email": email.map(Value::String).unwrap_or(Value::Null),
        "testStatus":"active",
        "providerSpecificData":{"region":region, "authMethod":"api_key", "provider":"API Key"}
    });
    match state.store.create_provider_connection(&connection) {
        Ok(created) => ok_json(
            json!({"success":true,"connection":{"id":created.get("id").cloned().unwrap_or(Value::Null),"provider":created.get("provider").cloned().unwrap_or(json!("kiro")),"email":created.get("email").cloned().unwrap_or(Value::Null)}}),
        ),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":e}))).into_response(),
    }
}

/// POST /api/oauth/kiro/import — oracle refreshes token (network) then
/// stores connection. 400 preserved.
pub async fn kiro_import(State(state): State<AppState>, body: axum::body::Bytes) -> Response {
    let v = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let refresh_token = match v.get("refreshToken").and_then(Value::as_str) {
        Some(s) if !s.is_empty() => s.trim().to_string(),
        _ => return bad_request("Refresh token is required"),
    };
    let client_id = v
        .get("clientId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let client_secret = v
        .get("clientSecret")
        .and_then(Value::as_str)
        .map(str::to_string);
    let region = v
        .get("region")
        .and_then(Value::as_str)
        .unwrap_or("us-east-1")
        .to_string();
    let profile_arn_req = v
        .get("profileArn")
        .and_then(Value::as_str)
        .map(str::to_string);
    let is_idc = client_id.as_deref().is_some_and(|s| !s.is_empty())
        && client_secret.as_deref().is_some_and(|s| !s.is_empty());
    let http = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    // refresh
    let token_res: Result<Value, String> = async {
        if is_idc {
            let endpoint = format!("https://oidc.{region}.amazonaws.com/token");
            let r = http.post(&endpoint).json(&json!({"clientId":client_id,"clientSecret":client_secret,"refreshToken":refresh_token,"grantType":"refresh_token"})).send().await.map_err(|e| e.to_string())?;
            if !r.status().is_success() { let t = read_text_capped(r, MAX_UPSTREAM_BODY_BYTES).await.unwrap_or_default(); return Err(format!("Token refresh failed: {t}")); }
            r.json::<Value>().await.map_err(|e| e.to_string())
        } else {
            let r = http.post("https://prod.us-east-1.auth.desktop.kiro.dev/refreshToken").json(&json!({"refreshToken":refresh_token})).send().await.map_err(|e| e.to_string())?;
            if !r.status().is_success() { let t = read_text_capped(r, MAX_UPSTREAM_BODY_BYTES).await.unwrap_or_default(); return Err(format!("Token refresh failed: {t}")); }
            r.json::<Value>().await.map_err(|e| e.to_string())
        }
    }.await;
    let token_data = match token_res {
        Ok(v) => v,
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response();
        }
    };
    let access_token = token_data
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let refresh_out = token_data
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or(&refresh_token)
        .to_string();
    let expires_in = token_data
        .get("expiresIn")
        .and_then(Value::as_i64)
        .unwrap_or(3600);
    let profile_arn = profile_arn_req.or_else(|| {
        token_data
            .get("profileArn")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    let email = extract_cursor_jwt_user_info(&access_token).0;
    let auth_method = if is_idc { "idc" } else { "imported" };
    let provider_label = if is_idc { "Enterprise" } else { "Imported" };
    let expires_at = format_iso_from_ms(now_ms() + expires_in * 1000);
    let mut psd = serde_json::Map::new();
    if let Some(arn) = &profile_arn {
        psd.insert("profileArn".into(), Value::String(arn.clone()));
    }
    psd.insert("authMethod".into(), Value::String(auth_method.into()));
    psd.insert("provider".into(), Value::String(provider_label.into()));
    if is_idc {
        if let Some(cid) = &client_id {
            psd.insert("clientId".into(), Value::String(cid.clone()));
        }
        if let Some(cs) = &client_secret {
            psd.insert("clientSecret".into(), Value::String(cs.clone()));
        }
        psd.insert("region".into(), Value::String(region.clone()));
    }
    let conn = json!({
        "provider":"kiro","authType":"oauth","accessToken":access_token,"refreshToken":refresh_out,
        "expiresAt": expires_at,
        "email": email.map(Value::String).unwrap_or(Value::Null),
        "testStatus":"active",
        "providerSpecificData": Value::Object(psd)
    });
    match state.store.create_provider_connection(&conn) {
        Ok(created) => ok_json(
            json!({"success":true,"connection":{"id":created.get("id").cloned().unwrap_or(Value::Null),"provider":created.get("provider").cloned().unwrap_or(json!("kiro")),"email":created.get("email").cloned().unwrap_or(Value::Null)}}),
        ),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":e}))).into_response(),
    }
}

/// GET /api/oauth/kiro/social-authorize — oracle
/// `kiro/social-authorize/route.js`: PKCE + Kiro Cognito login URL.
/// Randomness is the same sha256(time+pid+counter) helper used for
/// machine ids (ponytail: no CSPRNG dep; upgrade to getrandom when a
/// `rand` dep is acceptable for server-side secrets).
pub async fn kiro_social_authorize(Query(q): Query<Map<String, Value>>) -> Response {
    let provider = q.get("provider").and_then(Value::as_str).unwrap_or("");
    if provider != "google" && provider != "github" {
        return bad_request("Invalid provider. Use 'google' or 'github'");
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
    fn rand_b64url(nbytes: usize) -> String {
        use sha2::Digest as _D;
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
        let mut bytes = Vec::new();
        let mut c = 0u32;
        while bytes.len() < nbytes {
            let d = sha2::Sha256::digest(format!("{seed}:{c}").as_bytes());
            bytes.extend_from_slice(&d);
            c += 1;
        }
        b64url(&bytes[..nbytes])
    }
    let code_verifier = rand_b64url(32);
    let digest = {
        use sha2::Digest as _D;
        sha2::Sha256::digest(code_verifier.as_bytes())
    };
    let code_challenge = b64url(&digest);
    let state = rand_b64url(32);
    let idp = if provider == "google" {
        "Google"
    } else {
        "Github"
    };
    let redirect = "kiro://kiro.kiroAgent/authenticate-success";
    let auth_url = format!(
        "https://prod.us-east-1.auth.desktop.kiro.dev/login?idp={idp}&redirect_uri={}&code_challenge={code_challenge}&code_challenge_method=S256&state={state}&prompt=select_account",
        // encodeURIComponent
        redirect.replace(':', "%3A").replace('/', "%2F")
    );
    ok_json(
        json!({"authUrl": auth_url, "state": state, "codeVerifier": code_verifier, "codeChallenge": code_challenge, "provider": provider}),
    )
}

/// POST /api/oauth/kiro/social-exchange — oracle
/// `kiro/social-exchange/route.js`: exchange code at Kiro auth service
/// `/oauth/token` (same redirect_uri), then store connection. 400s preserved.
pub async fn kiro_social_exchange(
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> Response {
    let v = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let code_ok = js_truthy(v.get("code"));
    let verifier_ok = js_truthy(v.get("codeVerifier"));
    if !code_ok || !verifier_ok {
        return bad_request("Missing required fields");
    }
    let provider = v.get("provider").and_then(Value::as_str).unwrap_or("");
    if provider != "google" && provider != "github" {
        return bad_request("Invalid provider");
    }
    let code = v.get("code").and_then(Value::as_str).unwrap_or("");
    let verifier = v.get("codeVerifier").and_then(Value::as_str).unwrap_or("");
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    let resp = match client.post("https://prod.us-east-1.auth.desktop.kiro.dev/oauth/token")
        .json(&json!({"code": code, "code_verifier": verifier, "redirect_uri": "kiro://kiro.kiroAgent/authenticate-success"}))
        .send().await { Ok(r)=>r, Err(e)=> return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e.to_string()}))).into_response() };
    if !resp.status().is_success() {
        let t = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or_default();
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("Token exchange failed: {t}")})),
        )
            .into_response();
    }
    let token_data: Value = match read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES).await {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    let access_token = token_data
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let expires_in = token_data
        .get("expiresIn")
        .and_then(Value::as_i64)
        .unwrap_or(3600);
    let email = extract_cursor_jwt_user_info(&access_token).0;
    let mut psd = serde_json::Map::new();
    if let Some(arn) = token_data.get("profileArn") {
        psd.insert("profileArn".into(), arn.clone());
    }
    psd.insert("authMethod".into(), Value::String(provider.to_string()));
    let label = provider
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + &provider[1..])
        .unwrap_or_default();
    psd.insert("provider".into(), Value::String(label));
    let conn = json!({
        "provider":"kiro","authType":"oauth","accessToken":access_token,
        "refreshToken": token_data.get("refreshToken").cloned().unwrap_or(Value::Null),
        "expiresAt": format_iso_from_ms(now_ms() + expires_in * 1000),
        "email": email.map(Value::String).unwrap_or(Value::Null),
        "providerSpecificData": Value::Object(psd),
        "testStatus":"active"
    });
    match state.store.create_provider_connection(&conn) {
        Ok(created) => ok_json(
            json!({"success":true,"connection":{"id":created.get("id").cloned().unwrap_or(Value::Null),"provider":created.get("provider").cloned().unwrap_or(json!("kiro")),"email":created.get("email").cloned().unwrap_or(Value::Null)}}),
        ),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":e}))).into_response(),
    }
}

/// POST /api/oauth/xiaomi-mimo/api-key — oracle: validate key via
/// `{baseUrl}/models` (soft-fail stores untested), dedup by uid/token/
/// session, store. 400s preserved.
pub async fn xiaomi_mimo_api_key(
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> Response {
    let v = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let key = v
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let mimo_pass = v
        .get("mimoPassToken")
        .and_then(Value::as_str)
        .map(str::to_string);
    let session_only = key.is_empty() && mimo_pass.as_deref().is_some_and(|s| !s.is_empty());
    let has_pass = mimo_pass.as_deref().is_some_and(|s| !s.is_empty());
    if key.is_empty() && !has_pass {
        return bad_request("API key is required");
    }
    if !key.is_empty() && !key.starts_with("sk-") {
        return bad_request("Invalid key format — expected sk- prefix");
    }
    let uid = v.get("uid").and_then(Value::as_str).map(str::to_string);
    let region = v.get("region").and_then(Value::as_str).map(str::to_string);
    let mimo_user_id = v
        .get("mimoUserId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mimo_c_user_id = v
        .get("mimoCUserId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let base_url = v
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("https://api.xiaomimimo.com/v1")
        .trim_end_matches('/')
        .to_string();

    let (validated, model_count) = if !key.is_empty() {
        let (mut val, mut cnt) = (false, 0i64);
        if let Ok(client) = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
        {
            let url = format!("{base_url}/models");
            if let Ok(resp) = client
                .get(&url)
                .header("Authorization", format!("Bearer {key}"))
                .header("X-Mimo-Source", "mimocode-cli")
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(data) = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES).await
                    {
                        cnt = data
                            .get("data")
                            .and_then(Value::as_array)
                            .map(|a| a.len() as i64)
                            .unwrap_or(0);
                        val = true;
                    }
                }
            }
        }
        (val, cnt)
    } else {
        (false, 0)
    };

    // Dedup: same uid email, same token, or session identity+region.
    let connections = state
        .store
        .get_provider_connections(Some("xiaomi-mimo"), None)
        .unwrap_or_default();
    let existing = connections.iter().find(|c| {
        let psd = c.get("providerSpecificData").cloned().unwrap_or(json!({}));
        if let (Some(u), Some(email)) = (&uid, c.get("email").and_then(Value::as_str)) {
            if email == format!("{u}@xiaomi") {
                return true;
            }
        }
        if !key.is_empty() && c.get("accessToken").and_then(Value::as_str) == Some(key.as_str()) {
            return true;
        }
        if session_only {
            if let Some(mid) = &mimo_user_id {
                let exp = psd.get("mimoUserId").and_then(Value::as_str) == Some(mid.as_str());
                let reg_ok = match region.as_deref() {
                    Some(r) => {
                        psd.get("region")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("cn")
                            == r
                    }
                    None => true,
                };
                if exp && reg_ok {
                    return true;
                }
            }
        }
        false
    });

    let expires = format_iso_from_ms(now_ms() + 365 * 24 * 60 * 60 * 1000);
    if let Some(existing) = existing {
        let id = existing
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mut psd = existing
            .get("providerSpecificData")
            .cloned()
            .unwrap_or(json!({}));
        let put = |psd: &mut Value, k: &str, val: Value| {
            if let Some(o) = psd.as_object_mut() {
                o.insert(k.to_string(), val);
            }
        };
        put(
            &mut psd,
            "uid",
            uid.clone()
                .map(Value::String)
                .or_else(|| {
                    existing
                        .get("providerSpecificData")
                        .and_then(|p| p.get("uid"))
                        .cloned()
                })
                .unwrap_or(Value::Null),
        );
        put(
            &mut psd,
            "baseUrl",
            Value::String(if !key.is_empty() {
                base_url.clone()
            } else {
                existing
                    .get("providerSpecificData")
                    .and_then(|p| p.get("baseUrl"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or(base_url.clone())
            }),
        );
        put(
            &mut psd,
            "region",
            Value::String(
                region
                    .clone()
                    .or_else(|| {
                        existing
                            .get("providerSpecificData")
                            .and_then(|p| p.get("region"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| "cn".into()),
            ),
        );
        put(
            &mut psd,
            "authMethod",
            Value::String(if session_only {
                "session".into()
            } else {
                existing
                    .get("providerSpecificData")
                    .and_then(|p| p.get("authMethod"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| "api_key".into())
            }),
        );
        put(
            &mut psd,
            "mimoPassToken",
            mimo_pass
                .clone()
                .map(Value::String)
                .or_else(|| {
                    existing
                        .get("providerSpecificData")
                        .and_then(|p| p.get("mimoPassToken"))
                        .cloned()
                })
                .unwrap_or(Value::Null),
        );
        put(
            &mut psd,
            "mimoUserId",
            mimo_user_id
                .clone()
                .map(Value::String)
                .or_else(|| {
                    existing
                        .get("providerSpecificData")
                        .and_then(|p| p.get("mimoUserId"))
                        .cloned()
                })
                .unwrap_or(Value::Null),
        );
        put(
            &mut psd,
            "mimoCUserId",
            mimo_c_user_id
                .clone()
                .map(Value::String)
                .or_else(|| {
                    existing
                        .get("providerSpecificData")
                        .and_then(|p| p.get("mimoCUserId"))
                        .cloned()
                })
                .unwrap_or(Value::Null),
        );
        put(&mut psd, "modelCount", json!(model_count));
        let mut patch = serde_json::Map::new();
        if !key.is_empty() {
            patch.insert("accessToken".into(), Value::String(key.clone()));
        }
        patch.insert("providerSpecificData".into(), psd);
        if validated {
            patch.insert("testStatus".into(), Value::String("active".into()));
        }
        match state
            .store
            .update_provider_connection(&id, &Value::Object(patch))
        {
            Ok(Some(updated)) => ok_json(
                json!({"success":true,"validated":validated,"modelCount":model_count,"updated":true,"connection":{"id":updated.get("id").cloned().unwrap_or(Value::Null),"provider":updated.get("provider").cloned().unwrap_or(json!("xiaomi-mimo")),"email":updated.get("email").cloned().unwrap_or(Value::Null),"displayName":updated.get("displayName").cloned().unwrap_or(Value::Null)}}),
            ),
            Ok(None) => (
                StatusCode::NOT_FOUND,
                Json(json!({"error":"Connection not found"})),
            )
                .into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":e}))).into_response(),
        }
    } else {
        let auth_type = if session_only { "oauth" } else { "api_key" };
        let email = uid.as_ref().map(|u| format!("{u}@xiaomi"));
        let display = if let Some(u) = &uid {
            format!("Xiaomi {u}{}", if session_only { " (Session)" } else { "" })
        } else {
            "Xiaomi MiMo".to_string()
        };
        let test_status = if validated || session_only {
            "active"
        } else {
            "untested"
        };
        let conn = json!({
            "provider":"xiaomi-mimo","authType":auth_type,
            "accessToken": if key.is_empty() { Value::Null } else { Value::String(key.clone()) },
            "refreshToken": Value::Null, "expiresAt": expires,
            "email": email.map(Value::String).unwrap_or(Value::Null),
            "displayName": display, "testStatus": test_status,
            "providerSpecificData": {
                "uid": uid.map(Value::String).unwrap_or(Value::Null),
                "baseUrl": base_url, "authMethod": if session_only {"session"} else {"api_key"},
                "provider": if session_only {"Session Login"} else {"API Key"},
                "region": region.unwrap_or_else(|| "cn".into()), "modelCount": model_count,
                "mimoPassToken": mimo_pass.map(Value::String).unwrap_or(Value::Null),
                "mimoUserId": mimo_user_id.map(Value::String).unwrap_or(Value::Null),
                "mimoCUserId": mimo_c_user_id.map(Value::String).unwrap_or(Value::Null),
            }
        });
        match state.store.create_provider_connection(&conn) {
            Ok(created) => ok_json(
                json!({"success":true,"validated":validated,"modelCount":model_count,"connection":{"id":created.get("id").cloned().unwrap_or(Value::Null),"provider":created.get("provider").cloned().unwrap_or(json!("xiaomi-mimo")),"email":created.get("email").cloned().unwrap_or(Value::Null),"displayName":created.get("displayName").cloned().unwrap_or(Value::Null)}}),
            ),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":e}))).into_response(),
        }
    }
}

/// POST /api/oauth/zed/import — oracle: validate token by calling Zed
/// `/client/users/me` with the zed-user-auth header, then save.
pub async fn zed_import(State(state): State<AppState>, body: axum::body::Bytes) -> Response {
    let v = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let access_token = v
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if access_token.is_empty() {
        return bad_request("Access token is required");
    }
    let user_id_raw = v.get("userId").cloned().unwrap_or(Value::Null);
    let user_id = match &user_id_raw {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_string(),
        other => other.to_string(),
    };
    if user_id.is_empty() {
        return bad_request("User id is required");
    }
    let system_id = v
        .get("systemId")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!(
                "{:x}{:x}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0),
                std::process::id()
            )
        });
    // validate via Zed users/me (oracle: fetchZedAuthenticatedUser)
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    let user_url = std::env::var("ZED_USER_URL")
        .unwrap_or_else(|_| "https://cloud.zed.dev/client/users/me".to_string());
    let mut req = client
        .get(&user_url)
        .header("Accept", "application/json")
        .header(
            "Authorization",
            format!("zed-user {user_id}:{access_token}"),
        );
    req = req.header("x-zed-system-id", &system_id);
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": format!("Zed token validation failed: {e}")})),
            )
                .into_response();
        }
    };
    if !resp.status().is_success() {
        let msg = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or_else(|_| "Zed token validation failed".into());
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": msg.chars().take(200).collect::<String>()})),
        )
            .into_response();
    }
    let user_info: Value = read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(json!({}));
    let email = user_info
        .get("email")
        .and_then(Value::as_str)
        .map(str::to_string);
    let display_name = user_info
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| user_info.get("display_name").and_then(Value::as_str))
        .or_else(|| user_info.get("username").and_then(Value::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| format!("Zed {user_id}"));
    // resolveZedOrganizationId: default_organization_id / defaultOrganizationId,
    // then organizations[] (personal/first) or .id — best-effort.
    let org_id = user_info
        .get("default_organization_id")
        .and_then(Value::as_str)
        .or_else(|| {
            user_info
                .get("defaultOrganizationId")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            user_info
                .get("default_organization")
                .and_then(|o| o.as_str().or_else(|| o.get("id").and_then(Value::as_str)))
        })
        .or_else(|| {
            let orgs = user_info.get("organizations").and_then(Value::as_array)?;
            let pick = orgs
                .iter()
                .find(|o| o.get("personal").and_then(Value::as_bool) == Some(true))
                .or_else(|| orgs.first())?;
            pick.as_str()
                .or_else(|| pick.get("id").and_then(Value::as_str))
        })
        .map(str::to_string)
        .unwrap_or_default();
    let conn = json!({
        "provider":"zed","authType":"oauth","accessToken":access_token,"refreshToken":Value::Null,"expiresAt":Value::Null,
        "email": email.clone().map(Value::String).unwrap_or(Value::Null),
        "displayName": display_name,
        "providerSpecificData":{"authMethod":"imported","userId":user_id,"systemId":system_id,"organizationId":org_id},
        "testStatus":"active"
    });
    match state.store.create_provider_connection(&conn) {
        Ok(created) => ok_json(
            json!({"success":true,"connection":{"id":created.get("id").cloned().unwrap_or(Value::Null),"provider":created.get("provider").cloned().unwrap_or(json!("zed")),"email":created.get("email").cloned().unwrap_or(Value::Null),"displayName":created.get("displayName").cloned().unwrap_or(Value::Null)}}),
        ),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
}

// ---------------------------------------------------------------------------
// 501-only endpoints (browser / device / proxy / manual-code flows).
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// xAI / Xiaomi / Zed manual + session helpers (oracle:
// `[provider]/[action]/route.js`, `lib/oauth/providers/{xai,zed,xiaomi-mimo}.js`,
// `lib/oauth/utils/server.js`). Process-global session maps mirror the
// oracle's module-level Maps/singletons; AppState has no session slot and
// only this file may change. ponytail: upgrade to an AppState field if
// multi-router isolation is needed. Secrets (verifiers/keys) never leave
// via poll-status payloads.
// ---------------------------------------------------------------------------

const XAI_CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const XAI_DISCOVERY_URL: &str = "https://auth.x.ai/.well-known/openid-configuration";
const XAI_FALLBACK_TOKEN_URL: &str = "https://auth.x.ai/oauth2/token";

/// Pending server-side exchange session (oracle `pendingExchanges` /
/// `xaiPendingExchanges`, server.js:158-179,306-327). `code_verifier`
/// is a secret: it never leaves via poll-status.
#[derive(Clone)]
struct ProxySession {
    state: String,
    code_verifier: String,
    redirect_uri: String,
    status: String,
    connection_id: Option<String>,
    email: Option<String>,
    error: Option<String>,
}

fn codex_sessions() -> &'static std::sync::Mutex<std::collections::HashMap<String, ProxySession>> {
    static S: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, ProxySession>>,
    > = std::sync::OnceLock::new();
    S.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn xai_sessions() -> &'static std::sync::Mutex<std::collections::HashMap<String, ProxySession>> {
    static S: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, ProxySession>>,
    > = std::sync::OnceLock::new();
    S.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Oracle `registerCodexSession`/`registerXaiSession`: all three
/// fields required, returns whether registration happened.
fn register_proxy_session(
    provider: ProxyProvider,
    state: &str,
    code_verifier: &str,
    redirect_uri: &str,
) -> bool {
    if state.is_empty() || code_verifier.is_empty() || redirect_uri.is_empty() {
        return false;
    }
    let map = match provider {
        ProxyProvider::Codex => codex_sessions(),
        _ => xai_sessions(),
    };
    map.lock().unwrap_or_else(|e| e.into_inner()).insert(
        state.to_string(),
        ProxySession {
            state: state.to_string(),
            code_verifier: code_verifier.to_string(),
            redirect_uri: redirect_uri.to_string(),
            status: "pending".into(),
            connection_id: None,
            email: None,
            error: None,
        },
    );
    true
}

fn form_encode(pairs: &[(&str, &str)]) -> String {
    fn enc(s: &str) -> String {
        let mut out = String::new();
        for &b in s.as_bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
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

async fn xai_token_url() -> Result<String, String> {
    if let Ok(url) = std::env::var("XAI_TOKEN_URL") {
        if !url.trim().is_empty() {
            return Ok(url);
        }
    }
    // discoverXaiEndpoints(): fetch discovery, validate token_endpoint as an
    // xAI https URL; any failure falls back to the static token URL.
    let fallback = XAI_FALLBACK_TOKEN_URL.to_string();
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(_) => return Ok(fallback),
    };
    let resp = client
        .get(XAI_DISCOVERY_URL)
        .header("Accept", "application/json")
        .send()
        .await;
    if let Ok(resp) = resp {
        if resp.status().is_success() {
            if let Ok(data) = read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES).await {
                if let Some(raw) = data.get("token_endpoint").and_then(Value::as_str) {
                    if let Ok(u) =
                        openproxy_auth::oauth::provider_helpers::validate_xai_o_auth_endpoint(
                            raw,
                            "token_endpoint",
                        )
                    {
                        return Ok(u);
                    }
                }
            }
        }
    }
    Ok(fallback)
}

async fn xai_exchange_tokens(token_url: &str, form: &str) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(token_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(form.to_string())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or_default();
        return Err(format!("xAI token exchange failed: {text}"));
    }
    read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| e.to_string())
}

/// Oracle `xai.mapTokens` + route connection shaping
/// (`{provider:"xai", authType:"oauth", ...tokenData, expiresAt, testStatus:"active"}`).
fn xai_connection(tokens: &Value) -> Value {
    let email = openproxy_auth::oauth::provider_helpers::decode_xai_id_token_email(
        tokens.get("id_token").and_then(Value::as_str).unwrap_or(""),
    )
    .and_then(|v| v.as_str().map(str::to_string));
    let mut conn = Map::new();
    conn.insert("provider".into(), Value::String("xai".into()));
    conn.insert("authType".into(), Value::String("oauth".into()));
    if let Some(at) = tokens.get("access_token") {
        if !at.is_null() {
            conn.insert("accessToken".into(), at.clone());
        }
    }
    if let Some(rt) = tokens.get("refresh_token") {
        if !rt.is_null() {
            conn.insert("refreshToken".into(), rt.clone());
        }
    }
    if let Some(exp) = tokens.get("expires_in").and_then(Value::as_i64) {
        conn.insert(
            "expiresAt".into(),
            Value::String(format_iso_from_ms(now_ms() + exp * 1000)),
        );
    } else {
        conn.insert("expiresAt".into(), Value::Null);
    }
    if let Some(em) = email {
        conn.insert("email".into(), Value::String(em));
    }
    if let Some(idt) = tokens.get("id_token") {
        if !idt.is_null() {
            conn.insert("providerSpecificData".into(), json!({"idToken": idt}));
        }
    }
    conn.insert("testStatus".into(), Value::String("active".into()));
    conn.insert("isActive".into(), Value::Bool(true));
    Value::Object(conn)
}

#[derive(Clone)]
struct XiaomiSession {
    status: String,
    result: Option<Value>,
    error: Option<String>,
}

fn xiaomi_sessions() -> &'static std::sync::Mutex<std::collections::HashMap<String, XiaomiSession>>
{
    static S: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, XiaomiSession>>,
    > = std::sync::OnceLock::new();
    S.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn uid_to_string(uid: &Value) -> String {
    match uid {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[derive(Clone)]
struct ZedSession {
    state: String,
    /// Encoded RSA private key verifier — SECRET, never serialized.
    code_verifier: String,
    system_id: Option<String>,
    status: String,
    connection_id: Option<String>,
    email: Option<String>,
    error: Option<String>,
}

fn zed_sessions() -> &'static std::sync::Mutex<Option<ZedSession>> {
    static S: std::sync::OnceLock<std::sync::Mutex<Option<ZedSession>>> =
        std::sync::OnceLock::new();
    S.get_or_init(|| std::sync::Mutex::new(None))
}

fn register_zed_session(state: &str, code_verifier: Option<&str>, system_id: Option<&str>) -> bool {
    if state.is_empty() || code_verifier.is_none_or(|s| s.is_empty()) {
        return false;
    }
    let mut guard = zed_sessions().lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(ZedSession {
        state: state.to_string(),
        code_verifier: code_verifier.unwrap_or_default().to_string(),
        system_id: system_id.map(str::to_string),
        status: "pending".into(),
        connection_id: None,
        email: None,
        error: None,
    });
    true
}

fn zed_parse_callback(code: &str) -> Result<(String, String), String> {
    let parsed =
        openproxy_providers::zed_auth::parse_zed_callback_payload(Value::String(code.to_string()))?;
    let user_id = parsed
        .get("userId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default();
    let enc = parsed
        .get("encryptedAccessToken")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default();
    if user_id.is_empty() || enc.is_empty() {
        return Err("Zed callback must include user_id and access_token".into());
    }
    Ok((user_id, enc))
}

fn rsa_decrypt_zed(encrypted_b64url: &str, verifier: &str) -> Result<String, String> {
    // Oracle `decryptZedAccessToken` (.zedAuth.orig.js:116-142):
    // RSAES-OAEP-SHA256 with PKCS#1 v1.5 fallback + UTF-8 check.
    openproxy_auth::rsa_keys::decrypt_zed_access_token(encrypted_b64url, verifier)
}

async fn fetch_zed_user(access_token: &str, user_id: &str, system_id: &str) -> Option<Value> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .ok()?;
    let user_url = std::env::var("ZED_USER_URL")
        .unwrap_or_else(|_| "https://cloud.zed.dev/client/users/me".to_string());
    let mut req = client
        .get(&user_url)
        .header("Accept", "application/json")
        .header(
            "Authorization",
            format!("zed-user {user_id}:{access_token}"),
        );
    if !system_id.is_empty() {
        req = req.header("x-zed-system-id", system_id);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    read_json_capped::<Value>(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .ok()
}

fn zed_org_id(_credentials_psd_org: Option<&str>, user_info: Option<&Value>) -> String {
    let creds = json!({"providerSpecificData": {}});
    let ui = user_info.cloned().unwrap_or(Value::Null);
    openproxy_providers::zed_auth::resolve_zed_organization_id(creds, Some(ui))
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

async fn zed_exchange_inner(
    code: &str,
    code_verifier: &str,
    meta_system_id: Option<&str>,
) -> Result<Value, (StatusCode, String)> {
    let (user_id, encrypted) =
        zed_parse_callback(code).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let access_token = rsa_decrypt_zed(&encrypted, code_verifier)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let system_id = meta_system_id.unwrap_or("").to_string();
    let user_info = fetch_zed_user(&access_token, &user_id, &system_id).await;
    let email = user_info
        .as_ref()
        .and_then(|u| u.get("email"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let display_name = user_info
        .as_ref()
        .and_then(|u| u.get("name"))
        .or_else(|| user_info.as_ref().and_then(|u| u.get("display_name")))
        .map(|s| s.to_string());
    let org_id = zed_org_id(None, user_info.as_ref());
    let mut conn = Map::new();
    conn.insert("provider".into(), Value::String("zed".into()));
    conn.insert("authType".into(), Value::String("oauth".into()));
    conn.insert("accessToken".into(), Value::String(access_token));
    conn.insert("refreshToken".into(), Value::Null);
    conn.insert("expiresAt".into(), Value::Null);
    if let Some(em) = &email {
        conn.insert("email".into(), Value::String(em.clone()));
    }
    if let Some(dn) = &display_name {
        conn.insert("displayName".into(), Value::String(dn.clone()));
    }
    conn.insert(
        "providerSpecificData".into(),
        json!({
            "authMethod": "oauth",
            "userId": user_id,
            "systemId": system_id,
            "organizationId": org_id,
        }),
    );
    conn.insert("testStatus".into(), Value::String("active".into()));
    conn.insert("isActive".into(), Value::Bool(true));
    Ok(Value::Object(conn))
}

/// POST /api/oauth/codex/stop-proxy — oracle `stopCodexProxy()`
/// (route.js:222-228): close the loopback listener, `{success:true}`.
/// The web UI calls this with GET; see B2-routes.txt for the GET
/// registration the coordinator must add.
pub async fn codex_stop_proxy() -> Response {
    stop_loopback_proxy(ProxyProvider::Codex);
    ok_json(json!({"success": true}))
}

/// POST /api/oauth/xai/manual-code — oracle `[provider]/[action]/route.js:49-86`
/// (`completeXaiManualCode`): look up the registered xAI session, exchange the
/// pasted auth code at `XAI_CONFIG.tokenUrl` with the oracle's exact form
/// body, persist via `mapTokens` shaping, clear the session. A missing
/// session (or missing code) is a client error: 400, consistent with the
/// sibling zed/xiaomi handlers' missing-field/state 400s — a deliberate
/// deviation from the oracle, whose outer catch maps the throw to 500.
pub async fn xai_manual_code(State(state): State<AppState>, body: axum::body::Bytes) -> Response {
    let v = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let code = v
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let state_val = v
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let session = if state_val.is_empty() {
        None
    } else {
        xai_sessions()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&state_val)
            .cloned()
    };
    // getXaiSessionStatus(state) -> null when state falsy or absent; the
    // oracle then throws and the route catch maps it to 500, but no/expired
    // session is the caller's stale state, not a server fault: 400 like the
    // sibling handlers. ponytail: no AppState session slot exists, so
    // registration lives in a process map (mirrors the oracle's
    // module-global Map); upgrade to an AppState field if multi-router
    // session isolation is ever required.
    let Some(session) = session else {
        return bad_request(
            "xAI OAuth session not found; restart the login flow and paste the code again",
        );
    };
    if code.is_empty() {
        return bad_request("Missing xAI authorization code");
    }
    let clear = |s: &str| {
        xai_sessions()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(s);
    };
    let token_url = match xai_token_url().await {
        Ok(u) => u,
        Err(e) => {
            clear(&state_val);
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response();
        }
    };
    let form = form_encode(&[
        ("grant_type", "authorization_code"),
        ("client_id", XAI_CLIENT_ID),
        ("code", &code),
        ("redirect_uri", &session.redirect_uri),
        ("code_verifier", &session.code_verifier),
    ]);
    let tokens = match xai_exchange_tokens(&token_url, &form).await {
        Ok(t) => t,
        Err(e) => {
            clear(&state_val);
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response();
        }
    };
    let conn = xai_connection(&tokens);
    match state.store.create_provider_connection(&conn) {
        Ok(created) => {
            clear(&state_val);
            ok_json(json!({
                "success": true,
                "connection": {
                    "id": created.get("id").cloned().unwrap_or(Value::Null),
                    "provider": created.get("provider").cloned().unwrap_or(json!("xai")),
                    "email": created.get("email").cloned().unwrap_or(Value::Null),
                    "displayName": created.get("displayName").cloned().unwrap_or(Value::Null),
                }
            }))
        }
        Err(e) => {
            clear(&state_val);
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response()
        }
    }
}

/// POST /api/oauth/xai/stop-proxy — oracle `stopXaiProxy()`.
pub async fn xai_stop_proxy() -> Response {
    stop_loopback_proxy(ProxyProvider::Xai);
    ok_json(json!({"success": true}))
}

/// GET /api/oauth/xiaomi-mimo/authorize — oracle `[provider]/[action]/route.js:100-125`.
/// The oracle starts a local callback proxy (`startXiaomiMimoProxy`) and
/// registers the X25519 session before returning the authorize URL. This
/// Rust server has no loopback callback listener (and only this file may
/// change), so starting a real proxy is not possible here: we return the
/// oracle's 500 shape rather than a fake success with a dead callback URL.
/// ponytail: wire a TcpListener callback server + session registration when
/// start-proxy routing ownership allows it.
pub async fn xiaomi_mimo_authorize(Query(_q): Query<Map<String, Value>>) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({"error": "Failed to start callback server: port_busy"})),
    )
        .into_response()
}

/// POST /api/oauth/xiaomi-mimo/exchange — oracle `[provider]/[action]/route.js:382-440`:
/// no token exchange; read the decrypted session result and persist a
/// `xiaomi-mimo` oauth connection (365d expiry, `mimoPassToken` fields null
/// when the Desktop cookie store is unavailable — same as the oracle's
/// try/catch around `readDesktopPassToken`).
pub async fn xiaomi_mimo_exchange(
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> Response {
    let v = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let state_val = v
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if state_val.is_empty() {
        return bad_request("Missing state");
    }
    let (result, session_error) = {
        let guard = xiaomi_sessions().lock().unwrap_or_else(|e| e.into_inner());
        match guard.get(&state_val) {
            Some(s) if s.status == "done" => (s.result.clone(), None),
            Some(s) => (None, s.error.clone()),
            None => (None, None),
        }
    };
    let Some(result) = result else {
        let msg = session_error.filter(|s| !s.is_empty()).unwrap_or_else(|| {
            "OAuth session not completed. Please restart the login flow.".to_string()
        });
        return bad_request(msg);
    };
    let uid = result.get("uid").cloned().unwrap_or(Value::Null);
    let access_token = result.get("accessToken").cloned().unwrap_or(Value::Null);
    let base_url_val = result
        .get("baseUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://api.xiaomimimo.com/v1")
        .to_string();
    // readDesktopPassToken() is best-effort in the oracle; fields stay
    // null when Desktop's cookie store is absent/locked rather than
    // failing the whole exchange.
    let desktop = crate::usage_routes::read_mimo_desktop_cookies();
    let jar_str = |name: &str| {
        desktop
            .as_ref()
            .and_then(|jar| jar.get(name))
            .filter(|v| !v.is_empty())
            .map(|v| Value::String(v.clone()))
            .unwrap_or(Value::Null)
    };
    let conn = json!({
        "provider": "xiaomi-mimo",
        "authType": "oauth",
        "accessToken": access_token,
        "refreshToken": Value::Null,
        "expiresAt": format_iso_from_ms(now_ms() + 365 * 24 * 60 * 60 * 1000),
        "email": if js_truthy(Some(&uid)) { Value::String(format!("{}@xiaomi", uid_to_string(&uid))) } else { Value::Null },
        "displayName": if js_truthy(Some(&uid)) { Value::String(format!("Xiaomi {}", uid_to_string(&uid))) } else { Value::String("Xiaomi MiMo".to_string()) },
        "providerSpecificData": {
            "uid": if js_truthy(Some(&uid)) { uid.clone() } else { Value::Null },
            "baseUrl": base_url_val,
            "authMethod": "oauth",
            "mimoPassToken": jar_str("passToken"),
            "mimoUserId": jar_str("userId"),
            "mimoCUserId": jar_str("cUserId"),
        },
        "testStatus": "active",
    });
    let clear = |s: &str| {
        xiaomi_sessions()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(s);
    };
    match state.store.create_provider_connection(&conn) {
        Ok(created) => {
            clear(&state_val);
            ok_json(json!({
                "success": true,
                "connection": {
                    "id": created.get("id").cloned().unwrap_or(Value::Null),
                    "provider": created.get("provider").cloned().unwrap_or(json!("xiaomi-mimo")),
                    "email": created.get("email").cloned().unwrap_or(Value::Null),
                    "displayName": created.get("displayName").cloned().unwrap_or(Value::Null),
                }
            }))
        }
        Err(e) => {
            clear(&state_val);
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response()
        }
    }
}

/// GET /api/oauth/xiaomi-mimo/poll-status — oracle `[provider]/[action]/route.js:184-218`:
/// unknown / pending / done (survives until /exchange) / error (cleared).
pub async fn xiaomi_mimo_poll_status(Query(q): Query<Map<String, Value>>) -> Response {
    let state_val = q.get("state").and_then(Value::as_str).unwrap_or("");
    if state_val.is_empty() {
        return bad_request("Missing state");
    }
    let payload: Value = {
        let guard = xiaomi_sessions().lock().unwrap_or_else(|e| e.into_inner());
        match guard.get(state_val) {
            None => json!({"status": "unknown"}),
            Some(s) if s.status == "pending" => json!({"status": "pending"}),
            Some(s) if s.status == "done" => json!({
                "status": "done",
                "result": s.result.clone().unwrap_or(Value::Null),
                "error": s.error.clone().map(Value::String).unwrap_or(Value::Null),
            }),
            Some(s) => json!({
                "status": s.status.clone(),
                "result": s.result.clone().unwrap_or(Value::Null),
                "error": s.error.clone().map(Value::String).unwrap_or(Value::Null),
            }),
        }
    };
    if payload.get("status").and_then(Value::as_str) == Some("error") {
        xiaomi_sessions()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(state_val);
    }
    ok_json(payload)
}

/// POST /api/oauth/zed/exchange — oracle `[provider]/[action]/route.js:377-550`
/// generic exchange with `zed.exchangeToken` + `postExchange`/`mapTokens`
/// parse the pasted callback payload, decrypt
/// the RSA-encrypted access token with the per-attempt private key verifier,
/// fetch `/client/users/me` (best-effort), resolve the organization, persist.
/// Missing fields keep the oracle 400; decrypt/parse failures surface as 500.
pub async fn zed_exchange(State(state): State<AppState>, body: axum::body::Bytes) -> Response {
    let v = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let code = match v.get("code") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        _ => return bad_request("Missing required fields"),
    };
    let code_verifier = match v.get("codeVerifier") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => return bad_request("Missing required fields"),
    };
    let meta_system_id = v
        .get("systemId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    match zed_exchange_inner(&code, &code_verifier, meta_system_id.as_deref()).await {
        Ok(conn) => match state.store.create_provider_connection(&conn) {
            Ok(created) => ok_json(json!({
                "success": true,
                "connection": {
                    "id": created.get("id").cloned().unwrap_or(Value::Null),
                    "provider": created.get("provider").cloned().unwrap_or(json!("zed")),
                    "email": created.get("email").cloned().unwrap_or(Value::Null),
                    "displayName": created.get("displayName").cloned().unwrap_or(Value::Null),
                }
            })),
            Err(e) => {
                (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response()
            }
        },
        Err((status, msg)) => (status, Json(json!({"error": msg}))).into_response(),
    }
}

/// GET /api/oauth/zed/poll-status — oracle `[provider]/[action]/route.js:184-218`:
/// unknown / pending / terminal (done|error clears singleton).
pub async fn zed_poll_status(Query(q): Query<Map<String, Value>>) -> Response {
    let state_val = q.get("state").and_then(Value::as_str).unwrap_or("");
    if state_val.is_empty() {
        return bad_request("Missing state");
    }
    let snapshot = {
        let guard = zed_sessions().lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().and_then(|s| {
            if s.state != state_val {
                None
            } else {
                Some(s.clone())
            }
        })
    };
    let Some(s) = snapshot else {
        return ok_json(json!({"status": "unknown"}));
    };
    if s.status == "done" || s.status == "error" {
        let mut guard = zed_sessions().lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|cur| cur.state == state_val) {
            *guard = None;
        }
        let mut payload = Map::new();
        payload.insert("state".into(), Value::String(s.state));
        payload.insert("status".into(), Value::String(s.status.clone()));
        if let Some(cid) = &s.connection_id {
            payload.insert("connectionId".into(), Value::String(cid.clone()));
        }
        if let Some(em) = &s.email {
            payload.insert("email".into(), Value::String(em.clone()));
        }
        if let Some(err) = &s.error {
            payload.insert("error".into(), Value::String(err.clone()));
        }
        return ok_json(Value::Object(payload));
    }
    ok_json(json!({"status": s.status}))
}

/// POST /api/oauth/zed/register-session — oracle `[provider]/[action]/route.js:363-375`:
/// register the RSA proxy session out-of-URL (`state` required; `{success:false}`
/// when state or codeVerifier missing).
pub async fn zed_register_session(body: axum::body::Bytes) -> Response {
    let v = match parse_body_bytes(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let state_val = v
        .get("state")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default();
    if state_val.is_empty() {
        return bad_request("Missing state");
    }
    let code_verifier = v
        .get("codeVerifier")
        .and_then(Value::as_str)
        .map(str::to_string);
    let system_id = v
        .get("systemId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let ok = register_zed_session(&state_val, code_verifier.as_deref(), system_id.as_deref());
    ok_json(json!({"success": ok}))
}

/// GET /api/oauth/zed/start-proxy — oracle `startZedProxy(preferredPort)`
/// (server.js:671-794, route.js:151-158): bind 127.0.0.1 on
/// `native_app_port` (default 58443), random-port fallback when busy,
/// `{success, port, callbackUrl}`.
pub async fn zed_start_proxy(
    State(state): State<AppState>,
    Query(q): Query<Map<String, Value>>,
) -> Response {
    let preferred = q
        .get("native_app_port")
        .and_then(Value::as_str)
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(ZED_DEFAULT_PORT);
    match start_loopback_proxy(ProxyProvider::Zed, preferred, true, 0, state.store.clone()).await {
        Ok(port) => ok_json(json!({
            "success": true,
            "port": port,
            "callbackUrl": format!("http://127.0.0.1:{port}/"),
        })),
        Err(reason) => ok_json(json!({"success": false, "reason": reason})),
    }
}

/// POST /api/oauth/zed/stop-proxy — oracle `stopZedProxy()`: close the
/// listener and clear the registered session.
pub async fn zed_stop_proxy() -> Response {
    stop_loopback_proxy(ProxyProvider::Zed);
    {
        let mut guard = zed_sessions().lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }
    ok_json(json!({"success": true}))
}

// ---------------------------------------------------------------------------
// Generic /api/oauth/{provider}/{action} handlers.
// ---------------------------------------------------------------------------

/// POST /api/oauth/{provider}/exchange — generic OAuth exchange
/// (see generic_oauth_routes.rs; zed/xiaomi-mimo delegate back to
/// their dedicated handlers there).
pub async fn provider_exchange(
    State(state): State<AppState>,
    AxPath(provider): AxPath<String>,
    body: axum::body::Bytes,
) -> Response {
    generic_oauth_routes::provider_exchange(State(state), AxPath(provider), body).await
}

/// Map a lease-core error message back to the oracle AuthLeaseError
/// code (`minimaxCodeLease.js` frozen messages; capability/socket
/// failures are BROKER_UNAVAILABLE).
fn lease_error_code(message: &str) -> &'static str {
    match message {
        "Desktop authentication is required." => "AUTH_REQUIRED",
        "Desktop authentication integration is unavailable." => "BROKER_UNAVAILABLE",
        "Desktop authentication capability was rejected." => "CAPABILITY_REJECTED",
        "Desktop authentication protocol is incompatible." => "PROTOCOL_MISMATCH",
        "Desktop authentication request is invalid." => "INVALID_REQUEST",
        _ if message.starts_with("Cannot read capability file")
            || message.starts_with("Capability file has unexpected content")
            || message.contains("broker")
            || message.contains("Broker") =>
        {
            "BROKER_UNAVAILABLE"
        }
        _ => "INTERNAL_ERROR",
    }
}

fn lease_data_dir(body: &Value) -> String {
    match body.get("dataDir").and_then(Value::as_str) {
        Some(d) if !d.trim().is_empty() => d.trim().to_string(),
        _ => openproxy_providers::minimax_code_lease::resolve_mcode_data_dir(Value::Null)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default(),
    }
}

/// POST /api/oauth/{provider}/lease-connect — oracle
/// `[provider]/[action]/route.js:327-361`: validate the desktop broker
/// lease up front (409 `{error, code}` on failure), then idempotently
/// create/reuse the `mcode-lease` connection for (provider, dataDir).
pub async fn provider_lease_connect(
    State(state): State<AppState>,
    AxPath(provider): AxPath<String>,
    body: axum::body::Bytes,
) -> Response {
    if provider != "minimax-code" && provider != "minimax-code-global" {
        return bad_request("lease-connect only supported for minimax-code/minimax-code-global");
    }
    let v = if body.is_empty() {
        json!({})
    } else {
        match parse_body_bytes(body) {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
    let data_dir = lease_data_dir(&v);
    if let Err(e) =
        openproxy_providers::minimax_code_lease::request_lease(json!(data_dir), None, None).await
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": e, "code": lease_error_code(&e)})),
        )
            .into_response();
    }
    // resolveLeaseEndpoint throws INVALID_REQUEST on non-absolute override.
    if let Err(e) =
        openproxy_providers::minimax_code_lease::resolve_lease_endpoint(json!(data_dir), None)
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": e, "code": lease_error_code(&e)})),
        )
            .into_response();
    }
    let existing = state
        .store
        .get_provider_connections(Some(&provider), None)
        .unwrap_or_default()
        .into_iter()
        .find(|c| {
            c.get("authType").and_then(Value::as_str) == Some("mcode-lease")
                && openproxy_providers::minimax_code_lease::resolve_mcode_data_dir(c.clone())
                    .ok()
                    .and_then(|d| d.as_str().map(str::to_string))
                    .as_deref()
                    == Some(data_dir.as_str())
        });
    if let Some(existing) = existing {
        return ok_json(json!({
            "success": true,
            "connection": {
                "id": existing.get("id").cloned().unwrap_or(Value::Null),
                "provider": existing.get("provider").cloned().unwrap_or(json!(provider)),
            },
            "reused": true,
        }));
    }
    let conn = json!({
        "provider": provider,
        "authType": "mcode-lease",
        "name": if provider == "minimax-code-global" {
            "MiniMax Desktop (Lease, Global)"
        } else {
            "MiniMax Desktop (Lease)"
        },
        "providerSpecificData": {"mcodeDataDir": data_dir},
        "testStatus": "active",
    });
    match state.store.create_provider_connection(&conn) {
        Ok(created) => ok_json(json!({
            "success": true,
            "connection": {
                "id": created.get("id").cloned().unwrap_or(Value::Null),
                "provider": created.get("provider").cloned().unwrap_or(json!(provider)),
            },
        })),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e })),
        )
            .into_response(),
    }
}

/// GET /api/oauth/{provider}/lease-status — oracle
/// `[provider]/[action]/route.js:290-306`: read-only desktop broker
/// probe. Registered in `lib.rs` as
/// `GET /api/oauth/{provider}/lease-status`.
pub async fn provider_lease_status(
    AxPath(provider): AxPath<String>,
    Query(q): Query<Map<String, Value>>,
) -> Response {
    if provider != "minimax-code" && provider != "minimax-code-global" {
        return bad_request("lease-status only supported for minimax-code/minimax-code-global");
    }
    let data_dir = match q.get("data_dir").and_then(Value::as_str) {
        Some(d) if !d.trim().is_empty() => d.trim().to_string(),
        _ => lease_data_dir(&json!({})),
    };
    match openproxy_providers::minimax_code_lease::request_status(json!(data_dir), None).await {
        Ok(status) => {
            let mut out = json!({"found": true, "dataDir": data_dir});
            if let (Some(o), Some(s)) = (out.as_object_mut(), status.as_object()) {
                for (k, v) in s {
                    o.insert(k.clone(), v.clone());
                }
            }
            ok_json(out)
        }
        Err(e) => ok_json(json!({
            "found": false,
            "dataDir": data_dir,
            "error": lease_error_code(&e),
            "message": e,
        })),
    }
}

/// POST /api/oauth/{provider}/poll — generic device-code polling
/// (see generic_oauth_routes.rs).
pub async fn provider_poll(
    State(state): State<AppState>,
    AxPath(provider): AxPath<String>,
    body: axum::body::Bytes,
) -> Response {
    generic_oauth_routes::provider_poll(State(state), AxPath(provider), body).await
}

/// GET /api/oauth/{provider}/poll-status — oracle route.js:184-218:
/// unknown / pending / done|error (terminal clears the session).
/// Codex/xAI sessions are the proxy-registered ones; the payload
/// carries state/status/connectionId/email/error only — never the
/// code verifier (the oracle spreads the session object, leaking it;
/// that part is deliberately not reproduced).
pub async fn provider_poll_status(
    AxPath(provider): AxPath<String>,
    Query(q): Query<Map<String, Value>>,
) -> Response {
    const SUPPORTED: [&str; 6] = ["codex", "xai", "trae", "windsurf", "zed", "xiaomi-mimo"];
    if !SUPPORTED.contains(&provider.as_str()) {
        return bad_request("Poll only supported for codex/xai/trae/windsurf/zed/xiaomi-mimo");
    }
    let state = q.get("state").and_then(Value::as_str).unwrap_or("");
    if state.is_empty() {
        return bad_request("Missing state");
    }
    if provider == "zed" {
        let mut q2 = Map::new();
        q2.insert("state".into(), Value::String(state.to_string()));
        return zed_poll_status(Query(q2)).await;
    }
    if provider != "codex" && provider != "xai" {
        // trae/windsurf/xiaomi-mimo have their own handlers/sessions;
        // no session can exist here, so unknown is the honest shape.
        return ok_json(json!({"status": "unknown"}));
    }
    let map = if provider == "codex" {
        codex_sessions()
    } else {
        xai_sessions()
    };
    let snapshot = map
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(state)
        .cloned();
    let Some(session) = snapshot else {
        return ok_json(json!({"status": "unknown"}));
    };
    if session.status == "done" || session.status == "error" {
        map.lock().unwrap_or_else(|e| e.into_inner()).remove(state);
        let mut payload = Map::new();
        payload.insert("state".into(), Value::String(session.state));
        payload.insert("status".into(), Value::String(session.status));
        if let Some(cid) = session.connection_id {
            payload.insert("connectionId".into(), Value::String(cid));
        }
        if let Some(em) = session.email {
            payload.insert("email".into(), Value::String(em));
        }
        if let Some(err) = session.error {
            payload.insert("error".into(), Value::String(err));
        }
        return ok_json(Value::Object(payload));
    }
    ok_json(json!({"status": session.status}))
}

/// GET /api/oauth/codex/start-proxy — oracle route.js:159-177 +
/// `startCodexProxy(appPort)` (server.js:194-296): bind 127.0.0.1:1455,
/// register the server-side session when state/code_verifier/
/// redirect_uri are supplied, `{success, serverSide}` /
/// `{success:false, reason:"port_busy", serverSide:false}`.
pub async fn codex_start_proxy(
    State(state): State<AppState>,
    Query(q): Query<Map<String, Value>>,
) -> Response {
    start_fixed_port_proxy(ProxyProvider::Codex, &state, &q).await
}

/// GET /api/oauth/xai/start-proxy — oracle `startXaiProxy(appPort)`
/// (server.js:338-434): fixed port 56121, same shape as codex.
pub async fn xai_start_proxy(
    State(state): State<AppState>,
    Query(q): Query<Map<String, Value>>,
) -> Response {
    start_fixed_port_proxy(ProxyProvider::Xai, &state, &q).await
}

async fn start_fixed_port_proxy(
    provider: ProxyProvider,
    state: &AppState,
    q: &Map<String, Value>,
) -> Response {
    let app_port_raw = q.get("app_port").and_then(Value::as_str).unwrap_or("");
    let Ok(app_port) = app_port_raw.trim().parse::<u16>() else {
        return bad_request("Missing app_port");
    };
    let bind_port = match provider {
        ProxyProvider::Codex => proxy_env_port("CODEX_PROXY_PORT", CODEX_PROXY_PORT),
        _ => proxy_env_port("XAI_PROXY_PORT", XAI_PROXY_PORT),
    };
    match start_loopback_proxy(provider, bind_port, false, app_port, state.store.clone()).await {
        Ok(_port) => {
            let session_state = q.get("state").and_then(Value::as_str).unwrap_or("");
            let code_verifier = q.get("code_verifier").and_then(Value::as_str).unwrap_or("");
            let redirect_uri = q.get("redirect_uri").and_then(Value::as_str).unwrap_or("");
            let server_side =
                register_proxy_session(provider, session_state, code_verifier, redirect_uri);
            ok_json(json!({"success": true, "serverSide": server_side}))
        }
        Err(reason) => ok_json(json!({
            "success": false,
            "reason": reason,
            "serverSide": false,
        })),
    }
}

/// GET /api/oauth/zed/authorize — oracle `generateAuthData("zed",
/// redirectUri, meta)` (providers/index.js:97-132, providers/zed.js:
/// 15-22, .zedAuth.orig.js:73-95): fresh RSA-2048 keypair,
/// `native_app_port` derived from the redirect URI, sign-in URL with
/// the PKCS#1 public key, private key returned only as the opaque
/// `codeVerifier` (never logged). Response is the generateAuthData
/// shape: authUrl/state/codeVerifier/codeChallenge/redirectUri/
/// flowType/callbackPath/systemId.
pub async fn zed_authorize(Query(q): Query<Map<String, Value>>) -> Response {
    let redirect_uri = q
        .get("redirect_uri")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if redirect_uri.is_empty() {
        return bad_request("Missing redirect_uri");
    }
    let native_app_port = reqwest::Url::parse(&redirect_uri)
        .ok()
        .and_then(|u| u.port())
        .unwrap_or(ZED_DEFAULT_PORT);
    // RSA-2048 generation is CPU-bound; keep it off the async workers.
    let generated = tokio::task::spawn_blocking(|| {
        let key = openproxy_auth::rsa_keys::generate_rsa2048()?;
        let public_der = openproxy_auth::rsa_keys::public_key_pkcs1_der(&key)?;
        let private_pem = openproxy_auth::rsa_keys::private_key_pkcs1_pem(&key)?;
        Ok::<_, String>((public_der, private_pem))
    })
    .await;
    let (public_der, private_pem) = match generated {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    let system_id = random_uuid();
    let public_key = openproxy_auth::rsa_keys::b64url_padded(&public_der);
    let auth_url = format!(
        "https://zed.dev/native_app_signin?native_app_port={native_app_port}&native_app_public_key={}&system_id={system_id}",
        form_encode(&[("", &public_key)]).trim_start_matches('=')
    );
    // generateAuthData also mints PKCE state/challenge even for Zed
    // (state is the poll key; codeVerifier is replaced by the RSA
    // private-key verifier).
    let state = random_b64url(32);
    let pkce_verifier = random_b64url(32);
    let code_challenge = {
        use sha2::Digest as _;
        openproxy_auth::rsa_keys::b64url_nopad(&sha2::Sha256::digest(pkce_verifier.as_bytes()))
    };
    ok_json(json!({
        "authUrl": auth_url,
        "state": state,
        "codeVerifier": openproxy_auth::rsa_keys::encode_zed_private_key_verifier(&private_pem),
        "codeChallenge": code_challenge,
        "redirectUri": redirect_uri,
        "flowType": "authorization_code",
        "callbackPath": "/",
        "systemId": system_id,
    }))
}

fn random_bytes_oauth(n: usize) -> Vec<u8> {
    let mut out = vec![0u8; n];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| {
            use std::io::Read as _;
            f.read_exact(&mut out)
        })
        .is_ok();
    if !filled {
        // Fallback only if urandom is unavailable; mix time+pid+counter.
        use sha2::Digest as _;
        static C: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seed = format!(
            "{}:{}:{}",
            now_ms(),
            std::process::id(),
            C.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let digest = sha2::Sha256::digest(seed.as_bytes());
        for (i, b) in out.iter_mut().enumerate() {
            *b = digest[i % digest.len()];
        }
    }
    out
}

fn random_b64url(n: usize) -> String {
    openproxy_auth::rsa_keys::b64url_nopad(&random_bytes_oauth(n))
}

fn random_uuid() -> String {
    let mut b = random_bytes_oauth(16);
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

// ---------------------------------------------------------------------------
// Loopback OAuth callback proxies.
//
// Oracle `lib/oauth/utils/server.js`: codex fixed port 1455
// (`startCodexProxy`, :194-296), xai fixed port 56121
// (`startXaiProxy`, :338-434), zed preferred port 58443 with random
// fallback (`startZedProxy`, :671-794). Mode A (session registered):
// exchange server-side, persist connection, poll-status reports
// done/error. Mode B (codex/xai, no session): 302 to
// `http://localhost:{app_port}/callback?…`. Port conflict resolves
// `{success:false, reason:"port_busy"}` (oracle shape), never a fake
// success. Idle timeouts: 300 s codex/xai, 600 s zed.
//
// Slowloris hardening mirrors the main listener (`crate::serve`,
// round 18): the same `ServeConfig::from_env()` budget (header-read
// timeout 30 s, connection cap 1024, same env knobs) bounds the
// pre-header phase of every loopback callback listener (this file
// and the Trae/Windsurf listener in `oauth_routes.rs`, which shares
// `run_callback_listener` / `read_callback_head` below). Previously
// these accept loops handled one connection at a time with no cap,
// so a single idle/dribbling client blocked the real browser
// callback until the whole proxy lifetime expired. Now head reads
// run concurrently under the cap and are cut at the budget, while
// dispatch (session check + token exchange) stays serialized so a
// duplicate callback cannot race a second exchange; the timeout
// covers only the request head, never the exchange that follows.
//
// Test/deployment seams (env, unset in normal operation):
// `CODEX_PROXY_PORT`, `XAI_PROXY_PORT` override the fixed bind ports;
// `CODEX_TOKEN_URL`, `XAI_TOKEN_URL`, `ZED_USER_URL` override upstream
// endpoints so tests use loopback mocks only.
// ---------------------------------------------------------------------------

const CODEX_PROXY_PORT: u16 = 1455;
const XAI_PROXY_PORT: u16 = 56121;
const ZED_DEFAULT_PORT: u16 = 58443;
const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CODEX_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProxyProvider {
    Codex,
    Xai,
    Zed,
}

impl ProxyProvider {
    fn timeout(self) -> std::time::Duration {
        match self {
            ProxyProvider::Zed => std::time::Duration::from_secs(600),
            _ => std::time::Duration::from_secs(300),
        }
    }
}

struct ProxyHandle {
    port: u16,
    abort: tokio::task::AbortHandle,
}

fn proxy_slot(provider: ProxyProvider) -> &'static std::sync::Mutex<Option<ProxyHandle>> {
    static CODEX: std::sync::OnceLock<std::sync::Mutex<Option<ProxyHandle>>> =
        std::sync::OnceLock::new();
    static XAI: std::sync::OnceLock<std::sync::Mutex<Option<ProxyHandle>>> =
        std::sync::OnceLock::new();
    static ZED: std::sync::OnceLock<std::sync::Mutex<Option<ProxyHandle>>> =
        std::sync::OnceLock::new();
    match provider {
        ProxyProvider::Codex => CODEX.get_or_init(|| std::sync::Mutex::new(None)),
        ProxyProvider::Xai => XAI.get_or_init(|| std::sync::Mutex::new(None)),
        ProxyProvider::Zed => ZED.get_or_init(|| std::sync::Mutex::new(None)),
    }
}

fn stop_loopback_proxy(provider: ProxyProvider) {
    if let Some(handle) = proxy_slot(provider)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        handle.abort.abort();
    }
}

fn proxy_env_port(var: &str, default: u16) -> u16 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(default)
}

/// One accepted callback connection. Returns `true` when terminal
/// (the listener stops, oracle `stop*Proxy()` in finally). The
/// handler owns the socket, including shutting it down.
pub(crate) type CallbackHandler = Arc<
    dyn Fn(
            tokio::net::TcpStream,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>
        + Send
        + Sync,
>;

/// Accept loop shared by every OAuth loopback callback listener:
/// bounded concurrency (`limits.max_connections`, `0` = unlimited;
/// over-cap connections are closed immediately, as in
/// `crate::serve`), stops on the first terminal callback or when
/// `lifetime` expires, and aborts any still in-flight connections
/// on exit (previously they queued unaccepted in the backlog and
/// were dropped with the listener). Accepted sockets get
/// `TCP_NODELAY`, same policy as the main/MITM listeners (see
/// `crate::serve`): callback replies are small writes, and a
/// head-then-body reply would otherwise hold the body for the
/// browser's delayed ACK (~40 ms on Linux).
pub(crate) async fn run_callback_listener(
    listener: tokio::net::TcpListener,
    limits: crate::serve::ServeConfig,
    lifetime: std::time::Duration,
    handler: CallbackHandler,
) {
    let semaphore = (limits.max_connections > 0)
        .then(|| Arc::new(tokio::sync::Semaphore::new(limits.max_connections)));
    let (terminal_tx, mut terminal_rx) = tokio::sync::watch::channel(false);
    let mut connections = tokio::task::JoinSet::new();
    let deadline = tokio::time::sleep(lifetime);
    tokio::pin!(deadline);
    loop {
        while connections.try_join_next().is_some() {}
        let (socket, _peer) = tokio::select! {
            () = &mut deadline => break,
            changed = terminal_rx.changed() => {
                if changed.is_err() || *terminal_rx.borrow() {
                    break;
                }
                continue;
            }
            accepted = listener.accept() => match accepted {
                Ok(pair) => pair,
                Err(_) => {
                    // Transient accept failures must not kill the
                    // login listener; back off instead of spinning
                    // (the lifetime deadline still bounds the loop).
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    continue;
                }
            },
        };
        // Disable Nagle (see fn docs); non-fatal on failure, as in
        // `crate::serve`.
        let _ = socket.set_nodelay(true);
        let permit = match &semaphore {
            Some(sem) => match sem.clone().try_acquire_owned() {
                Ok(permit) => Some(permit),
                Err(_) => {
                    drop(socket);
                    continue;
                }
            },
            None => None,
        };
        let handler = handler.clone();
        let terminal_tx = terminal_tx.clone();
        connections.spawn(async move {
            let _permit = permit;
            if handler(socket).await {
                let _ = terminal_tx.send(true);
            }
        });
    }
    drop(listener);
    connections.abort_all();
    while connections.join_next().await.is_some() {}
}

/// Read one callback request head under the header-read budget.
/// Returns `None` when the budget expires before the head completes
/// (slowloris: connection is dropped unanswered) or the peer sent
/// nothing at all. A head terminated by EOF or exceeding
/// `max_bytes` is still returned for parsing, preserving the prior
/// dispatch behavior for those clients; only the previously
/// unbounded wait is now bounded.
pub(crate) async fn read_callback_head(
    socket: &mut tokio::net::TcpStream,
    timeout: Option<std::time::Duration>,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt as _;
    let read = async {
        let mut buf = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        loop {
            match socket.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > max_bytes {
                        break;
                    }
                }
            }
        }
        buf
    };
    let buf = match timeout {
        Some(budget) => tokio::time::timeout(budget, read).await.ok()?,
        None => read.await,
    };
    (!buf.is_empty()).then_some(buf)
}

/// Serve one loopback proxy listener until a terminal callback or
/// `lifetime` expiry. Head reads run concurrently under the cap /
/// header budget; dispatch is serialized behind a mutex (with a
/// terminal latch) so concurrent duplicate callbacks cannot race
/// two token exchanges — the second is closed unanswered, as it
/// was when it queued behind the terminal callback in the backlog.
async fn serve_proxy_listener(
    listener: tokio::net::TcpListener,
    provider: ProxyProvider,
    app_port: u16,
    store: Arc<openproxy_db::sqlite_store::SqliteStore>,
    limits: crate::serve::ServeConfig,
    lifetime: std::time::Duration,
) {
    let dispatch = Arc::new(tokio::sync::Mutex::new(()));
    let terminal_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handler: CallbackHandler = Arc::new(move |mut socket| {
        let store = store.clone();
        let dispatch = dispatch.clone();
        let terminal_done = terminal_done.clone();
        Box::pin(async move {
            use std::sync::atomic::Ordering;
            use tokio::io::AsyncWriteExt as _;
            let Some(raw) =
                read_callback_head(&mut socket, limits.header_read_timeout, 16_384).await
            else {
                let _ = socket.shutdown().await;
                return false;
            };
            let _guard = dispatch.lock().await;
            if terminal_done.load(Ordering::SeqCst) {
                let _ = socket.shutdown().await;
                return true;
            }
            let terminal =
                handle_proxy_connection(provider, &mut socket, app_port, &store, &raw).await;
            if terminal {
                terminal_done.store(true, Ordering::SeqCst);
            }
            let _ = socket.shutdown().await;
            terminal
        })
    });
    run_callback_listener(listener, limits, lifetime, handler).await;
}

/// Bind the loopback listener and spawn the accept loop. Returns the
/// bound port, or the oracle `reason` string on failure
/// (`"port_busy"` for EADDRINUSE on a fixed port).
async fn start_loopback_proxy(
    provider: ProxyProvider,
    preferred_port: u16,
    fallback_random: bool,
    app_port: u16,
    store: Arc<openproxy_db::sqlite_store::SqliteStore>,
) -> Result<u16, String> {
    {
        let guard = proxy_slot(provider)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = guard.as_ref() {
            // Oracle: already running → success with the live port.
            return Ok(handle.port);
        }
    }
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", preferred_port)).await {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && fallback_random => {
            tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .map_err(|e| e.to_string())?
        }
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            return Err("port_busy".to_string());
        }
        Err(e) => return Err(e.to_string()),
    };
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let task = tokio::spawn(async move {
        serve_proxy_listener(
            listener,
            provider,
            app_port,
            store,
            crate::serve::ServeConfig::from_env(),
            provider.timeout(),
        )
        .await;
        // Clear our own slot (unless a newer proxy replaced it).
        let mut guard = proxy_slot(provider)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|h| h.port == port) {
            *guard = None;
        }
    });
    let mut guard = proxy_slot(provider)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some(ProxyHandle {
        port,
        abort: task.abort_handle(),
    });
    Ok(port)
}

fn proxy_result_page(success: bool, message: &str) -> String {
    // Oracle renderCodexResultPage (server.js:182-192), trimmed CSS.
    let color = if success { "#22c55e" } else { "#ef4444" };
    let icon = if success { "&#10003;" } else { "&#10007;" };
    let title = if success {
        "Authentication Successful"
    } else {
        "Authentication Failed"
    };
    let safe = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{title}</title></head>\
         <body style=\"font-family:system-ui;display:flex;justify-content:center;align-items:center;height:100vh;margin:0;background:#f5f5f5\">\
         <div style=\"text-align:center;padding:2rem;background:#fff;border-radius:8px\">\
         <div style=\"color:{color};font-size:3rem\">{icon}</div><h1>{title}</h1><p>{safe}</p>\
         <p>Closing in <span id=\"cd\">3</span>s...</p></div>\
         <script>let n=3;const c=document.getElementById('cd');const t=setInterval(()=>{{n--;c.textContent=n;if(n<=0){{clearInterval(t);window.close();}}}},1000);</script>\
         </body></html>"
    )
}

/// Strip CR/LF/control bytes from a raw header value. The only
/// caller-built value is `Location: …/callback?{query}` with the
/// query taken verbatim from the request line; percent-encoded
/// CRLF stays encoded, but a raw control byte in the request line
/// must never split the response head (header injection).
fn sanitize_header_value(value: &str) -> String {
    value.chars().filter(|c| !c.is_control()).collect()
}

async fn write_http_response(
    socket: &mut tokio::net::TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
    location: Option<&str>,
) {
    use tokio::io::AsyncWriteExt as _;
    let reason = match status {
        200 => "OK",
        302 => "Found",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Error",
    };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\n",
        sanitize_header_value(content_type),
        body.len()
    );
    // This raw listener bypasses security_headers_middleware;
    // HTML result pages get the same CSP report-only policies
    // (round 38). Text/plain and redirects stay header-free.
    if content_type
        .trim_start()
        .to_ascii_lowercase()
        .starts_with("text/html")
    {
        head.push_str(&crate::observability::csp_report_only_header_lines(
            body,
            status == 200,
        ));
    }
    head.push_str("Connection: close\r\n");
    if let Some(loc) = location {
        head.push_str(&format!("Location: {}\r\n", sanitize_header_value(loc)));
    }
    head.push_str("\r\n");
    // One write for head+body: two small writes would let Nagle
    // hold the body for the peer's delayed ACK if `TCP_NODELAY`
    // (set at accept in `run_callback_listener`) ever failed.
    head.push_str(body);
    let _ = socket.write_all(head.as_bytes()).await;
    let _ = socket.flush().await;
}

fn url_decode_component(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let h = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
                if let (Some(a), Some(b)) = (h(bytes[i + 1]), h(bytes[i + 2])) {
                    out.push((a << 4) | b);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query(query: &str) -> std::collections::HashMap<String, String> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (url_decode_component(k), url_decode_component(v))
        })
        .collect()
}

fn is_loopback_origin(origin: Option<&str>) -> bool {
    // Oracle isLoopbackOrigin (server.js:9-12).
    match origin {
        None => true,
        Some(o) => {
            let rest = o.strip_prefix("http://").unwrap_or("");
            let host = rest.split(':').next().unwrap_or("");
            (host == "127.0.0.1" || host == "localhost")
                && rest.strip_prefix(host).is_none_or(|tail| {
                    tail.is_empty()
                        || tail
                            .strip_prefix(':')
                            .is_some_and(|p| p.chars().all(|c| c.is_ascii_digit()))
                })
        }
    }
}

/// Dispatch one loopback callback whose request head (`raw`, read
/// under the header budget by `read_callback_head`) is complete.
/// Returns true when the proxy should stop (terminal callback
/// handled, oracle `stop*Proxy()` in finally).
async fn handle_proxy_connection(
    provider: ProxyProvider,
    socket: &mut tokio::net::TcpStream,
    app_port: u16,
    store: &Arc<openproxy_db::sqlite_store::SqliteStore>,
    raw: &[u8],
) -> bool {
    let text = String::from_utf8_lossy(raw).into_owned();
    let mut lines = text.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let _method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/").to_string();
    let origin = lines.find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.trim().eq_ignore_ascii_case("origin") {
            Some(value.trim().to_string())
        } else {
            None
        }
    });
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.clone(), String::new()),
    };
    let params = parse_query(&query);

    match provider {
        ProxyProvider::Codex | ProxyProvider::Xai => {
            if path != "/callback" && path != "/auth/callback" {
                write_http_response(socket, 404, "text/plain", "Not found", None).await;
                return false;
            }
            let state = params.get("state").cloned().unwrap_or_default();
            let session = if state.is_empty() {
                None
            } else if provider == ProxyProvider::Codex {
                codex_sessions()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&state)
                    .cloned()
            } else {
                xai_sessions()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&state)
                    .cloned()
            };
            let Some(session) = session else {
                // Mode B: legacy channel fallback 302 (oracle :258-262).
                let location = format!("http://localhost:{app_port}/callback?{query}");
                write_http_response(socket, 302, "text/plain", "", Some(&location)).await;
                return true;
            };
            // Mode A: server-side exchange.
            let result: Result<Value, String> = async {
                if let Some(err) = params.get("error").filter(|e| !e.is_empty()) {
                    return Err(params
                        .get("error_description")
                        .filter(|d| !d.is_empty())
                        .cloned()
                        .unwrap_or_else(|| err.clone()));
                }
                let code = params
                    .get("code")
                    .filter(|c| !c.is_empty())
                    .ok_or("No authorization code received")?;
                if provider == ProxyProvider::Codex {
                    codex_exchange_connection(code, &session.redirect_uri, &session.code_verifier)
                        .await
                } else {
                    let token_url = xai_token_url().await?;
                    let form = form_encode(&[
                        ("grant_type", "authorization_code"),
                        ("client_id", XAI_CLIENT_ID),
                        ("code", code),
                        ("redirect_uri", &session.redirect_uri),
                        ("code_verifier", &session.code_verifier),
                    ]);
                    let tokens = xai_exchange_tokens(&token_url, &form).await?;
                    Ok(xai_connection(&tokens))
                }
            }
            .await;
            let (success, message) = match result.and_then(|conn| {
                store
                    .create_provider_connection(&conn)
                    .map(|created| (conn, created))
            }) {
                Ok((conn, created)) => {
                    update_proxy_session(provider, &state, |s| {
                        s.status = "done".into();
                        s.connection_id = created
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        s.email = conn
                            .get("email")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    });
                    (true, "You can close this window.".to_string())
                }
                Err(e) => {
                    update_proxy_session(provider, &state, |s| {
                        s.status = "error".into();
                        s.error = Some(e.clone());
                    });
                    (false, e)
                }
            };
            write_http_response(
                socket,
                200,
                "text/html; charset=utf-8",
                &proxy_result_page(success, &message),
                None,
            )
            .await;
            true
        }
        ProxyProvider::Zed => {
            if path != "/" && path != "/callback" {
                write_http_response(socket, 404, "text/plain", "Not found", None).await;
                return false;
            }
            let session = zed_sessions()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let Some(session) = session else {
                write_http_response(
                    socket,
                    200,
                    "text/html; charset=utf-8",
                    &proxy_result_page(false, "No active Zed login session"),
                    None,
                )
                .await;
                return false;
            };
            if !is_loopback_origin(origin.as_deref()) {
                write_http_response(
                    socket,
                    403,
                    "text/html; charset=utf-8",
                    &proxy_result_page(false, "Cross-origin callback rejected"),
                    None,
                )
                .await;
                return false;
            }
            let has_zed_params = ["user_id", "userId", "access_token", "accessToken", "token"]
                .iter()
                .any(|k| params.contains_key(*k));
            if !has_zed_params {
                write_http_response(
                    socket,
                    200,
                    "text/html; charset=utf-8",
                    &proxy_result_page(
                        false,
                        "Waiting for Zed sign-in — this request carried no login data.",
                    ),
                    None,
                )
                .await;
                return false;
            }
            let raw_callback = if query.is_empty() {
                path.clone()
            } else {
                format!("{path}?{query}")
            };
            let result = zed_exchange_inner(
                &raw_callback,
                &session.code_verifier,
                session.system_id.as_deref(),
            )
            .await
            .map_err(|(_, e)| e)
            .and_then(|conn| {
                store
                    .create_provider_connection(&conn)
                    .map(|created| (conn, created))
            });
            match result {
                Ok((conn, created)) => {
                    {
                        let mut guard = zed_sessions().lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(s) = guard.as_mut() {
                            s.status = "done".into();
                            s.connection_id = created
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            s.email = conn
                                .get("email")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                        }
                    }
                    write_http_response(
                        socket,
                        200,
                        "text/html; charset=utf-8",
                        &proxy_result_page(true, "You can close this window."),
                        None,
                    )
                    .await;
                    true
                }
                Err(e) => {
                    // Oracle keeps listening on failure (a superseded
                    // attempt may have landed); session records error.
                    {
                        let mut guard = zed_sessions().lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(s) = guard.as_mut() {
                            s.status = "error".into();
                            s.error = Some(e.clone());
                        }
                    }
                    write_http_response(
                        socket,
                        200,
                        "text/html; charset=utf-8",
                        &proxy_result_page(false, &e),
                        None,
                    )
                    .await;
                    false
                }
            }
        }
    }
}

fn update_proxy_session(provider: ProxyProvider, state: &str, f: impl FnOnce(&mut ProxySession)) {
    let map = match provider {
        ProxyProvider::Codex => codex_sessions(),
        _ => xai_sessions(),
    };
    if let Some(s) = map.lock().unwrap_or_else(|e| e.into_inner()).get_mut(state) {
        f(s);
    }
}

/// Codex token exchange + connection shaping (oracle
/// `providers/codex.js` exchangeToken/mapTokens).
async fn codex_exchange_connection(
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<Value, String> {
    let token_url =
        std::env::var("CODEX_TOKEN_URL").unwrap_or_else(|_| CODEX_TOKEN_URL.to_string());
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(&token_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(form_encode(&[
            ("grant_type", "authorization_code"),
            ("client_id", CODEX_CLIENT_ID),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", code_verifier),
        ]))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
            .await
            .unwrap_or_default();
        return Err(format!("Token exchange failed: {text}"));
    }
    let tokens: Value = read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    let info = tokens
        .get("id_token")
        .and_then(Value::as_str)
        .and_then(extract_codex_jwt_info)
        .unwrap_or(Value::Null);
    let mut conn = Map::new();
    conn.insert("provider".into(), Value::String("codex".into()));
    conn.insert("authType".into(), Value::String("oauth".into()));
    if let Some(at) = tokens.get("access_token") {
        conn.insert("accessToken".into(), at.clone());
    }
    if let Some(rt) = tokens.get("refresh_token") {
        conn.insert("refreshToken".into(), rt.clone());
    }
    if let Some(idt) = tokens.get("id_token") {
        conn.insert("idToken".into(), idt.clone());
    }
    if let Some(exp) = tokens.get("expires_in").and_then(Value::as_i64) {
        conn.insert(
            "expiresAt".into(),
            Value::String(format_iso_from_ms(now_ms() + exp * 1000)),
        );
    } else {
        conn.insert("expiresAt".into(), Value::Null);
    }
    if let Some(email) = info.get("email") {
        conn.insert("email".into(), email.clone());
    }
    let mut psd = Map::new();
    if let Some(v) = info.get("chatgptAccountId") {
        psd.insert("chatgptAccountId".into(), v.clone());
    }
    if let Some(v) = info.get("chatgptPlanType") {
        psd.insert("chatgptPlanType".into(), v.clone());
    }
    if !psd.is_empty() {
        conn.insert("providerSpecificData".into(), Value::Object(psd));
    }
    conn.insert("testStatus".into(), Value::String("active".into()));
    conn.insert("isActive".into(), Value::Bool(true));
    Ok(Value::Object(conn))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    async fn body_json(resp: Response) -> (StatusCode, Value) {
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&bytes);
        (status, serde_json::from_str(&text).unwrap())
    }

    #[test]
    fn raw_location_header_value_cannot_inject_headers() {
        assert_eq!(
            sanitize_header_value("http://localhost:1/callback?code=a\r\nSet-Cookie: x=1"),
            "http://localhost:1/callback?code=aSet-Cookie: x=1"
        );
        assert_eq!(
            sanitize_header_value("http://localhost:1/callback?code=a%0d%0a"),
            "http://localhost:1/callback?code=a%0d%0a"
        );
    }

    fn test_state() -> AppState {
        AppState {
            data_dir: None,
            store: Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap()),
        }
    }

    fn jwt_with_claims(claims: Value) -> String {
        fn b64url(b: &[u8]) -> String {
            const CHARS: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::new();
            for chunk in b.chunks(3) {
                let n = chunk.len();
                let mut buf = [0u8; 3];
                buf[..n].copy_from_slice(chunk);
                out.push(CHARS[(buf[0] >> 2) as usize] as char);
                out.push(CHARS[(((buf[0] & 3) << 4) | (buf[1] >> 4)) as usize] as char);
                if n > 1 {
                    out.push(CHARS[(((buf[1] & 15) << 2) | (buf[2] >> 6)) as usize] as char);
                } else {
                    out.push('=');
                }
                if n > 2 {
                    out.push(CHARS[(buf[2] & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
            out.replace('+', "-")
                .replace('/', "_")
                .trim_end_matches('=')
                .to_string()
        }
        let header = b64url(br#"{"alg":"none","typ":"JWT"}"#);
        let payload = b64url(serde_json::to_string(&claims).unwrap().as_bytes());
        format!("{header}.{payload}.sig")
    }

    #[test]
    fn zed_secret_store_parsers_match_oracle() {
        let text = "attribute.url = https://zed.dev\nattribute.username = 12345\n[/60]\nlabel = zed-github-account\nsecret = tok-abc\n";
        let (label, user, secret) = parse_secret_tool_search(text).unwrap();
        assert_eq!(label.as_deref(), Some("zed-github-account"));
        assert_eq!(user.as_deref(), Some("12345"));
        assert_eq!(secret.as_deref(), Some("tok-abc"));
        assert!(parse_secret_tool_search("nothing here").is_none());

        let mac = "keychain: \"/Users/x/Library/Keychains/login.keychain-db\"\n    \"acct\"<blob>=\"67890\"\npassword: \"tok\\\"x\"\n";
        let (account, password) = parse_security_output(mac);
        assert_eq!(account.as_deref(), Some("67890"));
        assert_eq!(password.as_deref(), Some("tok\"x"));
    }

    /// Regression: `run_capture` used to wait for exit before
    /// reading either pipe, so a child emitting more than a pipe
    /// buffer (~64 KiB) blocked on write while the parent blocked
    /// on wait, until the timeout kill discarded everything.
    /// 256 KiB interleaved on EACH stream must now be captured
    /// in full, with the exit status preserved.
    #[cfg(unix)]
    #[test]
    fn run_capture_drains_both_pipes_past_pipe_buffer() {
        let script = "i=0; while [ $i -lt 64 ]; do \
                      head -c 4096 /dev/zero | tr '\\0' a; \
                      head -c 4096 /dev/zero | tr '\\0' b >&2; \
                      i=$((i+1)); done; exit 3";
        let (stdout, stderr, success) = run_capture(
            "/bin/sh",
            &["-c", script],
            std::time::Duration::from_secs(10),
        )
        .unwrap();
        assert!(!success, "exit 3 must surface as success=false");
        assert_eq!(stdout.len(), 256 * 1024);
        assert!(stdout.bytes().all(|b| b == b'a'));
        assert_eq!(stderr.len(), 256 * 1024);
        assert!(stderr.bytes().all(|b| b == b'b'));
    }

    #[cfg(unix)]
    #[test]
    fn run_capture_timeout_and_missing_binary_semantics() {
        // Historical timeout shape is preserved.
        let (stdout, stderr, success) = run_capture(
            "/bin/sh",
            &["-c", "sleep 30"],
            std::time::Duration::from_millis(150),
        )
        .unwrap();
        assert_eq!(
            (stdout.as_str(), stderr.as_str(), success),
            ("", "timeout", false)
        );
        // Missing binary still classifies as NotFound (the
        // secret-tool ENOENT branch depends on it).
        assert_eq!(
            run_capture(
                "openproxy-definitely-missing-binary",
                &[],
                std::time::Duration::from_secs(5),
            ),
            Err(std::io::ErrorKind::NotFound)
        );
    }

    #[tokio::test]
    async fn lease_connect_without_broker_is_409_with_code() {
        let state = test_state();
        let dir = std::env::temp_dir().join(format!("mcode-lease-test-{}", std::process::id()));
        let body =
            axum::body::Bytes::from(json!({"dataDir": dir.display().to_string()}).to_string());
        let (status, body) = body_json(
            provider_lease_connect(State(state), AxPath("minimax-code".to_string()), body).await,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["code"], "BROKER_UNAVAILABLE");
        assert!(body["error"].as_str().unwrap().contains("capability"));
    }

    #[tokio::test]
    async fn lease_status_without_broker_is_found_false() {
        let mut q = Map::new();
        q.insert(
            "data_dir".into(),
            Value::String(
                std::env::temp_dir()
                    .join(format!("mcode-lease-test-{}", std::process::id()))
                    .display()
                    .to_string(),
            ),
        );
        let (status, body) =
            body_json(provider_lease_status(AxPath("minimax-code".to_string()), Query(q)).await)
                .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["found"], false);
        assert_eq!(body["error"], "BROKER_UNAVAILABLE");

        let (status, _) =
            body_json(provider_lease_status(AxPath("claude".to_string()), Query(Map::new())).await)
                .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn generic_exchange_empty_body_is_400() {
        // Generic OAuth subsystem (generic_oauth_routes.rs): an empty
        // POST body is the oracle 400 "Invalid or empty request body",
        // no longer a 501 stub.
        let state = test_state();
        let (status, body) = body_json(
            provider_exchange(
                State(state),
                AxPath("codex".to_string()),
                axum::body::Bytes::new(),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Invalid or empty request body");
    }

    #[tokio::test]
    async fn zed_start_proxy_binds_ephemeral_and_stops() {
        let state = test_state();
        let mut q = Map::new();
        q.insert("native_app_port".into(), Value::String("0".into()));
        let (status, body) = body_json(zed_start_proxy(State(state), Query(q)).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["success"], true);
        assert!(body["port"].as_u64().unwrap() > 0);
        assert!(body["callbackUrl"]
            .as_str()
            .unwrap()
            .starts_with("http://127.0.0.1:"));
        let (status, body) = body_json(zed_stop_proxy().await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["success"], true);
    }

    #[tokio::test]
    async fn zed_exchange_missing_fields_is_400() {
        // Oracle generic-exchange guard: missing code/codeVerifier -> 400
        // "Missing required fields" (route.js:518-520), not a 501.
        let state = test_state();
        let resp = zed_exchange(State(state), axum::body::Bytes::from(r#"{"code":"x"}"#)).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Missing required fields");
    }

    #[tokio::test]
    async fn xai_manual_code_without_session_is_400() {
        // No registered session is a client error (400, like sibling
        // zed/xiaomi missing-state handlers), not the oracle's 500.
        // Covers both unknown state and the empty-body E2E case.
        for payload in [r#"{"code":"abc","state":"no-such-state"}"#, "{}"] {
            let state = test_state();
            let resp = xai_manual_code(State(state), axum::body::Bytes::from(payload)).await;
            let (status, body) = body_json(resp).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "payload {payload}");
            assert!(body["error"]
                .as_str()
                .unwrap()
                .contains("xAI OAuth session not found"));
        }
    }

    #[tokio::test]
    async fn xiaomi_exchange_missing_state_is_400() {
        let state = test_state();
        let resp = xiaomi_mimo_exchange(State(state), axum::body::Bytes::from("{}")).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Missing state");
    }

    #[tokio::test]
    async fn xiaomi_poll_status_missing_state_is_400() {
        let resp = xiaomi_mimo_poll_status(Query(Map::new())).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Missing state");
    }

    #[tokio::test]
    async fn zed_register_session_missing_state_is_400() {
        let resp = zed_register_session(axum::body::Bytes::from("{}")).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Missing state");
    }

    #[tokio::test]
    async fn zed_poll_status_unknown_state() {
        let mut q = Map::new();
        q.insert("state".into(), Value::String("no-such".to_string()));
        let resp = zed_poll_status(Query(q)).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "unknown");
    }

    #[tokio::test]
    async fn codex_bulk_import_rejects_empty() {
        let state = test_state();
        let resp = codex_bulk_import(State(state), axum::body::Bytes::from("{}")).await;
        // {} normalizes to one account missing accessToken -> per-item failure,
        // not a top-level 400. Empty array -> 400.
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["success"], 0);
        assert_eq!(body["failed"], 1);
    }

    #[tokio::test]
    async fn codex_bulk_import_no_accounts() {
        let state = test_state();
        let resp = codex_bulk_import(State(state), axum::body::Bytes::from("[]")).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "No accounts provided");
    }

    #[tokio::test]
    async fn grok_bulk_import_missing_token_counts_failure() {
        let state = test_state();
        let resp = grok_cli_bulk_import(
            State(state),
            axum::body::Bytes::from(r#"[{"email":"a@b.c"}]"#),
        )
        .await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["failed"], 1);
        assert_eq!(
            body["results"][0]["error"],
            "Missing access_token / accessToken"
        );
    }

    #[tokio::test]
    async fn kiro_import_cli_proxy_missing_fields_is_400() {
        let state = test_state();
        let resp = kiro_import_cli_proxy(State(state), axum::body::Bytes::from("{}")).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("required"));
    }

    #[tokio::test]
    async fn gitlab_pat_missing_token_is_400() {
        let state = test_state();
        let resp = gitlab_pat(State(state), axum::body::Bytes::from("{}")).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Personal Access Token is required");
    }

    #[tokio::test]
    async fn kiro_social_authorize_bad_provider_is_400() {
        let mut q = Map::new();
        q.insert("provider".into(), Value::String("facebook".to_string()));
        let resp = kiro_social_authorize(Query(q)).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Invalid provider. Use 'google' or 'github'");
    }

    #[tokio::test]
    async fn provider_poll_status_unsupported_is_400() {
        let resp = provider_poll_status(AxPath("github".to_string()), Query(Map::new())).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"]
            .as_str()
            .unwrap()
            .contains("Poll only supported"));
    }

    #[tokio::test]
    async fn provider_poll_status_supported_without_state_is_400() {
        let resp = provider_poll_status(AxPath("zed".to_string()), Query(Map::new())).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "Missing state");
    }

    #[tokio::test]
    async fn provider_poll_status_supported_with_state_is_unknown() {
        let mut q = Map::new();
        q.insert("state".into(), Value::String("abc".to_string()));
        let resp = provider_poll_status(AxPath("zed".to_string()), Query(q)).await;
        let (status, body) = body_json(resp).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "unknown");
    }

    #[tokio::test]
    async fn lease_connect_unsupported_provider_is_400() {
        let resp = provider_lease_connect(
            State(test_state()),
            AxPath("github".to_string()),
            axum::body::Bytes::new(),
        )
        .await;
        let (status, _body) = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn jwt_payload_roundtrip() {
        let tok = jwt_with_claims(json!({"email": "a@b.c", "chatgpt_account_id": "acct1"}));
        let payload = decode_jwt_payload(&tok).unwrap();
        assert_eq!(payload["email"], "a@b.c");
        let info = extract_codex_jwt_info(&tok).unwrap();
        assert_eq!(info["chatgptAccountId"], "acct1");
    }

    #[test]
    fn kiro_arn_region_normalized() {
        assert_eq!(
            normalize_kiro_arn_region("arn:aws:codewhisperer:eu-west-1:123:profile/abc"),
            "arn:aws:codewhisperer:us-east-1:123:profile/abc"
        );
    }
    async fn spawn_codex_callback_listener(
        limits: crate::serve::ServeConfig,
    ) -> (u16, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let store = test_state().store;
        let task = tokio::spawn(serve_proxy_listener(
            listener,
            ProxyProvider::Codex,
            20128,
            store,
            limits,
            std::time::Duration::from_secs(30),
        ));
        (port, task)
    }

    async fn raw_callback_request(port: u16, raw: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            stream.read_to_end(&mut out),
        )
        .await;
        String::from_utf8_lossy(&out).into_owned()
    }

    #[tokio::test]
    async fn codex_callback_slowloris_cut_and_normal_flow_works() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (port, task) = spawn_codex_callback_listener(crate::serve::ServeConfig {
            header_read_timeout: Some(std::time::Duration::from_millis(300)),
            max_connections: 8,
        })
        .await;
        // Slowloris: partial head, never terminated. Previously this
        // blocked the serial accept loop for the proxy's whole life.
        let mut slow = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        slow.write_all(b"GET /callback HTTP/1.1\r\nHost: x\r\n")
            .await
            .unwrap();
        // Normal flow is served promptly while the slowloris is held.
        let resp = raw_callback_request(
            port,
            "GET /nope HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.contains("404"), "{resp}");
        // The slowloris is dropped at the header budget, unanswered.
        let mut out = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            slow.read_to_end(&mut out),
        )
        .await
        .expect("slowloris callback connection not cut")
        .unwrap();
        assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
        // Terminal callback (no session: Mode B 302) stops the listener.
        let resp = raw_callback_request(
            port,
            "GET /callback?code=x HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.contains("302"), "{resp}");
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("listener did not stop after terminal callback")
            .unwrap();
    }

    #[tokio::test]
    async fn codex_callback_connection_cap_closes_excess_and_recovers() {
        use tokio::io::AsyncWriteExt;
        let (port, task) = spawn_codex_callback_listener(crate::serve::ServeConfig {
            header_read_timeout: Some(std::time::Duration::from_secs(30)),
            max_connections: 1,
        })
        .await;
        let mut held = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        // Partial non-terminal head: at EOF it dispatches as a 404,
        // freeing the slot without stopping the listener.
        held.write_all(b"GET /nope HTTP/1.1\r\n").await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        // Over cap: closed without a response.
        let resp = raw_callback_request(
            port,
            "GET /nope HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(!resp.contains("404"), "over-cap request served: {resp}");
        // Freeing the slot lets normal requests through again.
        drop(held);
        let mut ok = false;
        for _ in 0..40 {
            let resp = raw_callback_request(
                port,
                "GET /nope HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
            )
            .await;
            if resp.contains("404") {
                ok = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(ok, "listener did not recover after slot freed");
        let resp = raw_callback_request(
            port,
            "GET /callback?code=x HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(resp.contains("302"), "{resp}");
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("listener did not stop after terminal callback")
            .unwrap();
    }

    /// Regression (round 34 NODELAY audit): the shared callback
    /// accept loop was the one production listener still leaving
    /// Nagle on — main (`crate::serve`) and MITM
    /// (`missing_api_routes::spawn_mitm_proxy`) already disable
    /// it. The handler observes the accepted socket directly, so
    /// this is deterministic (no timing assertion).
    #[tokio::test]
    async fn callback_listener_accepts_with_nodelay() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(std::sync::Mutex::new(None::<bool>));
        let seen_in_handler = seen.clone();
        let handler: CallbackHandler = Arc::new(move |socket| {
            let seen = seen_in_handler.clone();
            Box::pin(async move {
                *seen.lock().unwrap() = socket.nodelay().ok();
                true // terminal: stop the listener
            })
        });
        let task = tokio::spawn(run_callback_listener(
            listener,
            crate::serve::ServeConfig::default(),
            std::time::Duration::from_secs(30),
            handler,
        ));
        let _client = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("listener did not stop after terminal callback")
            .unwrap();
        assert_eq!(*seen.lock().unwrap(), Some(true));
    }
}
