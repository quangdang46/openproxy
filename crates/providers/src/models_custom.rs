#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

/// `CAPACITY_META` keys (`shared/constants/models.js:46`).
pub const CAPACITY_KEYS: &[&str] = &["vision", "search", "reasoning"];

/// `STT_TRANSPORT_META` keys (`shared/constants/models.js:58`).
pub const STT_TRANSPORTS: &[&str] = &["gemini-live"];

/// `sanitizeCaps(caps)` (`route.js:8`): boolean whitelist over
/// `CAPACITY_META` keys; `null` when caps is not an object or no
/// whitelisted boolean survives.
pub fn sanitize_caps(caps: &Value) -> Value {
    let Some(obj) = caps.as_object() else {
        return Value::Null;
    };
    let mut clean = serde_json::Map::new();
    for key in CAPACITY_KEYS {
        if let Some(Value::Bool(b)) = obj.get(*key) {
            clean.insert((*key).to_string(), Value::Bool(*b));
        }
    }
    if clean.is_empty() {
        Value::Null
    } else {
        Value::Object(clean)
    }
}

/// `sanitizeTransport(transport, type)` (`route.js:23`): only
/// `type === "stt"` with a whitelisted transport survives, trimmed.
pub fn sanitize_transport(transport: &Value, ty: &str) -> Value {
    if ty != "stt" {
        return Value::Null;
    }
    let Some(s) = transport.as_str() else {
        return Value::Null;
    };
    if STT_TRANSPORTS.contains(&s) {
        json!(s.trim())
    } else {
        Value::Null
    }
}

const CUSTOM_SCOPE: &str = "customModels";

fn custom_key(provider_alias: &str, id: &str, ty: &str) -> String {
    format!("{provider_alias}|{id}|{ty}")
}

fn truthy_string(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) if n.as_f64().is_some_and(|x| x != 0.0) => Some(n.to_string()),
        Some(Value::Bool(true)) => Some("true".to_string()),
        _ => None,
    }
}

/// GET core over an injected store (`custom/route.js:28-36`).
pub fn get_with_store(store: &crate::handler_seam::SqliteStore) -> Result<Value, String> {
    Ok(json!({"models": store.get_custom_models()?}))
}

/// POST core over an injected store (`custom/route.js:39-53` +
/// `aliasRepo.js:34-51` merge semantics, mirroring the server route).
pub fn post_with_store(
    store: &crate::handler_seam::SqliteStore,
    request: &Value,
) -> Result<Value, String> {
    let body = crate::handler_seam::request_body(request);
    let provider_alias = truthy_string(body.get("providerAlias"))
        .ok_or_else(|| "providerAlias and id required".to_string())?;
    let id =
        truthy_string(body.get("id")).ok_or_else(|| "providerAlias and id required".to_string())?;
    let ty = truthy_string(body.get("type")).unwrap_or_else(|| "llm".to_string());
    let mut incoming = Map::new();
    incoming.insert("providerAlias".into(), json!(provider_alias));
    incoming.insert("id".into(), json!(id));
    incoming.insert("type".into(), json!(ty));
    if let Some(name) = body.get("name").filter(|v| !v.is_null()) {
        incoming.insert("name".into(), name.clone());
    }
    let caps = sanitize_caps(body.get("caps").unwrap_or(&Value::Null));
    if !caps.is_null() {
        incoming.insert("caps".into(), caps);
    }
    let transport = sanitize_transport(body.get("transport").unwrap_or(&Value::Null), &ty);
    if !transport.is_null() {
        incoming.insert("transport".into(), transport);
    }
    let key = custom_key(&provider_alias, &id, &ty);
    let prev = store.kv_get(CUSTOM_SCOPE, &key)?;
    let added = prev.is_none();
    let mut next = prev
        .as_ref()
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if added {
        next.insert("providerAlias".into(), json!(provider_alias));
        next.insert("id".into(), json!(id));
        next.insert("type".into(), json!(ty));
        let name = incoming
            .get("name")
            .filter(|v| truthy_string(Some(v)).is_some())
            .cloned()
            .unwrap_or_else(|| json!(id));
        next.insert("name".into(), name);
    } else if let Some(name) = incoming
        .get("name")
        .filter(|v| truthy_string(Some(v)).is_some())
    {
        next.insert("name".into(), name.clone());
    }
    for field in ["caps", "transport"] {
        if let Some(v) = incoming.get(field) {
            next.insert(field.into(), v.clone());
        }
    }
    store.kv_set(CUSTOM_SCOPE, &key, &Value::Object(next))?;
    Ok(json!({"success": true, "added": added}))
}

/// DELETE core over an injected store (`custom/route.js:56-71`):
/// ids from the request object/query, `type` defaults to `"llm"`.
pub fn delete_with_store(
    store: &crate::handler_seam::SqliteStore,
    request: &Value,
) -> Result<Value, String> {
    let q = request.get("query").unwrap_or(request);
    let provider_alias = truthy_string(q.get("providerAlias"))
        .ok_or_else(|| "providerAlias and id required".to_string())?;
    let id =
        truthy_string(q.get("id")).ok_or_else(|| "providerAlias and id required".to_string())?;
    let ty = truthy_string(q.get("type")).unwrap_or_else(|| "llm".to_string());
    store.kv_delete(CUSTOM_SCOPE, &custom_key(&provider_alias, &id, &ty))?;
    Ok(json!({"success": true}))
}

/// GET handler — real store read.
pub async fn get() -> Result<Value, String> {
    get_with_store(&crate::handler_seam::open_default_store()?)
}

/// POST handler — real store write.
pub async fn post(request: Value) -> Result<Value, String> {
    post_with_store(&crate::handler_seam::open_default_store()?, &request)
}

/// DELETE handler — ids ride on the request value when the host
/// supplies one via [`delete_with_store`]; the zero-arg form has no
/// id to delete and reports that instead of faking success.
pub async fn delete() -> Result<Value, String> {
    Err("providerAlias and id required".to_string())
}
