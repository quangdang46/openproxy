#![forbid(unsafe_code)]

//! Pure validation/dedup/payload shaping ported from
//! `src/app/api/oauth/xiaomi-mimo/api-key/route.js`; the models
//! validation fetch and DB read/write stay JS.

use serde_json::{Map, Value, json};

fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn first_truthy<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .filter_map(|k| obj.get(*k))
        .find(|v| js_truthy(Some(v)))
}

/// POST validation (`route.js:15-30`): trimmed string key,
/// session-only when no key but a passToken; `sk-` prefix rule.
pub fn validate_api_key_input(body: &Value) -> Result<Value, Value> {
    let key = match body.get("apiKey") {
        Some(Value::String(s)) => s.trim().to_string(),
        _ => String::new(),
    };
    let session_only = key.is_empty() && js_truthy(body.get("mimoPassToken"));
    if key.is_empty() && !js_truthy(body.get("mimoPassToken")) {
        return Err(json!({"error": "API key is required", "status": 400}));
    }
    if !key.is_empty() && !key.starts_with("sk-") {
        return Err(json!({"error": "Invalid key format — expected sk- prefix", "status": 400}));
    }
    let base = first_truthy(body, &["baseUrl"]).and_then(Value::as_str);
    // (baseUrl || default).replace(/\/+$/, "") (:32) — all trailing slashes
    let effective = match base {
        Some(b) => b.trim_end_matches('/').to_string(),
        None => "https://api.xiaomimimo.com/v1".to_string(),
    };
    let norm_region = match body.get("region") {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    };
    Ok(json!({
        "key": key, "sessionOnly": session_only,
        "effectiveBaseUrl": effective, "normRegion": norm_region,
    }))
}

/// Dedup predicate (`route.js:65-72`) over an explicit connection list.
pub fn find_existing_value(
    connections: &[Value],
    uid: Option<&Value>,
    key: &str,
    session_only: bool,
    mimo_user_id: Option<&Value>,
    norm_region: Option<&str>,
) -> Option<Value> {
    connections
        .iter()
        .find(|c| {
            if c.get("provider") != Some(&Value::String("xiaomi-mimo".into())) {
                return false;
            }
            let uid_match = js_truthy(uid)
                && c.get("email")
                    == Some(&Value::String(format!(
                        "{}@xiaomi",
                        uid.and_then(Value::as_str).unwrap_or_default()
                    )));
            let key_match =
                !key.is_empty() && c.get("accessToken").and_then(Value::as_str) == Some(key);
            let session_match = session_only
                && js_truthy(mimo_user_id)
                && c.get("providerSpecificData")
                    .and_then(|p| p.get("mimoUserId"))
                    == mimo_user_id
                && norm_region.is_none_or(|nr| {
                    let existing = c
                        .get("providerSpecificData")
                        .and_then(|p| p.get("region"))
                        .and_then(Value::as_str)
                        .unwrap_or("cn");
                    existing == nr
                });
            uid_match || key_match || session_match
        })
        .cloned()
}

/// Create payload (`route.js:105-130`) minus the DB write;
/// `expiresAtMs` is `now_ms + 365d` (`:114`).
pub fn build_create_payload(
    body: &Value,
    validated: &Value,
    model_count: i64,
    now_ms: i64,
) -> Value {
    let key = validated
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let session_only = validated.get("sessionOnly") == Some(&Value::Bool(true));
    let effective_base_url = validated
        .get("effectiveBaseUrl")
        .cloned()
        .unwrap_or(Value::Null);
    let norm_region = validated.get("normRegion").and_then(Value::as_str);
    let uid = body.get("uid").filter(|v| js_truthy(Some(v))).cloned();
    let is_empty_key = key.is_empty();
    let mut psd = Map::new();
    psd.insert("uid".into(), uid.clone().unwrap_or(Value::Null));
    psd.insert("baseUrl".into(), effective_base_url);
    psd.insert(
        "authMethod".into(),
        json!(if session_only { "session" } else { "api_key" }),
    );
    psd.insert(
        "provider".into(),
        json!(if session_only {
            "Session Login"
        } else {
            "API Key"
        }),
    );
    psd.insert(
        "region".into(),
        Value::String(norm_region.unwrap_or("cn").to_string()),
    );
    psd.insert("modelCount".into(), json!(model_count));
    for f in ["mimoPassToken", "mimoUserId", "mimoCUserId"] {
        psd.insert(
            f.into(),
            body.get(f)
                .filter(|v| js_truthy(Some(v)))
                .cloned()
                .unwrap_or(Value::Null),
        );
    }
    let email = match &uid {
        Some(Value::String(s)) if !s.is_empty() => Value::String(format!("{s}@xiaomi")),
        Some(other) => Value::String(format!("{other}@xiaomi")),
        None => Value::Null,
    };
    let display_name = match &uid {
        Some(Value::String(s)) if !s.is_empty() => {
            format!("Xiaomi {s}{}", if session_only { " (Session)" } else { "" })
        }
        _ => "Xiaomi MiMo".to_string(),
    };
    let test_status = if validated.get("validated") == Some(&Value::Bool(true)) || session_only {
        "active"
    } else {
        "untested"
    };
    json!({
        "provider": "xiaomi-mimo",
        "authType": if session_only { "oauth" } else { "api_key" },
        "accessToken": if is_empty_key { Value::Null } else { Value::String(key.to_string()) },
        "refreshToken": Value::Null,
        "expiresAtMs": now_ms + 365 * 24 * 60 * 60 * 1000,
        "email": email,
        "displayName": display_name,
        "providerSpecificData": Value::Object(psd),
        "testStatus": test_status,
    })
}

/// Update payload (`route.js:75-90`) over the existing connection.
pub fn build_update_payload_value(
    body: &Value,
    existing: &Value,
    validated: &Value,
    model_count: i64,
) -> Value {
    let key = validated
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let session_only = validated.get("sessionOnly") == Some(&Value::Bool(true));
    let effective_base_url = validated
        .get("effectiveBaseUrl")
        .cloned()
        .unwrap_or(Value::Null);
    let norm_region = validated.get("normRegion").and_then(Value::as_str);
    let existing_psd = existing
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut psd = existing_psd.clone();
    let uid = match body.get("uid").filter(|v| js_truthy(Some(v))) {
        Some(v) => v.clone(),
        None => existing_psd.get("uid").cloned().unwrap_or(Value::Null),
    };
    psd.insert("uid".into(), uid);
    let base_url = if !key.is_empty() {
        effective_base_url
    } else {
        existing_psd
            .get("baseUrl")
            .cloned()
            .unwrap_or(effective_base_url)
    };
    psd.insert("baseUrl".into(), base_url);
    let region = norm_region
        .map(|s| Value::String(s.to_string()))
        .or_else(|| existing_psd.get("region").cloned())
        .unwrap_or_else(|| Value::String("cn".to_string()));
    psd.insert("region".into(), region);
    let auth_method = if session_only {
        Value::String("session".to_string())
    } else {
        existing_psd
            .get("authMethod")
            .cloned()
            .unwrap_or_else(|| Value::String("api_key".to_string()))
    };
    psd.insert("authMethod".into(), auth_method);
    for f in ["mimoPassToken", "mimoUserId", "mimoCUserId"] {
        let v = body
            .get(f)
            .filter(|v| js_truthy(Some(v)))
            .cloned()
            .or_else(|| existing_psd.get(f).cloned())
            .unwrap_or(Value::Null);
        psd.insert(f.into(), v);
    }
    psd.insert("modelCount".into(), json!(model_count));
    let access_token = if !key.is_empty() {
        Value::String(key.to_string())
    } else {
        existing.get("accessToken").cloned().unwrap_or(Value::Null)
    };
    json!({
        "accessToken": access_token,
        "providerSpecificData": Value::Object(psd),
        "testStatus": if validated.get("validated") == Some(&Value::Bool(true)) {
            Value::String("active".to_string())
        } else {
            existing.get("testStatus").cloned().unwrap_or(Value::Null)
        },
    })
}

/// Success bodies (`route.js:91-102,132-142`).
pub fn updated_body(existing: &Value, validated: bool, model_count: i64) -> Value {
    json!({"success": true, "validated": validated, "modelCount": model_count, "updated": true, "connection": {
        "id": existing.get("id").cloned().unwrap_or(Value::Null),
        "provider": existing.get("provider").cloned().unwrap_or(Value::Null),
        "email": existing.get("email").cloned().unwrap_or(Value::Null),
        "displayName": existing.get("displayName").cloned().unwrap_or(Value::Null),
    }})
}

pub fn created_body(connection: &Value, validated: bool, model_count: i64) -> Value {
    json!({"success": true, "validated": validated, "modelCount": model_count, "connection": {
        "id": connection.get("id").cloned().unwrap_or(Value::Null),
        "provider": connection.get("provider").cloned().unwrap_or(Value::Null),
        "email": connection.get("email").cloned().unwrap_or(Value::Null),
        "displayName": connection.get("displayName").cloned().unwrap_or(Value::Null),
    }})
}

/// Default DB path (same convention as `lib_auth::default_db_path`
/// / settings `resolve_api_key`): `$DATA_DIR/openproxy.db`, else
/// `~/.openproxy/openproxy.db` (JS layout `db/data.sqlite` if that
/// is what exists).
pub fn default_db_path() -> std::path::PathBuf {
    let dir = if let Ok(d) = std::env::var("DATA_DIR") {
        if d.is_empty() {
            std::path::PathBuf::from(".openproxy")
        } else {
            std::path::PathBuf::from(d)
        }
    } else if let Some(home) = std::env::var_os("HOME") {
        let home = std::path::PathBuf::from(home);
        let openproxy = home.join(".openproxy");
        if openproxy.exists() {
            openproxy
        } else {
            let nine = home.join(".9router");
            if nine.exists() { nine } else { openproxy }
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

/// Validate key against `{base}/models` (route.js:40-58): soft-fail —
/// any network/HTTP failure yields `(false, 0)`, import still proceeds.
async fn validate_key_models(key: &str, base: &str) -> (bool, i64) {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(_) => return (false, 0),
    };
    let resp = client
        .get(format!("{base}/models"))
        .header("Authorization", format!("Bearer {key}"))
        .header("X-Mimo-Source", "mimocode-cli")
        .send()
        .await;
    match resp {
        Ok(r) if r.status().is_success() => {
            let data: Value = r.json().await.unwrap_or_else(|_| json!({}));
            let count = data
                .get("data")
                .and_then(Value::as_array)
                .map(|a| a.len() as i64)
                .unwrap_or(0);
            (true, count)
        }
        _ => (false, 0),
    }
}

/// Model validator seam: `(key, base) -> (validated, modelCount)`.
pub type ModelValidator = dyn Fn(&str, &str) -> (bool, i64) + Sync;

/// POST handler (`route.js`) with injected store + model validator
/// seam (`validate`: key,base -> (validated, modelCount); `None`
/// uses the real models fetch). Returns `{status, body}`.
pub async fn post_with_store(
    body: &Value,
    store: &openproxy_db::sqlite_store::SqliteStore,
    validate: Option<&ModelValidator>,
) -> Result<Value, String> {
    let validated_input = match validate_api_key_input(body) {
        Ok(v) => v,
        Err(e) => {
            return Ok(json!({
                "status": e.get("status").cloned().unwrap_or(json!(400)),
                "body": {"error": e.get("error").cloned().unwrap_or(Value::Null)},
            }));
        }
    };
    let key = validated_input
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let session_only = validated_input.get("sessionOnly") == Some(&Value::Bool(true));
    let base = validated_input
        .get("effectiveBaseUrl")
        .and_then(Value::as_str)
        .unwrap_or("https://api.xiaomimimo.com/v1")
        .to_string();
    let (validated, model_count) = if key.is_empty() {
        (false, 0)
    } else if let Some(f) = validate {
        f(&key, &base)
    } else {
        validate_key_models(&key, &base).await
    };
    let mut validated_input = validated_input;
    if let Some(o) = validated_input.as_object_mut() {
        o.insert("validated".into(), json!(validated));
    }
    let connections = store
        .get_provider_connections(None, None)
        .map_err(|_| "API key import failed".to_string())?;
    let norm_region = validated_input
        .get("normRegion")
        .and_then(Value::as_str)
        .map(str::to_string);
    let existing = find_existing(
        &connections,
        body.get("uid"),
        &key,
        session_only,
        body.get("mimoUserId"),
        norm_region.as_deref(),
    );
    if let Some(existing) = existing {
        let id = existing
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let payload = build_update_payload(body, &existing, &validated_input, model_count);
        store
            .update_provider_connection(&id, &payload)
            .map_err(|_| "API key import failed".to_string())?;
        return Ok(json!({
            "status": 200,
            "body": updated_body(&existing, validated, model_count),
        }));
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let payload = build_create_payload(body, &validated_input, model_count, now_ms);
    // create payload carries expiresAtMs; store expects expiresAt too.
    let mut payload = payload;
    if let Some(o) = payload.as_object_mut()
        && let Some(ms) = o.get("expiresAtMs").and_then(Value::as_i64)
    {
        o.insert(
            "expiresAt".into(),
            json!(
                chrono::DateTime::from_timestamp_millis(ms)
                    .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                    .unwrap_or_default()
            ),
        );
    }
    let connection = store
        .create_provider_connection(&payload)
        .map_err(|_| "API key import failed".to_string())?;
    Ok(json!({
        "status": 200,
        "body": created_body(&connection, validated, model_count),
    }))
}

/// POST handler — default DB store + real models validation.
pub async fn post(request: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = &stdout;
    let body = request.get("body").cloned().unwrap_or(request);
    let store = openproxy_db::sqlite_store::SqliteStore::open(&default_db_path())
        .map_err(|_| "API key import failed".to_string())?;
    post_with_store(&body, &store, None).await
}

// helpers from the JS route are ported for real in ``;
// IO-bound handlers/DB lookups stay JS (called out per helper).
// feature; `js-bridge` is a plain dependency.

/// Dedup predicate (`route.js:65`).
pub fn find_existing(
    connections: &[Value],
    uid: Option<&Value>,
    key: &str,
    session_only: bool,
    mimo_user_id: Option<&Value>,
    norm_region: Option<&str>,
) -> Option<Value> {
    find_existing_value(
        connections,
        uid,
        key,
        session_only,
        mimo_user_id,
        norm_region,
    )
}

/// Update payload (`route.js:75`).
pub fn build_update_payload(
    body: &Value,
    existing: &Value,
    validated: &Value,
    model_count: i64,
) -> Value {
    build_update_payload_value(body, existing, validated, model_count)
}
