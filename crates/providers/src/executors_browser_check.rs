#![forbid(unsafe_code)]

use serde_json::Value;

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

/// JS truthiness for wire values (markers included).
fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true,
        Value::Object(o) => {
            if o.len() == 1 && o.contains_key("$num") {
                let n = o
                    .get("$num")
                    .and_then(|x| x.as_str())
                    .and_then(|s| match s {
                        "NaN" => Some(f64::NAN),
                        "Infinity" => Some(f64::INFINITY),
                        "-Infinity" => Some(f64::NEG_INFINITY),
                        "-0" => Some(-0.0),
                        _ => s.parse::<f64>().ok(),
                    })
                    .unwrap_or(f64::NAN);
                n != 0.0 && !n.is_nan()
            } else {
                true
            }
        }
    }
}

/// `message.toLowerCase()` — the source calls the method unconditionally on a
/// truthy `message`; a truthy non-string has no such method.
fn lowercased(message: &Value) -> Result<String, String> {
    if let Some(units) = js_values::js::string_units(message) {
        return Ok(String::from_utf16_lossy(&units).to_lowercase());
    }
    if let Value::String(s) = message {
        return Ok(s.to_lowercase());
    }
    Err("TypeError: message.toLowerCase is not a function".to_string())
}

/// Port of `isMissingBrowserExecutable` (`open-sse/executors/browserExecutableCheck.js:9`).
pub fn is_missing_browser_executable(
    message: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if !js_truthy(&message) {
        return Ok(Value::Bool(false));
    }
    let lower = lowercased(&message)?;
    Ok(Value::Bool(
        lower.contains("executable doesn't exist")
            || lower.contains("executablenotfound")
            || lower.contains("playwright install")
            || (lower.contains("chromium") && lower.contains("download")),
    ))
}

/// Port of `isMissingDisplay` (`open-sse/executors/browserExecutableCheck.js:61`).
pub fn is_missing_display(message: serde_json::Value) -> Result<serde_json::Value, String> {
    if !js_truthy(&message) {
        return Ok(Value::Bool(false));
    }
    let lower = lowercased(&message)?;
    Ok(Value::Bool(
        lower.contains("xserver")
            || lower.contains("x server")
            || lower.contains("headed browser without")
            || lower.contains("$display"),
    ))
}
