#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

/// `MAX_HEADERS` (`route.js:9`).
pub const MAX_HEADERS: usize = 20;
/// `MAX_HEADER_VALUE_LENGTH` (`route.js:10`).
pub const MAX_HEADER_VALUE_LENGTH: usize = 8192;
/// `BLOCKED_HEADERS` (`route.js:14-22`), lowercased.
pub const BLOCKED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "content-type",
    "connection",
    "transfer-encoding",
    "authorization",
    "cookie",
];

/// `normalizeOverride({headers})` (`route.js:28-59`). Returns
/// `{override}` (null when no headers survive — delete) or `{error}`.
/// Note the order: count check (over filtered entries) precedes the
/// per-entry checks in object order (`:35-53`).
pub fn normalize_override(body: &Value) -> Value {
    let out = Map::new();
    let headers = body.get("headers");
    let present = !matches!(headers, None | Some(Value::Null));
    if present {
        let headers = headers.unwrap();
        if !headers.is_object() {
            return json!({"error": "headers must be an object"});
        }
        let obj = headers.as_object().unwrap();
        // entries filtered by `v !== "" && v != null` (:35)
        let entries: Vec<(&String, &Value)> = obj
            .iter()
            .filter(|(_, v)| !matches!(v, Value::Null) && !(v.as_str() == Some("")))
            .collect();
        if entries.len() > MAX_HEADERS {
            return json!({"error": format!("Too many headers (max {MAX_HEADERS})")});
        }
        let mut clean = Map::new();
        for (name, value) in entries {
            // HEADER_NAME_RE /^[A-Za-z0-9-]+$/ (:12,41)
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return json!({"error": format!("Invalid header name: {name}")});
            }
            let Some(value_str) = value.as_str() else {
                return json!({"error": format!("Invalid value for header {name}")});
            };
            if value_str.contains('\r') || value_str.contains('\n') {
                return json!({"error": format!("Invalid value for header {name}")});
            }
            // JS `.length` is UTF-16 code units (:47).
            if value_str.encode_utf16().count() > MAX_HEADER_VALUE_LENGTH {
                return json!({"error": format!("Header {name} value too long (max {MAX_HEADER_VALUE_LENGTH})")});
            }
            if BLOCKED_HEADERS.contains(&name.to_lowercase().as_str()) {
                return json!({"error": format!("Header {name} cannot be overridden")});
            }
            clean.insert(name.clone(), Value::String(value_str.to_string()));
        }
        let mut out = out;
        if !clean.is_empty() {
            out.insert("headers".to_string(), Value::Object(clean));
        }
        if out.is_empty() {
            return json!({"override": Value::Null});
        }
        return json!({"override": Value::Object(out)});
    }
    json!({"override": Value::Null})
}

const PROVIDER_OVERRIDES_KEY: &str = "providerOverrides";

fn read_overrides(store: &crate::handler_seam::SqliteStore) -> Result<Map<String, Value>, String> {
    let settings = store.get_settings()?;
    Ok(match settings.get(PROVIDER_OVERRIDES_KEY) {
        Some(Value::Object(o)) => o.clone(),
        _ => Map::new(),
    })
}

fn builtin_headers(provider_id: &str) -> Value {
    crate::registry::resolve_provider(&json!(provider_id))
        .get("headers")
        .cloned()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

/// GET core over an injected store (`overrides/route.js`):
/// `{headers, builtinHeaders}` for the provider id.
pub fn get_with_store(
    store: &crate::handler_seam::SqliteStore,
    request: &Value,
    arg1: &Value,
) -> Result<Value, String> {
    let id = crate::handler_seam::request_id(request, arg1)
        .ok_or_else(|| "provider id required".to_string())?;
    let overrides = read_overrides(store)?;
    let headers = overrides
        .get(&id)
        .and_then(|e| e.get("headers"))
        .cloned()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    Ok(json!({"headers": headers, "builtinHeaders": builtin_headers(&id)}))
}

/// PUT core over an injected store: normalize, persist under
/// settings `providerOverrides[id]` (null override clears).
pub fn put_with_store(
    store: &crate::handler_seam::SqliteStore,
    request: &Value,
    arg1: &Value,
) -> Result<Value, String> {
    let id = crate::handler_seam::request_id(request, arg1)
        .ok_or_else(|| "provider id required".to_string())?;
    let body = crate::handler_seam::request_body(request);
    let normalized = normalize_override(&body);
    if let Some(error) = normalized.get("error").and_then(Value::as_str) {
        return Ok(json!({"error": error, "status": 400}));
    }
    let override_value = normalized.get("override").cloned().unwrap_or(Value::Null);
    let mut current = read_overrides(store)?;
    let saved = if override_value.is_null() {
        current.remove(&id);
        json!({})
    } else {
        let headers = override_value
            .get("headers")
            .cloned()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        current.insert(id, override_value);
        headers
    };
    store.update_settings(&json!({PROVIDER_OVERRIDES_KEY: Value::Object(current)}))?;
    Ok(json!({"headers": saved}))
}

/// GET handler — real settings read.
pub async fn get(request: Value, arg1: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = &stdout;
    get_with_store(&crate::handler_seam::open_default_store()?, &request, &arg1)
}

/// PUT handler — real settings write.
pub async fn put(request: Value, arg1: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = &stdout;
    put_with_store(&crate::handler_seam::open_default_store()?, &request, &arg1)
}
