#![forbid(unsafe_code)]

use serde_json::Value;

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
            } else {
                "object"
            }
        }
    }
}

fn js_truthy(v: &Value) -> bool {
    match js_typeof(v) {
        "undefined" => false,
        "object" => !v.is_null(),
        "boolean" => v.as_bool().unwrap_or(false),
        "number" => {
            let n = js_values::js::as_number(v).unwrap_or(f64::NAN);
            n != 0.0 && !n.is_nan()
        }
        "string" => js_values::js::string_units(v)
            .map(|u| !u.is_empty())
            .unwrap_or_else(|| v.as_str().map(|s| !s.is_empty()).unwrap_or(false)),
        _ => true,
    }
}

/// `String(v)` for the JSON-representable subset.
fn js_to_string(v: &Value) -> String {
    match js_typeof(v) {
        "undefined" => "undefined".to_string(),
        "object" => {
            if v.is_null() {
                "null".to_string()
            } else if let Some(units) = js_values::js::string_units(v) {
                String::from_utf16_lossy(&units)
            } else if let Some(items) = v.as_array() {
                items
                    .iter()
                    .map(|x| {
                        if js_typeof(x) == "undefined" || matches!(x, Value::Null) {
                            String::new()
                        } else {
                            js_to_string(x)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            } else {
                "[object Object]".to_string()
            }
        }
        "boolean" => v.as_bool().unwrap_or(false).to_string(),
        "number" => {
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
        }
        "string" => js_values::js::string_units(v)
            .map(|u| String::from_utf16_lossy(&u))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// Port of `cookieHeader` (`open-sse/executors/chatgpt-web/imageGenHttp.js:45`).
///
/// `storageState?.cookies` must be an array; each entry needs a truthy `name`
/// (any JS type — coerced via template literal) and a string `value`.
pub fn cookie_header(storage_state: serde_json::Value) -> Result<serde_json::Value, String> {
    let cookies = storage_state.get("cookies").and_then(|c| c.as_array());
    let mut parts: Vec<String> = Vec::new();
    if let Some(list) = cookies {
        for cookie in list {
            // `cookie?.name` — property access on null/undefined yields
            // undefined (falsy); on primitives yields undefined as well.
            let name = cookie.get("name");
            let name_ok = name.map(js_truthy).unwrap_or(false);
            if !name_ok {
                continue;
            }
            // `typeof cookie.value === "string"` — marker strings count.
            let value = cookie.get("value");
            let value_is_string = value.map(|v| js_typeof(v) == "string").unwrap_or(false);
            if !value_is_string {
                continue;
            }
            // `${cookie.name}=${cookie.value}` — name goes through String().
            let name_string = js_to_string(name.unwrap());
            let value_string = js_to_string(value.unwrap());
            parts.push(format!("{}={}", name_string, value_string));
        }
    }
    Ok(Value::String(parts.join("; ")))
}
