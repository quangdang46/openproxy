#![forbid(unsafe_code)]

// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::Value;

/// JS truthiness over plain JSON values (no marker decoding — see crate
/// docs). `NaN` cannot occur in `serde_json::Value`, so the check reduces
/// to `!= 0.0` for numbers (`-0.0 == 0.0`).
fn json_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Cursor-to-OpenAI response translation — a truthiness passthrough.
///
/// Port of `cursorToOpenAIResponse`
/// (`open-sse/translator/response/cursor-to-openai.js`). Returns `Some`
/// with the chunk itself when it is truthy, `None` when falsy (JS `null`).
/// `state` is unused in the original and absent here.
pub fn cursor_to_openai_response(chunk: &Value) -> Option<&Value> {
    if json_truthy(chunk) {
        Some(chunk)
    } else {
        None
    }
}

// ---- ported engine section ----

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if js_values::js::string_units(v).is_some() {
                "string"
            } else if js_values::js::as_number(v).is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if marker(v, "$undefined").is_some() {
                "undefined"
            } else {
                "object"
            }
        }
    }
}

fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match js_typeof(v) {
        "undefined" => false,
        "object" => !v.is_null(),
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => js_values::js::as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .is_some_and(|s| s != "0"),
        "string" => js_values::js::string_units(v).is_some_and(|u| !u.is_empty()),
        _ => false,
    }
}

/// Port of `cursorToOpenAIResponse` (`js/9router/open-sse/translator/response/cursor-to-openai.js:13`).
///
/// Every truthy path returns `chunk` unchanged — the `object === ... &&
/// choices` checks only document the expected shapes; no branch filters.
/// Only falsy `chunk` maps to `null`. `state` is accepted for signature
/// parity and unused, as in the original.
pub fn cursor_to_open_ai_response(chunk: Value, state: Value) -> Result<Value, String> {
    let _ = &state;
    if js_truthy(&chunk) {
        Ok(chunk)
    } else {
        Ok(Value::Null)
    }
}
