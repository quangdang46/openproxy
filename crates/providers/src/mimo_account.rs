#![forbid(unsafe_code)]

use serde_json::Value;

/// `API_BASE_BY_REGION` (`mimoAccount.js:35-41`).
const API_BASE_CN: &str = "https://mimo-server-cn.xiaomimimo.com";
const API_BASE_SGP: &str = "https://mimo-server-sgp.xiaomimimo.com";
const API_BASE_AMS: &str = "https://mimo-server-ams.xiaomimimo.com";
const API_BASE_RU: &str = "https://mimo-server-ru.xiaomimimo.com";
const API_BASE_IN: &str = "https://mimo-server-in.xiaomimimo.com";

/// JS truthiness for plain `serde_json::Value`.
fn js_falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64().is_none_or(|f| f == 0.0 || f.is_nan()),
        Value::String(s) => s.is_empty(),
        Value::Array(_) | Value::Object(_) => false,
    }
}

/// JS `ToString` for the JSON-representable subset: primitives verbatim,
/// arrays comma-join (nullish elements → `""`), objects →
/// `"[object Object]"`.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                // Array#join: null/undefined elements → ""; everything
                // else ToString'd (0/false/"" still produce "0"/"false"/"").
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

/// Port of `resolveMimoServerBase` (`open-sse/shared/mimoAccount.js:147`).
///
/// `provider_specific_data` is the account's `providerSpecificData` JSON
/// blob; `None` (or any non-object / missing / falsy `region`) resolves
/// to the SGP default, matching `providerSpecificData?.region || ""`.
pub fn resolve_mimo_server_base(provider_specific_data: Option<&Value>) -> &'static str {
    // `providerSpecificData?.region` — `?.` on null/undefined yields
    // undefined; on primitives/arrays `.region` is undefined too.
    let region = provider_specific_data
        .and_then(|d| d.get("region"))
        .filter(|v| !js_falsy(v));
    let key = region.map(js_to_string).unwrap_or_default().to_lowercase();
    match key.as_str() {
        "cn" => API_BASE_CN,
        "ams" => API_BASE_AMS,
        "ru" => API_BASE_RU,
        "in" => API_BASE_IN,
        // "sgp" and every unknown/empty region fall back to the default.
        _ => API_BASE_SGP,
    }
}

// ---- ported engine section ----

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

fn js_falsy_value(v: &Value) -> bool {
    match js_typeof(v) {
        "undefined" => true,
        "object" => v.is_null(),
        "boolean" => !v.as_bool().unwrap_or(false),
        "number" => {
            let n = js_values::js::as_number(v).unwrap_or(f64::NAN);
            n == 0.0 || n.is_nan()
        }
        "string" => js_values::js::string_units(v)
            .map(|u| u.is_empty())
            .unwrap_or_else(|| v.as_str().map(|s| s.is_empty()).unwrap_or(false)),
        _ => false,
    }
}

/// Port of `resolveMimoServerBase` (`open-sse/shared/mimoAccount.js:141`).
///
/// `String(providerSpecificData?.region || "").toLowerCase()` looked up in
/// `API_BASE_BY_REGION`, falling back to the SGP (international) cluster.
pub fn resolve_mimo_server_base_value(
    provider_specific_data: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    // `providerSpecificData?.region` — `?.` on null/undefined yields undefined;
    // on primitives/arrays `.region` is undefined too.
    let region = provider_specific_data
        .as_ref()
        .and_then(|d| d.get("region"))
        .filter(|v| !js_falsy_value(v));
    let region_string = region.map(js_to_string).unwrap_or_default();
    // JS `toLowerCase` — ASCII-equivalent for every region key in the table.
    let key = region_string.to_lowercase();
    let base = match key.as_str() {
        "cn" => "https://mimo-server-cn.xiaomimimo.com",
        "ams" => "https://mimo-server-ams.xiaomimimo.com",
        "ru" => "https://mimo-server-ru.xiaomimimo.com",
        "in" => "https://mimo-server-in.xiaomimimo.com",
        // "sgp" and every unknown/empty region fall back to the default.
        _ => "https://mimo-server-sgp.xiaomimimo.com",
    };
    Ok(Value::String(base.to_string()))
}
