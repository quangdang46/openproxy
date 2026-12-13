#![forbid(unsafe_code)]

use serde_json::{Value, json};

/// `KIND_SLUG_MAP` (`route.js:5-12`).
pub const KIND_SLUG_MAP: &[(&str, &[&str])] = &[
    ("image", &["image"]),
    ("tts", &["tts"]),
    ("stt", &["stt"]),
    ("embedding", &["embedding"]),
    ("image-to-text", &["imageToText"]),
    ("web", &["webSearch", "webFetch"]),
];

fn js_truthy_str(s: &str) -> bool {
    !s.is_empty()
}

/// `Array.isArray(model) ? model : [model]`, `filter(Boolean)`,
/// `join("/")` (`route.js:44-45`). A non-array string segment is the
/// single path element.
pub fn join_identifier(segments: &Value) -> String {
    let parts: Vec<String> = match segments {
        Value::Array(items) => items
            .iter()
            .filter_map(|v| match v {
                Value::String(s) if js_truthy_str(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        Value::String(s) if js_truthy_str(s) => vec![s.clone()],
        _ => Vec::new(),
    };
    parts.join("/")
}

/// `path.length === 1 ? KIND_SLUG_MAP[identifier] : null`
/// (`route.js:46`). `segments` is the raw catch-all param (string or
/// array); the JS length test is on the unfiltered array.
pub fn kind_filter(segments: &Value, identifier: &str) -> Option<Vec<String>> {
    let len1 = match segments {
        Value::Array(items) => items.len() == 1,
        _ => true,
    };
    if !len1 {
        return None;
    }
    KIND_SLUG_MAP
        .iter()
        .find(|(slug, _)| *slug == identifier)
        .map(|(_, kinds)| kinds.iter().map(|k| k.to_string()).collect())
}

/// GET single-model 404 body (`route.js:60-69`).
pub fn model_not_found_body(identifier: &str) -> Value {
    json!({"error": {
        "message": format!("The model '{identifier}' does not exist or you do not have access to it."),
        "type": "invalid_request_error",
        "code": "model_not_found",
    }})
}

/// GET kind-list body `{object: "list", data}` (`route.js:51`).
pub fn models_list_body(data: &[Value]) -> Value {
    json!({"object": "list", "data": data})
}

/// CORS headers (`route.js` OPTIONS).
pub fn cors_headers() -> Value {
    json!({
        "Access-Control-Allow-Origin": "*",
        "Access-Control-Allow-Methods": "GET, OPTIONS",
        "Access-Control-Allow-Headers": "*",
    })
}

/// GET handler over the embedded static catalog (`route.js:44-69`):
/// kind slug -> kind list; `alias/model` -> single model info;
/// otherwise the model_not_found body.
pub async fn get(request: Value, arg1: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = &stdout;
    let segments = if arg1.is_null() {
        request
            .get("segments")
            .or_else(|| request.get("params").and_then(|p| p.get("model")))
            .cloned()
            .unwrap_or(Value::Null)
    } else {
        arg1
    };
    let identifier = join_identifier(&segments);
    if let Some(kinds) = kind_filter(&segments, &identifier) {
        let mut data = Vec::new();
        for kind in &kinds {
            let info = crate::models_info::get(json!({"kind": kind})).await?;
            if let Some(rows) = info.get("data").and_then(Value::as_array) {
                data.extend(rows.iter().cloned());
            }
        }
        return Ok(models_list_body(&data));
    }
    if let Some((alias, model_id)) = identifier.split_once('/') {
        let provider_id = crate::handler_seam::resolve_provider_id(alias);
        if let Some(model) = crate::handler_seam::static_models(&provider_id)
            .into_iter()
            .find(|m| m.get("id").and_then(Value::as_str) == Some(model_id))
        {
            return Ok(crate::models_info::build_info(
                alias,
                &provider_id,
                &model,
                "llm",
                None,
            ));
        }
    }
    Ok(model_not_found_body(&identifier))
}

/// OPTIONS handler — bare CORS `Response`.
pub async fn options() -> Result<Value, String> {
    Ok(json!({"status": 200, "headers": cors_headers()}))
}
