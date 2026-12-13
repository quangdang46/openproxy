//! Anthropic `count_tokens` estimator: UTF-16 code-unit char counting over system/tools/messages, `ceil(chars/4)`. HTTP handlers stay JS-side.

use serde_json::Value;

/// JS `String.prototype.length` counts UTF-16 code units.
fn utf16_len(s: &str) -> f64 {
    s.encode_utf16().count() as f64
}

/// Approximation of JS `String(number)` for `countValueChars`.
/// See divergences: Rust `Display` never emits exponent notation.
fn js_number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n.is_infinite() {
        return if n > 0.0 {
            "Infinity".to_string()
        } else {
            "-Infinity".to_string()
        };
    }
    if n == n.trunc() && n.abs() < 1e21 {
        // Integral value: JS prints no fraction and no exponent.
        format!("{n:.0}")
    } else {
        format!("{n}")
    }
}

/// Port of `countValueChars` (`route.js:15`): sum of UTF-16 lengths over a
/// JSON value. `null`/missing -> 0; numbers/booleans contribute
/// `String(v).length`; arrays sum items; objects sum
/// `key.length + countValueChars(value)`.
fn count_value_chars(value: Option<&Value>) -> f64 {
    let Some(value) = value else { return 0.0 };
    match value {
        Value::Null => 0.0,
        Value::String(s) => utf16_len(s),
        Value::Number(n) => utf16_len(&js_number_to_string(n.as_f64().unwrap_or(f64::NAN))),
        Value::Bool(b) => utf16_len(if *b { "true" } else { "false" }),
        Value::Array(items) => items.iter().map(|item| count_value_chars(Some(item))).sum(),
        Value::Object(map) => map
            .iter()
            .map(|(key, item)| utf16_len(key) + count_value_chars(Some(item)))
            .sum(),
    }
}

/// Port of `countContentBlockChars` (`route.js:34`).
fn count_content_block_chars(block: Option<&Value>) -> f64 {
    let Some(block) = block else { return 0.0 };
    if block.is_null() {
        return 0.0;
    }
    if let Value::String(s) = block {
        return utf16_len(s);
    }
    // JS `typeof block !== "object"` -> numbers/booleans go through
    // countValueChars. Arrays have no `.type`, landing in `default` —
    // same result either way.
    if !block.is_object() {
        return count_value_chars(Some(block));
    }
    let block_type = block.get("type").and_then(Value::as_str);
    match block_type {
        Some("text") => count_value_chars(block.get("text")),
        Some("tool_use") => {
            count_value_chars(block.get("name")) + count_value_chars(block.get("input"))
        }
        Some("tool_result") => count_value_chars(block.get("content")),
        Some("thinking") => count_value_chars(block.get("thinking")),
        _ => count_value_chars(Some(block)),
    }
}

/// Port of `countMessageChars` (`route.js:52`).
fn count_message_chars(message: Option<&Value>) -> f64 {
    // `!message || typeof message !== "object"` -> 0. Arrays have no
    // `.content` key and contribute 0.
    let Some(message) = message else { return 0.0 };
    if !message.is_object() || message.is_null() {
        return 0.0;
    }
    let content = message.get("content");
    match content {
        Some(Value::String(s)) => utf16_len(s),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .map(|block| count_content_block_chars(Some(block)))
            .sum(),
        other => count_value_chars(other),
    }
}

/// Port of `estimateAnthropicInputTokens` (`route.js:61`).
///
/// Returns `Err` with the JS `TypeError` message where the source
/// throws: an explicit `null` body. A missing argument in JS is the
/// default `{}` — pass `&json!({})` (or any non-null value; primitives
/// count 0).
pub fn estimate_anthropic_input_tokens(body: &Value) -> Result<u64, String> {
    if body.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'messages')".to_string());
    }
    let messages = body.get("messages").and_then(Value::as_array);
    let mut total_chars =
        count_value_chars(body.get("system")) + count_value_chars(body.get("tools"));
    if let Some(messages) = messages {
        for msg in messages {
            total_chars += count_message_chars(Some(msg));
        }
    }
    // Math.ceil(totalChars / 4): totalChars is a non-negative integer.
    Ok(((total_chars / 4.0).ceil()) as u64)
}
