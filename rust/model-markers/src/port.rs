//! The Rust port of `open-sse/utils/modelMarkers.js`.

#![forbid(unsafe_code)]

use serde_json::Value;
use std::sync::LazyLock;

static RE_CONTEXT_MARKER: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)\[1m\]$").unwrap());

fn js_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(_) => {
            crate::js::string_units(v).map(|u| String::from_utf16_lossy(&u).to_string())
        }
        _ => None,
    }
}

/// Port of `stripModelContextMarker` (`open-sse/utils/modelMarkers.js:17`).
pub fn strip_model_context_marker(model_str: Value) -> Result<Value, String> {
    // JS: typeof modelStr !== "string" → passthrough with contextMarker null
    let Some(s) = js_string(&model_str) else {
        return Ok(serde_json::json!({
            "model": model_str,
            "contextMarker": Value::Null,
        }));
    };
    let trimmed = s.trim().to_string();
    if !RE_CONTEXT_MARKER.is_match(&trimmed) {
        return Ok(serde_json::json!({
            "model": model_str,
            "contextMarker": Value::Null,
        }));
    }
    // match[0] is "[1m]"-ish (4 UTF-16 units); model = trimmed minus it
    let unit_len = trimmed.encode_utf16().count();
    let keep = unit_len.saturating_sub(4);
    let units: Vec<u16> = trimmed.encode_utf16().collect();
    let model = String::from_utf16_lossy(&units[..keep]).to_string();
    // match[0].slice(1,-1).toLowerCase() — always "1m"
    Ok(serde_json::json!({
        "model": model,
        "contextMarker": "1m",
    }))
}
