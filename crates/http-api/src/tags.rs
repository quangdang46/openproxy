// ===== `rust/tags-api` (micro-crate `tags-api`) =====
//! Pure helpers ported from `src/app/api/tags/route.js` (the CORS
//! header set and the GET body shape) plus the GET handler itself,
//! which serves the static `ollamaModels` config from
//! `open-sse/config/ollamaModels.js`.

use serde_json::{Map, Value, json};

/// GET body (`route.js:14`): the `ollamaModels` config passed through
/// as JSON text.
/// `CORS_HEADERS` (`route.js:3-7`).
pub fn cors_headers() -> Map<String, Value> {
    let mut h = Map::new();
    h.insert("Access-Control-Allow-Origin".into(), json!("*"));
    h.insert("Access-Control-Allow-Methods".into(), json!("GET, OPTIONS"));
    h.insert("Access-Control-Allow-Headers".into(), json!("*"));
    h
}

pub fn get_body(ollama_models: &Value) -> String {
    ollama_models.to_string()
}

/// GET headers (`route.js:15`): `Content-Type: application/json` merged
/// with `CORS_HEADERS`.
pub fn get_headers() -> Map<String, Value> {
    let mut h = Map::new();
    h.insert("Content-Type".into(), json!("application/json"));
    h.extend(cors_headers());
    h
}

/// OPTIONS handler — bare Response.
pub async fn options() -> Result<Value, String> {
    Ok(json!({"status": 200, "headers": Value::Object(cors_headers())}))
}

/// GET handler — returns the static `ollamaModels` config
/// (`open-sse/config/ollamaModels.js`: two placeholder models,
/// `llama3.2` and `qwen2.5`) as the JSON body, with the
/// `Content-Type: application/json` + CORS headers.
pub async fn get() -> Result<Value, String> {
    Ok(json!({
        "status": 200,
        "headers": get_headers(),
        "body": ollama_models(),
    }))
}

/// The static `ollamaModels` config (`open-sse/config/ollamaModels.js`).
pub fn ollama_models() -> Value {
    json!({
        "models": [
            {
                "name": "llama3.2",
                "modified_at": "2025-12-26T00:00:00Z",
                "size": 2000000000,
                "digest": "abc123def456",
                "details": { "format": "gguf", "family": "llama", "parameter_size": "3B", "quantization_level": "Q4_K_M" }
            },
            {
                "name": "qwen2.5",
                "modified_at": "2025-12-26T00:00:00Z",
                "size": 4000000000u64,
                "digest": "def456abc123",
                "details": { "format": "gguf", "family": "qwen", "parameter_size": "7B", "quantization_level": "Q4_K_M" }
            }
        ]
    })
}
