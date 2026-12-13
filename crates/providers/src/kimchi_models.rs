#![forbid(unsafe_code)]

// ---- typed implementation ------------------------------------------------------

use serde_json::{Map, Value, json};

const KIMCHI_API: &str = "https://llm.kimchi.dev";

/// JS `String.prototype.trim` whitespace (incl. U+FEFF).
fn is_js_ws(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_ws)
}

/// JS truthiness for plain JSON values.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `String(v)` for the plain-JSON subset.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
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
        Value::Object(_) => "[object Object]".into(),
    }
}

/// JS `ToNumber`/`Number(v)` for plain JSON.
fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => js_str_to_number(s),
        Value::Array(items) => {
            let joined = items
                .iter()
                .map(|x| {
                    if x.is_null() {
                        String::new()
                    } else {
                        js_to_string(x)
                    }
                })
                .collect::<Vec<_>>()
                .join(",");
            js_str_to_number(&joined)
        }
        Value::Object(_) => f64::NAN,
    }
}

/// JS `ToNumber(string)`: trimmed string must be a valid numeric literal.
fn js_str_to_number(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    let (neg, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let body = if rest.eq_ignore_ascii_case("infinity") {
        f64::INFINITY
    } else if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            u64::from_str_radix(hex, 16)
                .map(|v| v as f64)
                .unwrap_or(f64::NAN)
        } else {
            f64::NAN
        }
    } else if is_js_decimal_literal(rest) {
        rest.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    };
    if body.is_nan() {
        f64::NAN
    } else if neg {
        -body
    } else {
        body
    }
}

fn is_js_decimal_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    let mut int_digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        int_digits += 1;
    }
    let mut frac_digits = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            frac_digits += 1;
        }
    }
    if int_digits == 0 && frac_digits == 0 {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }
    i == b.len()
}

/// JS number → JSON value: integer-valued f64 emit as integers.
fn js_num(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
        Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

/// `obj[key]` for plain JSON objects; primitives box to `undefined`.
fn get_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// First JS-truthy of `obj[k1] || obj[k2] || …`.
fn first_truthy<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .filter_map(|k| get_prop(v, k))
        .find(|p| js_truthy(p))
}

/// Canonical JS array-index key → numeric value; these sort before all
/// other own keys in `Object.entries`/spread order.
fn js_array_index(k: &str) -> Option<u32> {
    if k.is_empty() || k.len() > 10 || (k.len() > 1 && k.starts_with('0')) {
        return None;
    }
    if !k.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = k.parse().ok()?;
    (n < 4_294_967_295).then_some(n as u32)
}

/// Own enumerable entries in JS spread order.
fn ordered_entries(o: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut idx: Vec<(u32, &String, &Value)> = Vec::new();
    let mut rest: Vec<(&String, &Value)> = Vec::new();
    for (k, v) in o {
        match js_array_index(k) {
            Some(n) => idx.push((n, k, v)),
            None => rest.push((k, v)),
        }
    }
    idx.sort_by_key(|(n, ..)| *n);
    idx.into_iter()
        .map(|(.., k, v)| (k, v))
        .chain(rest)
        .collect()
}

/// `Number(limits.a || item.b || item.c) || undefined` — first JS-truthy
/// candidate, `Number()` coerced; falsy numeric result → `None`.
fn coerce_number_chain(candidates: &[Option<&Value>]) -> Option<f64> {
    let v = candidates.iter().flatten().find(|v| js_truthy(v))?;
    let n = js_to_number(v);
    (n != 0.0 && !n.is_nan()).then_some(n)
}

/// `buildKimchiModelsUrl(endpoint)`.
///
/// `endpoint: None` models the JS non-string case (`typeof endpoint !==
/// "string"` → `""`). The endpoint is trimmed; blank → `KIMCHI_API`;
/// trailing `/`s stripped; `/v1/models/metadata?include_in_cli=true`
/// appended.
pub fn build_kimchi_models_url(endpoint: Option<&str>) -> String {
    let mut base = endpoint.unwrap_or("").trim_matches(is_js_ws).to_string();
    if base.is_empty() {
        base = KIMCHI_API.to_string();
    }
    while base.ends_with('/') {
        base.pop();
    }
    format!("{base}/v1/models/metadata?include_in_cli=true")
}

/// `normalizeKimchiModel(item)` → normalized model object, or `None`
/// (JS `null`) when the item is not a plain object or its id chain is
/// absent/blank.
pub fn normalize_kimchi_model(item: &Value) -> Option<Value> {
    // `!item || typeof item !== "object"` → null. Arrays have no named
    // props in JSON, so they fall through to the id chain and miss.
    if !matches!(item, Value::Object(_)) {
        return None;
    }

    // `item.slug || item.id || item.model || item.name` — first truthy;
    // must be a string, then JS-trimmed non-empty.
    let id_val = first_truthy(item, &["slug", "id", "model", "name"])?;
    let id_str = match id_val {
        Value::String(s) => s.clone(),
        _ => return None,
    };
    let id_trimmed = js_trim(&id_str).to_string();
    if id_trimmed.is_empty() {
        return None;
    }

    // input_modalities: exact "text"/"image" strings only (no trim).
    let input_modalities: Vec<Value> = match get_prop(item, "input_modalities") {
        Some(Value::Array(items)) => items
            .iter()
            .filter(|v| matches!(v, Value::String(s) if s == "text" || s == "image"))
            .cloned()
            .collect(),
        _ => Vec::new(),
    };

    // `item.limits && typeof item.limits === "object"` — else `{}`.
    let limits_empty = Value::Null;
    let limits: &Value = match get_prop(item, "limits") {
        Some(l) if js_truthy(l) && matches!(l, Value::Object(_)) => l,
        _ => &limits_empty,
    };

    let context_length = coerce_number_chain(&[
        get_prop(limits, "context_window"),
        get_prop(item, "contextLength"),
        get_prop(item, "context_length"),
    ]);
    let max_output_tokens = coerce_number_chain(&[
        get_prop(limits, "max_output_tokens"),
        get_prop(item, "maxOutputTokens"),
        get_prop(item, "max_output_tokens"),
    ]);

    let upstream_provider = match get_prop(item, "provider") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    let reasoning = matches!(get_prop(item, "reasoning"), Some(Value::Bool(true)));
    let has_image = input_modalities
        .iter()
        .any(|m| matches!(m, Value::String(s) if s == "image"));
    let kind = if has_image { "imageToText" } else { "llm" };

    // name: `String(item.display_name || item.displayName || item.name ||
    //   id).trim()` — `||` chain, `id` fallback is the UNtrimmed id string.
    let name_source = match first_truthy(item, &["display_name", "displayName", "name"]) {
        Some(v) => js_to_string(v),
        None => id_str.clone(),
    };
    let name_trimmed = js_trim(&name_source).to_string();

    // `{...item}` own enumerable props in JS order, then normalized fields.
    let mut out = Map::new();
    if let Value::Object(o) = item {
        for (k, v) in ordered_entries(o) {
            out.insert(k.clone(), v.clone());
        }
    }
    out.insert("id".into(), Value::String(id_trimmed));
    out.insert("name".into(), Value::String(name_trimmed));
    out.insert("provider".into(), Value::String(upstream_provider.clone()));
    out.insert(
        "upstreamProvider".into(),
        Value::String(upstream_provider.clone()),
    );
    out.insert("reasoning".into(), Value::Bool(reasoning));
    out.insert("inputModalities".into(), Value::Array(input_modalities));
    out.insert("kind".into(), json!(kind));
    out.insert("type".into(), json!(kind));

    let mut caps = Map::new();
    caps.insert("vision".into(), Value::Bool(has_image));
    caps.insert("reasoning".into(), Value::Bool(reasoning));
    if let Some(cl) = context_length {
        caps.insert("contextWindow".into(), js_num(cl));
    }
    if let Some(mo) = max_output_tokens {
        caps.insert("maxOutput".into(), js_num(mo));
    }
    if !upstream_provider.is_empty() {
        caps.insert(
            "upstreamProvider".into(),
            Value::String(upstream_provider.clone()),
        );
    }
    out.insert("capabilities".into(), Value::Object(caps));
    if let Some(cl) = context_length {
        out.insert("contextLength".into(), js_num(cl));
    }
    if let Some(mo) = max_output_tokens {
        out.insert("maxOutputTokens".into(), js_num(mo));
    }
    if upstream_provider == "anthropic" {
        let mut compat = Map::new();
        compat.insert("supportsReasoningEffort".into(), Value::Bool(false));
        compat.insert("cacheControlFormat".into(), json!("anthropic"));
        out.insert("compat".into(), Value::Object(compat));
    }
    Some(Value::Object(out))
}

// ---- ported engine section ----

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

/// JS `typeof` for the marker-carrying wire values this module inspects.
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

/// JS truthiness for wire values (marker-aware).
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

const JS_WS_UNITS: &[u16] = &[
    0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
    0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff,
];

/// `String.prototype.trim` on UTF-16 units.
/// UTF-16-unit equality against an ASCII literal.
fn units_is(u: &[u16], s: &str) -> bool {
    u.len() == s.len() && u.iter().copied().eq(s.encode_utf16())
}

fn trim_units(units: &[u16]) -> &[u16] {
    let is_ws = |u: &u16| JS_WS_UNITS.contains(u);
    let start = units.iter().position(|u| !is_ws(u)).unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|u| !is_ws(u))
        .map(|i| i + 1)
        .unwrap_or(start);
    &units[start..end.max(start)]
}

/// `obj[key]` — V8 null/undefined read errors; primitives box to undefined.
fn get_prop_value<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    if v.is_null() {
        return Err(format!(
            "TypeError: Cannot read properties of null (reading '{key}')"
        ));
    }
    if is_undef(v) {
        return Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{key}')"
        ));
    }
    Ok(match v {
        Value::Object(o) => {
            // Marker objects stand in for JS primitives/classes: their own
            // props are what JS sees ($utf16 string has no named props, a Map
            // has none either — all miss).
            o.get(key)
        }
        _ => None,
    })
}

/// First truthy of `obj[k1] || obj[k2] || …`.
fn first_truthy_value<'a>(v: &'a Value, keys: &[&str]) -> Result<Option<&'a Value>, String> {
    for k in keys {
        if let Some(p) = get_prop_value(v, k)?
            && js_truthy_value(p)
        {
            return Ok(Some(p));
        }
    }
    Ok(None)
}

// ---- String()/Number() coercions -------------------------------------------

/// `String(v)` — enough fidelity for model metadata fields.
fn js_to_string_value(v: &Value) -> String {
    match js_typeof(v) {
        "undefined" => "undefined".into(),
        "object" => {
            if v.is_null() {
                "null".into()
            } else if let Some(units) = js_values::js::string_units(v) {
                String::from_utf16_lossy(&units)
            } else if marker(v, "$date").is_some() {
                "Invalid Date".into()
            } else if marker(v, "$map").is_some() {
                "[object Map]".into()
            } else if marker(v, "$set").is_some() {
                "[object Set]".into()
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .unwrap_or_default()
                    .to_string()
            } else if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
                // Uint8Array/Buffer toString → comma-joined bytes.
                let bytes = marker(v, "$bytes")
                    .or_else(|| marker(v, "$buffer"))
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                bytes
                    .iter()
                    .map(|b| {
                        js_values::js::as_number(b)
                            .map(|n| js_to_uint8(n).to_string())
                            .unwrap_or_default()
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            } else {
                match v {
                    Value::Array(items) => items
                        .iter()
                        .map(|x| {
                            if is_undef(x) || x.is_null() {
                                String::new()
                            } else {
                                js_to_string_value(x)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(","),
                    Value::Object(_) => "[object Object]".into(),
                    _ => unreachable!(),
                }
            }
        }
        "number" => {
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
        }
        "boolean" => matches!(v, Value::Bool(true)).to_string(),
        "string" => String::from_utf16_lossy(&js_values::js::string_units(v).unwrap_or_default()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .to_string(),
        _ => unreachable!(),
    }
}

fn js_to_uint8(n: f64) -> u8 {
    if !n.is_finite() {
        return 0;
    }
    n.trunc().rem_euclid(256.0) as u8
}

/// `ToNumber` for the JSON-representable subset.
fn js_to_number_value(v: &Value) -> f64 {
    match js_typeof(v) {
        "undefined" => f64::NAN,
        "object" => {
            if v.is_null() {
                0.0
            } else if let Some(n) = js_values::js::as_number(v) {
                n
            } else if let Some(units) = js_values::js::string_units(v) {
                js_str_to_number_value(&String::from_utf16_lossy(&units))
            } else {
                // ToNumber(object) → ToPrimitive → toString. Arrays join with
                // ',' (null/undefined → ""); plain objects → "[object Object]".
                js_str_to_number_value(&js_to_string_value(v))
            }
        }
        "number" => js_values::js::as_number(v).unwrap_or(f64::NAN),
        "boolean" => {
            if matches!(v, Value::Bool(true)) {
                1.0
            } else {
                0.0
            }
        }
        "string" => js_str_to_number_value(&String::from_utf16_lossy(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        "bigint" => f64::NAN, // Number(bigint) actually works in JS! see below
        _ => f64::NAN,
    }
}

/// `Number(v)` — JS allows Number(bigint); wire bigints parse like numbers.
fn js_number_coerce(v: &Value) -> f64 {
    if let Some(s) = marker(v, "$bigint").and_then(|b| b.as_str()) {
        return s.parse::<f64>().unwrap_or(f64::NAN);
    }
    js_to_number_value(v)
}

/// JS `ToNumber(string)`: whole trimmed string must be a valid literal.
fn js_str_to_number_value(s: &str) -> f64 {
    let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if t.is_empty() {
        return 0.0;
    }
    let (neg, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let body = if rest.eq_ignore_ascii_case("infinity") {
        f64::INFINITY
    } else if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            u64::from_str_radix(hex, 16)
                .map(|v| v as f64)
                .unwrap_or(f64::NAN)
        } else {
            f64::NAN
        }
    } else if is_js_decimal_literal_value(rest) {
        rest.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    };
    if body.is_nan() {
        f64::NAN
    } else if neg {
        -body
    } else {
        body
    }
}

fn is_js_decimal_literal_value(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut int_digits = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        int_digits += 1;
    }
    let mut frac_digits = 0;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            frac_digits += 1;
        }
    }
    if int_digits == 0 && frac_digits == 0 {
        return false;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }
    i == bytes.len()
}

// ---- exports ----------------------------------------------------------------

const KIMCHI_API_ENGINE: &str = "https://llm.kimchi.dev";

/// `normalizeKimchiEndpoint` + `buildKimchiModelsUrl` — operates on UTF-16
/// units so lone surrogates survive exactly (JS strings are UTF-16).
pub fn build_kimchi_models_url_value(endpoint: Value) -> Result<Value, String> {
    // `typeof endpoint === "string" ? endpoint.trim() : ""`
    let mut units: Vec<u16> = match js_typeof(&endpoint) {
        "string" => js_values::js::string_units(&endpoint).unwrap_or_default(),
        _ => Vec::new(),
    };
    // .trim() then `(raw || KIMCHI_API_ENGINE)` — empty → default.
    units = trim_units(&units).to_vec();
    if units.is_empty() {
        units = KIMCHI_API_ENGINE.encode_utf16().collect();
    }
    // .replace(/\/+$/, "") — strip trailing '/' units.
    while units.last() == Some(&0x2f) {
        units.pop();
    }
    let mut out = units;
    out.extend("/v1/models/metadata?include_in_cli=true".encode_utf16());
    Ok(js_values::js::utf16_string(&out))
}

/// `normalizeKimchiModel(item)`.
pub fn normalize_kimchi_model_value(item: Value) -> Result<Value, String> {
    // `!item || typeof item !== "object"` → null. Marker-aware typeof.
    if js_typeof(&item) != "object" || item.is_null() {
        return Ok(Value::Null);
    }
    // `item.slug || item.id || item.model || item.name`
    let id_val = first_truthy_value(&item, &["slug", "id", "model", "name"])?;
    let id_units = match id_val {
        Some(v) if js_values::js::string_units(v).is_some() => {
            js_values::js::string_units(v).unwrap()
        }
        _ => return Ok(Value::Null), // falsy chain or non-string id
    };
    let id_trimmed = trim_units(&id_units);
    if id_trimmed.is_empty() {
        return Ok(Value::Null);
    }

    // input_modalities: filter to exact "text"/"image" strings.
    let input_modalities: Vec<Value> = match get_prop_value(&item, "input_modalities")? {
        Some(Value::Array(items)) => items
            .iter()
            .filter(|v| {
                js_values::js::string_units(v)
                    .is_some_and(|u| units_is(&u, "text") || units_is(&u, "image"))
            })
            .map(|v| {
                let u = js_values::js::string_units(v).unwrap();
                js_values::js::utf16_string(&u)
            })
            .collect(),
        _ => Vec::new(),
    };

    // `item.limits && typeof item.limits === "object"` — non-object/absent
    // limits behave like `{}` (every prop read misses).
    let limits_null = Value::Null;
    let limits: &Value = match get_prop_value(&item, "limits")? {
        Some(l) if js_truthy_value(l) && js_typeof(l) == "object" => l,
        _ => &limits_null,
    };

    // `Number(limits.context_window || item.contextLength || item.context_length) || undefined`
    let context_length = coerce_number_chain_value(&[
        get_prop_value(limits, "context_window").ok().flatten(),
        get_prop_value(&item, "contextLength").ok().flatten(),
        get_prop_value(&item, "context_length").ok().flatten(),
    ]);
    let max_output_tokens = coerce_number_chain_value(&[
        get_prop_value(limits, "max_output_tokens").ok().flatten(),
        get_prop_value(&item, "maxOutputTokens").ok().flatten(),
        get_prop_value(&item, "max_output_tokens").ok().flatten(),
    ]);

    let upstream_provider_units = match get_prop_value(&item, "provider")? {
        Some(p) if js_values::js::string_units(p).is_some() => {
            js_values::js::string_units(p).unwrap()
        }
        _ => Vec::new(),
    };
    let upstream_provider = String::from_utf16_lossy(&upstream_provider_units);
    let reasoning = matches!(get_prop_value(&item, "reasoning")?, Some(Value::Bool(true)));
    let has_image = input_modalities
        .iter()
        .any(|m| js_values::js::string_units(m).is_some_and(|u| units_is(&u, "image")));
    let kind = if has_image { "imageToText" } else { "llm" };

    // name: `String(item.display_name || item.displayName || item.name || id).trim()`
    // — the `|| id` fallback uses the UNtrimmed id string.
    let name_source = match first_truthy_value(&item, &["display_name", "displayName", "name"])? {
        Some(v) => js_string_value(v),
        None => id_units.clone(),
    };
    let name_trimmed = trim_units(&name_source);

    // `{...item, id, name, provider, upstreamProvider, reasoning,
    //   inputModalities, kind, type, capabilities, [contextLength],
    //   [maxOutputTokens]}` then optional `compat`.
    let mut out = spread_item(&item)?;
    js_set(&mut out, "id", js_values::js::utf16_string(id_trimmed));
    js_set(&mut out, "name", js_values::js::utf16_string(name_trimmed));
    js_set(
        &mut out,
        "provider",
        js_values::js::utf16_string(&upstream_provider_units),
    );
    js_set(
        &mut out,
        "upstreamProvider",
        js_values::js::utf16_string(&upstream_provider_units),
    );
    js_set(&mut out, "reasoning", Value::Bool(reasoning));
    js_set(
        &mut out,
        "inputModalities",
        Value::Array(input_modalities.clone()),
    );
    js_set(&mut out, "kind", json!(kind));
    js_set(&mut out, "type", json!(kind));

    let mut caps = Map::new();
    caps.insert("vision".into(), Value::Bool(has_image));
    caps.insert("reasoning".into(), Value::Bool(reasoning));
    if let Some(cl) = context_length {
        caps.insert("contextWindow".into(), js_values::js::number(cl));
    }
    if let Some(mo) = max_output_tokens {
        caps.insert("maxOutput".into(), js_values::js::number(mo));
    }
    if !upstream_provider_units.is_empty() {
        caps.insert(
            "upstreamProvider".into(),
            js_values::js::utf16_string(&upstream_provider_units),
        );
    }
    js_set(&mut out, "capabilities", Value::Object(caps));
    if let Some(cl) = context_length {
        js_set(&mut out, "contextLength", js_values::js::number(cl));
    }
    if let Some(mo) = max_output_tokens {
        js_set(&mut out, "maxOutputTokens", js_values::js::number(mo));
    }
    if upstream_provider == "anthropic" {
        let mut compat = Map::new();
        compat.insert("supportsReasoningEffort".into(), Value::Bool(false));
        compat.insert("cacheControlFormat".into(), json!("anthropic"));
        js_set(&mut out, "compat", Value::Object(compat));
    }
    Ok(Value::Object(out))
}

/// `Number(limits.a || item.b || item.c) || undefined` — first JS-truthy
/// candidate, `Number()` coerced; falsy numeric result → undefined.
fn coerce_number_chain_value(candidates: &[Option<&Value>]) -> Option<f64> {
    let v = candidates.iter().flatten().find(|v| js_truthy_value(v))?;
    let n = js_number_coerce(v);
    (n != 0.0 && !n.is_nan()).then_some(n)
}

/// `String(v)` as UTF-16 units (keeps lone surrogates exact).
fn js_string_value(v: &Value) -> Vec<u16> {
    match js_typeof(v) {
        "string" => js_values::js::string_units(v).unwrap_or_default(),
        "number" => {
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
                .encode_utf16()
                .collect()
        }
        "boolean" => {
            if matches!(v, Value::Bool(true)) {
                vec![b't' as u16, b'r' as u16, b'u' as u16, b'e' as u16]
            } else {
                vec![
                    b'f' as u16,
                    b'a' as u16,
                    b'l' as u16,
                    b's' as u16,
                    b'e' as u16,
                ]
            }
        }
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .encode_utf16()
            .collect(),
        "undefined" => "undefined".encode_utf16().collect(),
        _ => {
            // null / object / array → String() text, then units.
            js_to_string_value(v).encode_utf16().collect()
        }
    }
}

/// `{...item}` own enumerable props (plain objects only reach here —
/// non-objects returned null earlier; arrays/markers have no named props
/// that survive the id chain, but handle them faithfully anyway).
fn spread_item(item: &Value) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    match item {
        Value::Object(o) if !is_marker_keyed(o) => {
            for (k, v) in o {
                out.insert(k.clone(), v.clone());
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                out.insert(i.to_string(), v.clone());
            }
        }
        Value::Object(_) => {
            // $bytes/$buffer → Uint8Array/Buffer index props.
            for key in ["$bytes", "$buffer"] {
                if let Some(arr) = marker(item, key).and_then(|m| m.as_array()) {
                    for (i, v) in arr.iter().enumerate() {
                        out.insert(i.to_string(), v.clone());
                    }
                }
            }
        }
        _ => {}
    }
    Ok(out)
}

fn is_marker_keyed(o: &Map<String, Value>) -> bool {
    o.len() == 1
        && o.keys().next().is_some_and(|k| {
            matches!(
                k.as_str(),
                "$undefined"
                    | "$utf16"
                    | "$num"
                    | "$bigint"
                    | "$date"
                    | "$bytes"
                    | "$buffer"
                    | "$map"
                    | "$set"
                    | "$aliasproto"
            )
        })
}

/// `obj[key] = value` preserving JS insertion order (overwrite in place).
fn js_set(out: &mut Map<String, Value>, key: &str, value: Value) {
    out.insert(key.to_string(), value);
}
