#![forbid(unsafe_code)]

use serde_json::{Value, json};

pub const OPENAI_COMPATIBLE_PREFIX: &str = "openai-compatible-";
pub const ANTHROPIC_COMPATIBLE_PREFIX: &str = "anthropic-compatible-";
pub const CUSTOM_EMBEDDING_PREFIX: &str = "custom-embedding-";

fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// JS `v?.trim()` truthiness: non-string (or missing) is falsy.
fn trim_truthy(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn trim_str(v: Option<&Value>) -> String {
    v.and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// `(baseUrl || DEFAULT).trim()` then strip one trailing `/`
/// (`route.js:66,84`).
fn base_url_trimmed(body: &Value, default: &str) -> String {
    let raw = if js_truthy(body.get("baseUrl")) {
        body.get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    } else {
        default.to_string()
    };
    let trimmed = raw.trim();
    // JS `.replace(/\/$/, "")` removes at most one trailing slash.
    trimmed.strip_suffix('/').unwrap_or(trimmed).to_string()
}

/// POST validation + node shaping (`route.js:37-99`). Returns
/// `{node}` (without `id`; the caller supplies the `generateId()`
/// suffix) or `{error, status}`. JS spreads: on the
/// openai-compatible branch `baseUrl` is NOT slash-stripped
/// (`route.js:58`), unlike the other two (`:66,:84`).
pub fn normalize_node_input(body: &Value, generate_id: &str) -> Value {
    if !trim_truthy(body.get("name")) {
        return json!({"error": "Name is required", "status": 400});
    }
    if !trim_truthy(body.get("prefix")) {
        return json!({"error": "Prefix is required", "status": 400});
    }
    let node_type = match body.get("type") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => "openai-compatible".to_string(),
    };
    let prefix = trim_str(body.get("prefix"));
    let name = trim_str(body.get("name"));
    if node_type == "openai-compatible" {
        let api_type = body.get("apiType").and_then(Value::as_str);
        if !matches!(api_type, Some("chat") | Some("responses")) {
            return json!({"error": "Invalid OpenAI compatible API type", "status": 400});
        }
        let api_type = api_type.unwrap();
        let base_raw = if js_truthy(body.get("baseUrl")) {
            body.get("baseUrl")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        } else {
            "https://api.openai.com/v1".to_string()
        };
        return json!({"node": {
            "id": format!("{OPENAI_COMPATIBLE_PREFIX}{api_type}-{generate_id}"),
            "type": "openai-compatible", "prefix": prefix, "apiType": api_type,
            "baseUrl": base_raw.trim(), "name": name,
        }});
    }
    if node_type == "custom-embedding" {
        let mut sanitized = base_url_trimmed(body, "https://api.openai.com/v1");
        if let Some(stripped) = sanitized.strip_suffix("/embeddings") {
            sanitized = stripped.to_string();
        }
        return json!({"node": {
            "id": format!("{CUSTOM_EMBEDDING_PREFIX}{generate_id}"),
            "type": "custom-embedding", "prefix": prefix,
            "baseUrl": sanitized, "name": name,
        }});
    }
    if node_type == "anthropic-compatible" {
        let mut sanitized = base_url_trimmed(body, "https://api.anthropic.com/v1");
        if let Some(stripped) = sanitized.strip_suffix("/messages") {
            sanitized = stripped.to_string();
        }
        return json!({"node": {
            "id": format!("{ANTHROPIC_COMPATIBLE_PREFIX}{generate_id}"),
            "type": "anthropic-compatible", "prefix": prefix,
            "baseUrl": sanitized, "name": name,
        }});
    }
    json!({"error": "Invalid provider node type", "status": 400})
}

/// GET core over an injected store: all provider nodes.
pub fn get_with_store(store: &crate::handler_seam::SqliteStore) -> Result<Value, String> {
    Ok(json!({"nodes": store.get_provider_nodes(None)?}))
}

/// POST core over an injected store: validate/shape via
/// [`normalize_node_input`] with an entropy id suffix
/// (`generateId()`), persist, return `{node}`.
pub fn post_with_store(
    store: &crate::handler_seam::SqliteStore,
    request: &Value,
) -> Result<Value, String> {
    let body = crate::handler_seam::request_body(request);
    let suffix: String = crate::entropy::random_bytes(6)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let normalized = normalize_node_input(&body, &suffix);
    if let Some(error) = normalized.get("error").and_then(Value::as_str) {
        return Ok(json!({
            "error": error,
            "status": normalized.get("status").cloned().unwrap_or(json!(400)),
        }));
    }
    let node = normalized.get("node").cloned().unwrap_or(Value::Null);
    let created = store.create_provider_node(&node)?;
    Ok(json!({"node": created}))
}

/// GET handler — real store read.
pub async fn get(stdout: &mut String) -> Result<Value, String> {
    let _ = &stdout;
    get_with_store(&crate::handler_seam::open_default_store()?)
}

/// POST handler — real store write.
pub async fn post(request: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = &stdout;
    post_with_store(&crate::handler_seam::open_default_store()?, &request)
}
