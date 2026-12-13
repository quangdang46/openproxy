//! Pure helpers ported from `src/app/api/v1/models/route.js`
//! (`parseOpenAIStyleModels`, `modelKind`,
//! `inferKindFromUnknownModelId`, `providerMatchesKinds`,
//! `comboMatchesKinds`); handlers and the network/capability
//! lookups stay JS.

use serde_json::Value;

/// `LLM_KIND = "llm"` (`route.js:181`).
pub const LLM_KIND: &str = "llm";

/// `MODEL_TYPE_TO_KIND` (`route.js:186`).
pub fn model_type_to_kind(type_name: &str) -> Option<&'static str> {
    Some(match type_name {
        "image" => "image",
        "tts" => "tts",
        "embedding" => "embedding",
        "stt" => "stt",
        "imageToText" => "imageToText",
        "video" => "video",
        _ => return None,
    })
}

/// `parseOpenAIStyleModels(data)` (`route.js:172`): array passes
/// through; else `data.data || data.models || data.results || []`.
pub fn parse_openai_style_models(data: &Value) -> Value {
    if data.is_array() {
        return data.clone();
    }
    for key in ["data", "models", "results"] {
        if let Some(v) = data.get(key)
            && truthy(v)
        {
            return v.clone();
        }
    }
    Value::Array(Vec::new())
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `modelKind(model)` (`route.js:195`): `kind || type` mapped
/// through `MODEL_TYPE_TO_KIND`, default `"llm"`.
pub fn model_kind(model: &Value) -> &'static str {
    let k = model
        .get("kind")
        .filter(|v| truthy(v))
        .or_else(|| model.get("type").filter(|v| truthy(v)))
        .and_then(Value::as_str);
    match k {
        Some(name) => model_type_to_kind(name).unwrap_or(LLM_KIND),
        None => LLM_KIND,
    }
}

/// `inferKindFromUnknownModelId(modelId)` (`route.js:203`):
/// substring heuristics (embed → embedding; tts|speech|audio|voice
/// → tts; image|imagen|dall-?e|flux|sdxl|sd-|stable-diffusion →
/// image), else `"llm"`.
pub fn infer_kind_from_unknown_model_id(model_id: &str) -> &'static str {
    let lower = model_id.to_lowercase();
    if lower.contains("embed") {
        return "embedding";
    }
    if ["tts", "speech", "audio", "voice"]
        .iter()
        .any(|p| lower.contains(p))
    {
        return "tts";
    }
    if ["image", "imagen", "flux", "sdxl", "sd-", "stable-diffusion"]
        .iter()
        .any(|p| lower.contains(p))
        || dall_e(&lower)
    {
        return "image";
    }
    LLM_KIND
}

fn dall_e(lower: &str) -> bool {
    // /dall-?e/ — "dalle" or "dall-e".
    lower.contains("dalle") || lower.contains("dall-e")
}

/// `providerMatchesKinds(provider, kindFilter)` (`route.js:270`):
/// the provider's `serviceKinds` (non-empty array) or `["llm"]`
/// must intersect the filter.
pub fn provider_matches_kinds(provider: Option<&Value>, kind_filter: &[&str]) -> bool {
    let kinds: Vec<String> = match provider.and_then(|p| p.get("serviceKinds")) {
        Some(Value::Array(a)) if !a.is_empty() => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => vec![LLM_KIND.to_string()],
    };
    kind_filter.iter().any(|k| kinds.iter().any(|pk| pk == k))
}

/// `comboMatchesKinds(combo, kindFilter)` (`route.js:280`):
/// `combo.kind || "llm"` must be in the filter.
pub fn combo_matches_kinds(combo: &Value, kind_filter: &[&str]) -> bool {
    let kind = combo
        .get("kind")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(LLM_KIND);
    kind_filter.contains(&kind)
}
