#![forbid(unsafe_code)]

use serde_json::{Value, json};

/// `KIND_ENDPOINT` (`route.js:6`).
pub fn kind_endpoint(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "llm" | "imageToText" => "/v1/chat/completions",
        "image" => "/v1/images/generations",
        "tts" => "/v1/audio/speech",
        "stt" => "/v1/audio/transcriptions",
        "embedding" => "/v1/embeddings",
        "webSearch" => "/v1/search",
        "webFetch" => "/v1/fetch",
        _ => return None,
    })
}

/// `TTS_VOICES_API` (`route.js:16`).
pub fn tts_voices_api(provider_id: &str) -> bool {
    matches!(
        provider_id,
        "elevenlabs" | "edge-tts" | "deepgram" | "inworld" | "local-device"
    )
}

/// `buildInfo({alias, providerId, model, kind, providerInfo})`
/// (`route.js:18`). Optional model fields are copied only when
/// truthy, matching the JS guards.
pub fn build_info(
    alias: &str,
    provider_id: &str,
    model: &Value,
    kind: &str,
    provider_info: Option<&Value>,
) -> Value {
    let model_id = model.get("id").and_then(Value::as_str).unwrap_or_default();
    let name_field = model
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let mut out = json!({
        "id": format!("{alias}/{model_id}"),
        "name": name_field.unwrap_or(model_id),
        "kind": kind,
        "owned_by": alias,
        "endpoint": kind_endpoint(kind),
    });
    for key in [
        "params",
        "capabilities",
        "options",
        "dimensions",
        "contextWindow",
    ] {
        if let Some(v) = model.get(key)
            && !matches!(v, Value::Null | Value::Bool(false))
        {
            out[key] = v.clone();
        }
    }
    if kind == "tts" && tts_voices_api(provider_id) {
        out["voicesUrl"] = json!(format!("/v1/audio/voices?provider={provider_id}"));
    }
    if kind == "webSearch"
        && let Some(cfg) = provider_info.and_then(|p| p.get("searchConfig"))
    {
        if let Some(v) = cfg.get("searchTypes") {
            out["searchTypes"] = v.clone();
        }
        if let Some(v) = cfg.get("maxMaxResults")
            && !matches!(v, Value::Null | Value::Bool(false))
        {
            out["maxResults"] = v.clone();
        }
        if let Some(v) = cfg.get("requiredOptions") {
            out["required"] = v.clone();
        }
    }
    out
}

/// CORS headers (`route.js` OPTIONS): only Origin + Methods, no Allow-Headers.
pub fn cors_headers() -> Value {
    json!({
        "Access-Control-Allow-Origin": "*",
        "Access-Control-Allow-Methods": "GET, OPTIONS",
    })
}

/// OPTIONS handler.
pub async fn options() -> Result<Value, String> {
    Ok(json!({"status": 200, "headers": cors_headers()}))
}

/// GET handler over the embedded static catalog: `{data: [info]}`
/// for every provider/model, optionally filtered by request `kind`
/// (default `"llm"`).
pub async fn get(request: Value) -> Result<Value, String> {
    let kind = request
        .get("kind")
        .or_else(|| request.get("query").and_then(|q| q.get("kind")))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("llm")
        .to_string();
    let catalog = crate::handler_seam::static_model_catalog();
    let mut data = Vec::new();
    if let Some(providers) = catalog.as_object() {
        for (provider_id, _models) in providers {
            let alias = crate::handler_seam::provider_alias(provider_id);
            for model in crate::handler_seam::static_models(provider_id) {
                data.push(build_info(&alias, provider_id, &model, &kind, None));
            }
        }
    }
    Ok(json!({"object": "list", "data": data}))
}
