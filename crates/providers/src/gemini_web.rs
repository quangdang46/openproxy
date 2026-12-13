#![forbid(unsafe_code)]

use serde_json::Value;

/// Approximation of JS `String(number)` — see divergences.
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
        format!("{n:.0}")
    } else {
        format!("{n}")
    }
}

/// JS truthiness over plain JSON (no wire markers).
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// JS `String(v)` / template-literal `${v}` for the JSON-representable
/// subset. In JS `undefined`/`null` array elements join as `""`, but
/// top-level `null` stringifies as `"null"`.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// Port of `buildImagePrompt` (`open-sse/executors/gemini-web/imageGen.js:87`).
///
/// `size` truthy → `" (aspect ratio {size})"` hint is inserted between
/// `"Generate an image"` and `": {prompt}"`.
pub fn build_image_prompt(prompt: &Value, size: &Value) -> String {
    let mut out = String::from("Generate an image");
    if js_truthy(size) {
        out.push_str(" (aspect ratio ");
        out.push_str(&js_to_string(size));
        out.push(')');
    }
    out.push_str(": ");
    out.push_str(&js_to_string(prompt));
    out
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

fn js_truthy_value(v: &Value) -> bool {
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

fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

/// JS `String(v)` / template `${v}` for the JSON-representable subset, as
/// UTF-16 code units (lone surrogates preserved via `$utf16` markers).
fn js_to_string_units(v: &Value) -> Option<Vec<u16>> {
    match js_typeof(v) {
        "undefined" => Some("undefined".encode_utf16().collect()),
        "object" => {
            if v.is_null() {
                Some("null".encode_utf16().collect())
            } else if let Some(units) = js_values::js::string_units(v) {
                Some(units)
            } else if marker(v, "$date").is_some() {
                // Date#toString is locale/TZ dependent; recorded inputs that
                // need it are already divergent elsewhere — best effort.
                Some("Invalid Date".encode_utf16().collect())
            } else if marker(v, "$map").is_some() {
                Some("[object Map]".encode_utf16().collect())
            } else if marker(v, "$set").is_some() {
                Some("[object Set]".encode_utf16().collect())
            } else if let Some(b) = marker(v, "$bigint").and_then(|b| b.as_str()) {
                Some(b.encode_utf16().collect())
            } else {
                match v {
                    Value::Array(items) => {
                        // Array#toString = join(",") — null/undefined → "".
                        let mut out: Vec<u16> = Vec::new();
                        for (i, x) in items.iter().enumerate() {
                            if i > 0 {
                                out.push(u16::from(b','));
                            }
                            if !is_nullish(x) {
                                out.extend(js_to_string_units(x)?);
                            }
                        }
                        Some(out)
                    }
                    Value::Object(_) => Some("[object Object]".encode_utf16().collect()),
                    _ => None,
                }
            }
        }
        "number" => Some(
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
                .encode_utf16()
                .collect(),
        ),
        "boolean" => Some(
            if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            }
            .encode_utf16()
            .collect(),
        ),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(|s| s.encode_utf16().collect()),
        "string" => js_values::js::string_units(v),
        _ => None,
    }
}

/// Port of `buildImagePrompt` (`open-sse/executors/gemini-web/imageGen.js:87`).
///
/// ```js
/// const hints = size ? ` (aspect ratio ${size})` : "";
/// return `Generate an image${hints}: ${prompt}`;
/// ```
pub fn build_image_prompt_value(
    prompt: serde_json::Value,
    size: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let mut out: Vec<u16> = "Generate an image".encode_utf16().collect();
    if js_truthy_value(&size) {
        out.extend(" (aspect ratio ".encode_utf16());
        out.extend(
            js_to_string_units(&size)
                .ok_or_else(|| "TypeError: Cannot convert value to string".to_string())?,
        );
        out.extend(")".encode_utf16());
    }
    out.extend(": ".encode_utf16());
    out.extend(
        js_to_string_units(&prompt)
            .ok_or_else(|| "TypeError: Cannot convert value to string".to_string())?,
    );
    Ok(js_values::js::utf16_string(&out))
}
