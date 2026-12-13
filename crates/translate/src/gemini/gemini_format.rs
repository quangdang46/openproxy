#![forbid(unsafe_code)]

//! Gemini format helpers (OpenAI content → parts, text extraction, JSON parsing, Antigravity schema cleaning, function-response sanitizing, contents normalization).

use serde_json::{Map, Value, json};

// ---------------------------------------------------------------------------
// JS semantics helpers
// ---------------------------------------------------------------------------

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

/// JS truthiness, interpreting recorder markers as the values they stand for.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true,
        Value::Object(o) => {
            if o.len() == 1 {
                if o.contains_key("$undefined") {
                    return false;
                }
                if let Some(x) = o.get("$num").and_then(Value::as_str) {
                    return !matches!(x, "NaN" | "-0");
                }
                if let Some(b) = o.get("$bigint").and_then(Value::as_str) {
                    return b != "0";
                }
                if let Some(u) = o.get("$utf16").and_then(Value::as_array) {
                    return !u.is_empty();
                }
            }
            true
        }
    }
}

/// The marker key of a single-key marker object, if it is one.
fn marker_key(o: &Map<String, Value>) -> Option<&'static str> {
    if o.len() != 1 {
        return None;
    }
    [
        "$undefined",
        "$num",
        "$bigint",
        "$utf16",
        "$map",
        "$set",
        "$date",
        "$bytes",
        "$buffer",
        "$function",
        "$regexp",
        "$error",
        "$cycle",
        "$symbol",
    ]
    .into_iter()
    .find(|k| o.contains_key(*k))
}

/// `typeof v === "string"` after marker revival.
fn js_is_string(v: &Value) -> bool {
    matches!(v, Value::String(_)) || js_values::js::string_units(v).is_some()
}

/// The JS string of a string-like `Value` (plain or `$utf16`), lossy on lone
/// surrogates.
fn js_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        _ => js_values::js::string_units(v).map(|u| String::from_utf16_lossy(&u)),
    }
}

/// `typeof v === "object"` after marker revival: plain objects, arrays, Dates,
/// Maps, Sets, typed arrays, regexps, errors. Marker primitives are excluded.
fn js_is_object(v: &Value) -> bool {
    match v {
        Value::Object(o) => !matches!(
            marker_key(o),
            Some(
                "$undefined"
                    | "$num"
                    | "$bigint"
                    | "$utf16"
                    | "$function"
                    | "$regexp"
                    | "$error"
                    | "$cycle"
                    | "$symbol"
            )
        ),
        Value::Array(_) => true,
        _ => false,
    }
}

/// `obj.key` for the shapes that reach the port: objects return their prop,
/// everything else misses (JS `undefined`). Arrays have no named props here.
fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object()?.get(key)
}

/// `a?.b` — `None` when `a` is null/undefined or `b` is absent.
fn opt_get<'a>(a: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    let a = a?;
    if a.is_null() || is_undef(a) {
        return None;
    }
    get(a, key)
}

/// `a?.b?.startsWith(prefix)` — `Ok(Some(bool))` when the chain resolves to a
/// string, `Ok(None)` when it short-circuits to undefined, `Err` when
/// `startsWith` is missing on a non-nullish value (JS TypeError naming the
/// full optional-chain expression).
fn opt_starts_with(
    container: Option<&Value>,
    key: &str,
    prefix: &str,
    expr: &str,
) -> Result<Option<bool>, String> {
    let Some(v) = opt_get(container, key) else {
        return Ok(None);
    };
    if v.is_null() || is_undef(v) {
        return Ok(None);
    }
    match js_string(v) {
        Some(s) => Ok(Some(s.starts_with(prefix))),
        None => Err(format!("TypeError: {expr} is not a function")),
    }
}

/// Parse a `data:` URL the way the JS slices it: UTF-16 code-unit indices.
/// Returns `(mimeType, data)` as JS string Values; `None` when there is no comma.
fn parse_data_url(url: &Value) -> Option<(Value, Value)> {
    let units = js_values::js::string_units(url)?;
    let comma = units.iter().position(|&u| u == b',' as u16)?;
    let head: Vec<u16> = units[..comma].to_vec();
    // `url.substring(5, commaIndex)` — skip "data:" (5 units).
    let mime_part: Vec<u16> = head.iter().skip(5).copied().collect();
    // `.split(";")[0]`
    let mime_units: Vec<u16> = mime_part
        .split(|&u| u == b';' as u16)
        .next()
        .unwrap_or(&[])
        .to_vec();
    let data_units: Vec<u16> = units[comma + 1..].to_vec();
    Some((
        js_values::js::utf16_string(&mime_units),
        js_values::js::utf16_string(&data_units),
    ))
}

/// `remoteImageMimeType(url)` — gemini.js:55. `new URL` failures fall back to
/// `DEFAULT_IMAGE_MIME` ("image/png").
fn remote_image_mime_type(url: &Value) -> Value {
    let default = || Value::String("image/png".to_string());
    let Some(s) = js_string(url) else {
        return default();
    };
    let Ok(parsed) = url::Url::parse(&s) else {
        return default();
    };
    let path = parsed.path().to_lowercase();
    let mime = if path.ends_with(".jpg") || path.ends_with(".jpeg") {
        "image/jpeg"
    } else if path.ends_with(".webp") {
        "image/webp"
    } else if path.ends_with(".gif") {
        "image/gif"
    } else if path.ends_with(".bmp") {
        "image/bmp"
    } else {
        return default();
    };
    Value::String(mime.to_string())
}

/// JS `String(v)` / template-literal coercion, best effort on markers.
fn js_to_string(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if x.is_null() || is_undef(x) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(x) = o.get("$num").and_then(Value::as_str) {
                    return match x {
                        "NaN" => "NaN".to_string(),
                        "Infinity" => "Infinity".to_string(),
                        "-Infinity" => "-Infinity".to_string(),
                        "-0" => "0".to_string(),
                        _ => x.to_string(),
                    };
                }
                if let Some(b) = o.get("$bigint").and_then(Value::as_str) {
                    return b.to_string();
                }
                if let Some(u) = o.get("$utf16").and_then(Value::as_array) {
                    let units: Vec<u16> = u
                        .iter()
                        .filter_map(|n| n.as_u64().and_then(|n| u16::try_from(n).ok()))
                        .collect();
                    return String::from_utf16_lossy(&units);
                }
            }
            "[object Object]".to_string()
        }
    }
}

/// `Object.keys(v).length` after marker revival.
fn js_key_count(v: &Value) -> usize {
    match v {
        Value::String(s) => s.encode_utf16().count(),
        Value::Array(a) => a.len(),
        Value::Object(o) => match marker_key(o) {
            Some("$utf16") => o
                .get("$utf16")
                .and_then(Value::as_array)
                .map_or(0, |a| a.len()),
            Some(k @ ("$bytes" | "$buffer")) => {
                o.get(k).and_then(Value::as_array).map_or(0, |a| a.len())
            }
            Some(_) => 0,
            None => o.len(),
        },
        _ => 0,
    }
}

/// Whether `k` is a JS array index — sorts numerically before other string keys.
fn array_index(k: &str) -> Option<u32> {
    if k.is_empty() || k.len() > 10 || (k.len() > 1 && k.starts_with('0')) {
        return None;
    }
    if !k.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = k.parse().ok()?;
    (n < u32::MAX as u64).then_some(n as u32)
}

/// Rebuild an object with JS `Object.keys` order, recursively.
fn canonicalize(v: &mut Value) {
    match v {
        Value::Array(items) => {
            for x in items.iter_mut() {
                canonicalize(x);
            }
        }
        Value::Object(o) => {
            for x in o.values_mut() {
                canonicalize(x);
            }
            let mut indexed: Vec<(u32, String, Value)> = Vec::new();
            let mut rest: Vec<(String, Value)> = Vec::new();
            for (k, x) in std::mem::take(o) {
                match array_index(&k) {
                    Some(i) => indexed.push((i, k, x)),
                    None => rest.push((k, x)),
                }
            }
            indexed.sort_by_key(|(i, _, _)| *i);
            for (_, k, x) in indexed {
                o.insert(k, x);
            }
            for (k, x) in rest {
                o.insert(k, x);
            }
        }
        _ => {}
    }
}

/// `String.prototype.trim` whitespace (Unicode White_Space + U+FEFF).
fn is_js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// JSON number literal check — the only input `JSON.parse` accepts that serde rejects.
fn is_json_number_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && b[i] == b'-' {
        i += 1;
    }
    if i >= b.len() {
        return false;
    }
    if b[i] == b'0' {
        i += 1;
    } else if b[i].is_ascii_digit() {
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    } else {
        return false;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let st = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == st {
            return false;
        }
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let st = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == st {
            return false;
        }
    }
    i == b.len()
}

// ---------------------------------------------------------------------------
// Object model helpers
// ---------------------------------------------------------------------------

/// `{ ...source }` own-enumerable string-keyed props: objects copy all, arrays
/// become index props, strings become per-unit props; other primitives none.
fn spread_props(source: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    match source {
        Value::Object(o) => {
            for (k, v) in o {
                out.insert(k.clone(), v.clone());
            }
        }
        Value::Array(a) => {
            for (i, v) in a.iter().enumerate() {
                out.insert(i.to_string(), v.clone());
            }
        }
        Value::String(s) => {
            for (i, u) in s.encode_utf16().enumerate() {
                out.insert(i.to_string(), js_values::js::utf16_string(&[u]));
            }
        }
        _ => {}
    }
    out
}

/// `Object.assign(target_map, source)`.
fn object_assign(target: &mut Map<String, Value>, source: &Value) {
    for (k, v) in spread_props(source) {
        target.insert(k, v);
    }
}

/// `[...iterable]` for the shapes that reach the schema code.
fn spread_iterable(v: &Value) -> Result<Vec<Value>, String> {
    match v {
        Value::Array(a) => Ok(a.clone()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        _ => {
            if let Some(u) = js_string(v) {
                return Ok(u.chars().map(|c| Value::String(c.to_string())).collect());
            }
            Err("TypeError: (intermediate value) is not iterable".to_string())
        }
    }
}

/// Strict equality `===` on the primitive JSON values (markers compare as
/// their underlying primitives where representable). Objects/arrays are never
/// `===` — two distinct objects are unequal even when structurally identical.
fn js_strict_eq(a: &Value, b: &Value) -> bool {
    if js_is_string(a) && js_is_string(b) {
        return js_string(a) == js_string(b);
    }
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => {
            match (x.as_f64(), y.as_f64()) {
                (Some(p), Some(q)) => p == q, // NaN !== NaN, -0 === 0
                _ => x == y,
            }
        }
        (Value::String(x), Value::String(y)) => x == y,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// gemini.js private helpers
// ---------------------------------------------------------------------------

/// `removeUnsupportedKeywords` — gemini.js:159.
fn remove_unsupported_keywords(v: &mut Value, keywords: &[&str]) -> Result<(), String> {
    match v {
        Value::Array(items) => {
            for item in items.iter_mut() {
                remove_unsupported_keywords(item, keywords)?;
            }
        }
        Value::Object(o) => {
            let keys: Vec<String> = o.keys().cloned().collect();
            for key in keys {
                if keywords.contains(&key.as_str()) || key.starts_with("x-") {
                    o.shift_remove(&key);
                    continue;
                }
                let recurse = o
                    .get(&key)
                    .is_some_and(|val| js_truthy(val) && js_is_object(val));
                if recurse && let Some(val) = o.get_mut(&key) {
                    remove_unsupported_keywords(val, keywords)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// `convertConstToEnum` — gemini.js:183.
fn convert_const_to_enum(v: &mut Value) -> Result<(), String> {
    if !js_truthy(v) || !js_is_object(v) {
        return Ok(());
    }
    match v {
        Value::Object(o) => {
            let has_const = o.get("const").is_some_and(|c| !is_undef(c));
            let enum_falsy = o.get("enum").is_none_or(|e| !js_truthy(e));
            if has_const && enum_falsy {
                let c = o.get("const").cloned().unwrap_or(Value::Null);
                o.insert("enum".to_string(), Value::Array(vec![c]));
                o.shift_remove("const");
            }
            for val in o.values_mut() {
                if js_truthy(val) && js_is_object(val) {
                    convert_const_to_enum(val)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                convert_const_to_enum(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `convertEnumValuesToStrings` — gemini.js:199.
fn convert_enum_values_to_strings(v: &mut Value) -> Result<(), String> {
    if !js_truthy(v) || !js_is_object(v) {
        return Ok(());
    }
    match v {
        Value::Object(o) => {
            let enum_is_array = matches!(o.get("enum"), Some(Value::Array(_)));
            if enum_is_array && o.get("enum").is_some_and(js_truthy) {
                if let Some(Value::Array(items)) = o.get_mut("enum") {
                    for item in items.iter_mut() {
                        *item = Value::String(js_to_string(item));
                    }
                }
                if o.get("type").is_none_or(|t| !js_truthy(t)) {
                    o.insert("type".to_string(), Value::String("string".to_string()));
                }
            }
            for val in o.values_mut() {
                if js_truthy(val) && js_is_object(val) {
                    convert_enum_values_to_strings(val)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                convert_enum_values_to_strings(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `mergeAllOf` — gemini.js:218.
fn merge_all_of(v: &mut Value) -> Result<(), String> {
    if !js_truthy(v) || !js_is_object(v) {
        return Ok(());
    }
    match v {
        Value::Object(o) => {
            let has_all_of = o
                .get("allOf")
                .is_some_and(|a| js_truthy(a) && matches!(a, Value::Array(_)));
            if has_all_of {
                let all_of = o.get("allOf").cloned().unwrap_or(Value::Null);
                let mut merged_props: Option<Map<String, Value>> = None;
                let mut merged_req: Vec<Value> = Vec::new();
                if let Value::Array(items) = &all_of {
                    for item in items {
                        if item.is_null() || is_undef(item) {
                            // `item.properties` on null/undefined throws.
                            return Err(format!(
                                "TypeError: Cannot read properties of {} (reading 'properties')",
                                if item.is_null() { "null" } else { "undefined" }
                            ));
                        }
                        if let Some(props) = get(item, "properties")
                            && js_truthy(props)
                        {
                            object_assign(merged_props.get_or_insert_with(Map::new), props);
                        }
                        if let Some(Value::Array(reqs)) = get(item, "required") {
                            // `item.required && Array.isArray(item.required)` —
                            // arrays are always truthy, so the array check is
                            // the whole condition.
                            for r in reqs {
                                if !merged_req.iter().any(|x| js_strict_eq(x, r)) {
                                    merged_req.push(r.clone());
                                }
                            }
                        }
                    }
                }
                o.shift_remove("allOf");
                if let Some(mp) = merged_props {
                    // `obj.properties = { ...obj.properties, ...merged.properties }`
                    let old = o.remove("properties").unwrap_or(Value::Null);
                    let mut props = spread_props(&old);
                    for (k, x) in mp {
                        props.insert(k, x);
                    }
                    o.insert("properties".to_string(), Value::Object(props));
                }
                if !merged_req.is_empty() {
                    // `obj.required = [...(obj.required || []), ...merged.required]`
                    let old = o.get("required").cloned().unwrap_or(Value::Null);
                    let base = if js_truthy(&old) {
                        spread_iterable(&old)?
                    } else {
                        Vec::new()
                    };
                    let mut req: Vec<Value> = base;
                    req.extend(merged_req);
                    o.insert("required".to_string(), Value::Array(req));
                }
            }
            for val in o.values_mut() {
                if js_truthy(val) && js_is_object(val) {
                    merge_all_of(val)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                merge_all_of(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `selectBest` — gemini.js:252.
fn select_best(items: &[Value]) -> usize {
    let mut best_idx = 0usize;
    let mut best_score = -1i64;
    for (i, item) in items.iter().enumerate() {
        let mut score = 0i64;
        let type_v = get(item, "type");
        let is_obj_type = type_v.is_some_and(|t| js_string(t).as_deref() == Some("object"));
        let has_props = get(item, "properties").is_some_and(js_truthy);
        let is_arr_type = type_v.is_some_and(|t| js_string(t).as_deref() == Some("array"));
        let has_items = get(item, "items").is_some_and(js_truthy);
        let type_truthy_non_null =
            type_v.is_some_and(|t| js_truthy(t) && js_string(t).as_deref() != Some("null"));
        if is_obj_type || has_props {
            score = 3;
        } else if is_arr_type || has_items {
            score = 2;
        } else if type_truthy_non_null {
            score = 1;
        }
        if score > best_score {
            best_score = score;
            best_idx = i;
        }
    }
    best_idx
}

/// `flattenAnyOfOneOf` — gemini.js:279.
fn flatten_any_of_one_of(v: &mut Value) -> Result<(), String> {
    if !js_truthy(v) || !js_is_object(v) {
        return Ok(());
    }
    match v {
        Value::Object(o) => {
            for key in ["anyOf", "oneOf"] {
                let valid = o
                    .get(key)
                    .is_some_and(|a| js_truthy(a) && matches!(a, Value::Array(_)));
                if !valid {
                    continue;
                }
                let arr = o.get(key).cloned().unwrap_or(Value::Null);
                let Value::Array(items) = arr else { continue };
                if items.is_empty() {
                    continue;
                }
                let non_null: Vec<Value> = items
                    .into_iter()
                    .filter(|s| {
                        js_truthy(s)
                            && get(s, "type").and_then(js_string).as_deref() != Some("null")
                    })
                    .collect();
                if non_null.is_empty() {
                    continue;
                }
                let best = select_best(&non_null);
                let selected = non_null[best].clone();
                o.shift_remove(key);
                // `Object.assign(obj, selected)`
                object_assign(o, &selected);
            }
            for val in o.values_mut() {
                if js_truthy(val) && js_is_object(val) {
                    flatten_any_of_one_of(val)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                flatten_any_of_one_of(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `flattenTypeArrays` — gemini.js:310.
fn flatten_type_arrays(v: &mut Value) -> Result<(), String> {
    if !js_truthy(v) || !js_is_object(v) {
        return Ok(());
    }
    match v {
        Value::Object(o) => {
            let type_is_array = matches!(o.get("type"), Some(Value::Array(_)));
            if type_is_array
                && o.get("type").is_some_and(js_truthy)
                && let Some(Value::Array(types)) = o.get("type").cloned()
            {
                let non_null: Vec<Value> = types
                    .into_iter()
                    .filter(|t| js_string(t).as_deref() != Some("null"))
                    .collect();
                let chosen: Value = if non_null.is_empty() {
                    Value::String("string".to_string())
                } else if non_null.len() == 1 {
                    // `obj.type = nonNullTypes[0]` — the raw element.
                    non_null[0].clone()
                } else {
                    let has_props = o.get("properties").is_some_and(js_truthy);
                    let includes = |name: &str| {
                        non_null
                            .iter()
                            .any(|t| js_string(t).as_deref() == Some(name))
                    };
                    let items_ok = match o.get("items") {
                        Some(items) if js_truthy(items) && js_is_object(items) => {
                            js_key_count(items) > 0 && get(items, "type").is_some_and(js_truthy)
                        }
                        _ => false,
                    };
                    if has_props && includes("object") {
                        Value::String("object".to_string())
                    } else if items_ok && includes("array") {
                        Value::String("array".to_string())
                    } else if includes("string") {
                        Value::String("string".to_string())
                    } else if includes("number") {
                        Value::String("number".to_string())
                    } else if includes("integer") {
                        Value::String("integer".to_string())
                    } else if includes("boolean") {
                        Value::String("boolean".to_string())
                    } else {
                        non_null[0].clone()
                    }
                };
                o.insert("type".to_string(), chosen);
            }
            for val in o.values_mut() {
                if js_truthy(val) && js_is_object(val) {
                    flatten_type_arrays(val)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                flatten_type_arrays(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `obj.type === name` after marker revival.
fn type_is(o: &Map<String, Value>, name: &str) -> bool {
    o.get("type").and_then(js_string).as_deref() == Some(name)
}

/// `ensureObjectType` — gemini.js:347.
fn ensure_object_type(v: &mut Value) -> Result<(), String> {
    if !js_truthy(v) || !js_is_object(v) {
        return Ok(());
    }
    match v {
        Value::Object(o) => {
            let has_props = o.get("properties").is_some_and(js_truthy);
            let no_type = o.get("type").is_none_or(|t| !js_truthy(t));
            if has_props && no_type {
                o.insert("type".to_string(), Value::String("object".to_string()));
            }
            let keys: Vec<String> = o.keys().cloned().collect();
            for key in keys {
                let Some(val) = o.get(&key).cloned() else {
                    continue;
                };
                if !js_truthy(&val) || !js_is_object(&val) {
                    continue;
                }
                if key == "properties" && !matches!(val, Value::Array(_)) {
                    // `for (const sub of Object.values(v)) ensureObjectType(sub)`
                    // — recurse into each property schema, NOT the map itself
                    // (the map is not a schema node).
                    if let Some(Value::Object(props)) = o.get_mut("properties") {
                        for sub in props.values_mut() {
                            ensure_object_type(sub)?;
                        }
                    }
                    continue;
                }
                if let Some(slot) = o.get_mut(&key) {
                    ensure_object_type(slot)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                ensure_object_type(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `convertPrefixItems` — gemini.js:362.
fn convert_prefix_items(v: &mut Value) -> Result<(), String> {
    if !js_truthy(v) || !js_is_object(v) {
        return Ok(());
    }
    match v {
        Value::Object(o) => {
            let valid = o
                .get("prefixItems")
                .is_some_and(|p| matches!(p, Value::Array(_)));
            if valid
                && let Some(Value::Array(items)) = o.get("prefixItems").cloned()
                && !items.is_empty()
            {
                let variants: Vec<Value> = items
                    .into_iter()
                    .filter(|s| {
                        js_truthy(s)
                            && get(s, "type").and_then(js_string).as_deref() != Some("null")
                    })
                    .collect();
                let no_items = o.get("items").is_none_or(|i| !js_truthy(i));
                if no_items && variants.len() == 1 {
                    o.insert("items".to_string(), variants[0].clone());
                } else if no_items && variants.len() > 1 {
                    o.insert("items".to_string(), json!({ "anyOf": variants }));
                }
                o.shift_remove("prefixItems");
            }
            for val in o.values_mut() {
                if js_truthy(val) && js_is_object(val) {
                    convert_prefix_items(val)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                convert_prefix_items(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Infer `items.type` when missing — shared by `ensureArrayItems` and
/// `enforceTypeConstraints` (gemini.js:388-396 / 418-425).
fn infer_items_type(items: &Value) -> &'static str {
    if get(items, "properties").is_some() {
        "object"
    } else if get(items, "items").is_some() {
        "array"
    } else {
        "string"
    }
}

/// `ensureArrayItems` — gemini.js:383.
fn ensure_array_items(v: &mut Value) -> Result<(), String> {
    if !js_truthy(v) || !js_is_object(v) {
        return Ok(());
    }
    match v {
        Value::Object(o) => {
            if type_is(o, "array") {
                // `!obj.items || typeof obj.items !== "object" ||
                //  Object.keys(obj.items).length === 0` → placeholder.
                let needs_fill = match o.get("items") {
                    Some(items) => {
                        !js_truthy(items) || !js_is_object(items) || js_key_count(items) == 0
                    }
                    None => true,
                };
                if needs_fill {
                    o.insert("items".to_string(), json!({ "type": "string" }));
                } else if let Some(items) = o.get_mut("items") {
                    let no_type = get(items, "type").is_none_or(|t| !js_truthy(t));
                    if no_type {
                        let t = infer_items_type(items);
                        if let Value::Object(im) = items {
                            im.insert("type".to_string(), Value::String(t.to_string()));
                        }
                        // arrays can't hold the expando; JS sets one that
                        // never serializes — observable result unchanged.
                    }
                }
            }
            for val in o.values_mut() {
                if js_truthy(val) && js_is_object(val) {
                    ensure_array_items(val)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                ensure_array_items(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `UNSUPPORTED_SCHEMA_CONSTRAINTS` — gemini.js:8-44 (order irrelevant;
/// `includes` membership only).
const UNSUPPORTED_SCHEMA_CONSTRAINTS: &[&str] = &[
    "minLength",
    "maxLength",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "minItems",
    "maxItems",
    "format",
    "multipleOf",
    "uniqueItems",
    "contains",
    "unevaluatedProperties",
    "unevaluatedItems",
    "contentSchema",
    "prefixItems",
    "additionalItems",
    "default",
    "examples",
    "$schema",
    "$defs",
    "definitions",
    "const",
    "$ref",
    "$comment",
    "deprecated",
    "readOnly",
    "writeOnly",
    "additionalProperties",
    "propertyNames",
    "patternProperties",
    "enumDescriptions",
    "anyOf",
    "oneOf",
    "allOf",
    "not",
    "dependencies",
    "dependentSchemas",
    "dependentRequired",
    "title",
    "optional",
    "~optional",
    "if",
    "then",
    "else",
    "contentMediaType",
    "contentEncoding",
    "cornerRadius",
    "fillColor",
    "fontFamily",
    "fontSize",
    "fontWeight",
    "gap",
    "padding",
    "strokeColor",
    "strokeThickness",
    "textColor",
    "errorMessage",
    "errorMessages",
    "x-errorMessage",
    "x-errorMessages",
    "markdownDescription",
    "x-intellij-html-description",
    "x-taplo-info",
    "x-taplo",
    "doNotSuggest",
    "suggestSortText",
    "minProperties",
    "maxProperties",
];

/// `ToPropertyKey` for the `hasOwnProperty` check — strings stay strings,
/// other primitives stringify.
fn prop_key(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        _ => js_to_string(v),
    }
}

/// `cleanupRequired` — inner fn of `cleanJSONSchemaForAntigravity`, gemini.js:463.
fn cleanup_required(v: &mut Value) -> Result<(), String> {
    if !js_truthy(v) || !js_is_object(v) {
        return Ok(());
    }
    match v {
        Value::Object(o) => {
            let req_is_arr = matches!(o.get("required"), Some(Value::Array(_)));
            // `obj.required && Array.isArray(obj.required) && obj.properties`
            let has_props = o.get("properties").is_some_and(js_truthy);
            if req_is_arr && has_props {
                let reqs = o.get("required").cloned().unwrap_or(Value::Null);
                let props = o.get("properties").cloned().unwrap_or(Value::Null);
                if let Value::Array(reqs) = &reqs {
                    let valid: Vec<Value> = reqs
                        .iter()
                        .filter(|f| {
                            // `hasOwnProperty.call(properties, field)` —
                            // `field` is ToPropertyKey'd.
                            let key = prop_key(f);
                            match &props {
                                Value::Object(p) => p.contains_key(&key),
                                // primitives expose no matching own props for
                                // the field names schemas use (string wrappers
                                // would only match index keys — vanishingly
                                // rare, treated as absent).
                                _ => false,
                            }
                        })
                        .cloned()
                        .collect();
                    if valid.is_empty() {
                        o.shift_remove("required");
                    } else {
                        o.insert("required".to_string(), Value::Array(valid));
                    }
                }
            }
            for val in o.values_mut() {
                if js_truthy(val) && js_is_object(val) {
                    cleanup_required(val)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                cleanup_required(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `addPlaceholders` — inner fn of `cleanJSONSchemaForAntigravity`, gemini.js:488.
fn add_placeholders(v: &mut Value) -> Result<(), String> {
    if !js_truthy(v) || !js_is_object(v) {
        return Ok(());
    }
    match v {
        Value::Object(o) => {
            if o.is_empty() {
                o.insert("type".to_string(), Value::String("object".to_string()));
                o.insert(
                    "properties".to_string(),
                    json!({
                        "reason": {
                            "type": "string",
                            "description": "Brief explanation of why you are calling this tool"
                        }
                    }),
                );
                o.insert("required".to_string(), json!(["reason"]));
                return Ok(());
            }
            if type_is(o, "object") {
                // `!obj.properties || Object.keys(obj.properties).length === 0`
                let props_missing_or_empty = match o.get("properties") {
                    Some(p) if js_truthy(p) => js_key_count(p) == 0,
                    _ => true,
                };
                if props_missing_or_empty {
                    o.insert(
                        "properties".to_string(),
                        json!({
                            "reason": {
                                "type": "string",
                                "description": "Brief explanation of why you are calling this tool"
                            }
                        }),
                    );
                    o.insert("required".to_string(), json!(["reason"]));
                }
            }
            for val in o.values_mut() {
                if js_truthy(val) && js_is_object(val) {
                    add_placeholders(val)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                add_placeholders(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// `enforceTypeConstraints` — gemini.js:404 (post-order: children first).
fn enforce_type_constraints(v: &mut Value) -> Result<(), String> {
    if !js_truthy(v) || !js_is_object(v) {
        return Ok(());
    }
    match v {
        Value::Object(o) => {
            for val in o.values_mut() {
                if js_truthy(val) && js_is_object(val) {
                    enforce_type_constraints(val)?;
                }
            }
            let is_array = type_is(o, "array");
            let is_object = type_is(o, "object");
            if is_array {
                o.shift_remove("properties");
                o.shift_remove("required");
                let needs_fill = match o.get("items") {
                    None => true,
                    Some(items) => {
                        !js_truthy(items) || !js_is_object(items) || js_key_count(items) == 0
                    }
                };
                if needs_fill {
                    o.insert("items".to_string(), json!({ "type": "string" }));
                } else if let Some(items) = o.get_mut("items") {
                    let no_type = get(items, "type").is_none_or(|t| !js_truthy(t));
                    if no_type {
                        let t = infer_items_type(items);
                        if let Value::Object(im) = items {
                            im.insert("type".to_string(), Value::String(t.to_string()));
                        }
                    }
                }
            } else {
                o.shift_remove("items");
            }
            if !is_object {
                o.shift_remove("properties");
                o.shift_remove("required");
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                enforce_type_constraints(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Exported functions
// ---------------------------------------------------------------------------

/// Port of `convertOpenAIContentToParts` (`gemini.js:67`).
pub fn convert_open_ai_content_to_parts_value(
    content: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let mut parts: Vec<Value> = Vec::new();

    if js_is_string(&content) {
        parts.push(json!({ "text": content }));
    } else if let Value::Array(items) = &content {
        for item in items {
            // `item.type` throws on null/undefined items.
            if item.is_null() || is_undef(item) {
                return Err(format!(
                    "TypeError: Cannot read properties of {} (reading 'type')",
                    if item.is_null() { "null" } else { "undefined" }
                ));
            }
            let item_type = get(item, "type").and_then(js_string);
            match item_type.as_deref() {
                Some("text") => {
                    let text = get(item, "text")
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    parts.push(json!({ "text": text }));
                }
                Some("image_url") => {
                    let img = get(item, "image_url");
                    // `item.image_url?.url?.startsWith("data:")`
                    let data_flag =
                        opt_starts_with(img, "url", "data:", "item.image_url?.url?.startsWith")?;
                    if data_flag == Some(true) {
                        let url = opt_get(img, "url").cloned().unwrap_or(Value::Null);
                        if let Some((mime, data)) = parse_data_url(&url) {
                            parts.push(json!({
                                "inlineData": { "mime_type": mime, "data": data }
                            }));
                        }
                    } else {
                        // `item.image_url?.url && (startsWith http:// || https://)`
                        let url_v = opt_get(img, "url");
                        let url_truthy = url_v.is_some_and(js_truthy);
                        if url_truthy {
                            let u = url_v.cloned().unwrap_or(Value::Null);
                            let s = js_string(&u);
                            let is_http = s.as_deref().is_some_and(|x| {
                                x.starts_with("http://") || x.starts_with("https://")
                            });
                            if is_http {
                                parts.push(json!({
                                    "fileData": {
                                        "fileUri": u,
                                        "mimeType": remote_image_mime_type(&u)
                                    }
                                }));
                            }
                        }
                    }
                }
                Some("input_audio") => {
                    let audio = get(item, "input_audio");
                    let data = opt_get(audio, "data");
                    if data.is_some_and(js_truthy) {
                        let format = opt_get(audio, "format");
                        let fmt = match format {
                            Some(f) if js_truthy(f) => js_to_string(f),
                            _ => "wav".to_string(),
                        };
                        let mime = if fmt == "mp3" {
                            "audio/mpeg".to_string()
                        } else {
                            format!("audio/{fmt}")
                        };
                        parts.push(json!({
                            "inlineData": {
                                "mime_type": mime,
                                "data": data.cloned().unwrap_or(Value::Null)
                            }
                        }));
                    }
                }
                Some("audio_url") => {
                    let au = get(item, "audio_url");
                    if opt_starts_with(au, "url", "data:", "item.audio_url?.url?.startsWith")?
                        == Some(true)
                    {
                        let url = opt_get(au, "url").cloned().unwrap_or(Value::Null);
                        if let Some((mime, data)) = parse_data_url(&url) {
                            parts.push(json!({
                                "inlineData": { "mime_type": mime, "data": data }
                            }));
                        }
                    }
                }
                Some("file") => {
                    let f = get(item, "file");
                    // `item.file?.file_data?.startsWith("data:")`
                    if opt_starts_with(f, "file_data", "data:", "item.file?.file_data?.startsWith")?
                        == Some(true)
                    {
                        let url = opt_get(f, "file_data").cloned().unwrap_or(Value::Null);
                        if let Some((mime, data)) = parse_data_url(&url) {
                            parts.push(json!({
                                "inlineData": { "mime_type": mime, "data": data }
                            }));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    Ok(Value::Array(parts))
}

/// Port of `extractTextContent` (`gemini.js:125`).
pub fn extract_text_content_value(
    content: serde_json::Value,
    separator: Option<String>,
) -> Result<serde_json::Value, String> {
    if js_is_string(&content) {
        return Ok(content);
    }
    if let Value::Array(items) = &content {
        let sep = separator.unwrap_or_default();
        let mut texts: Vec<String> = Vec::new();
        for c in items {
            // `c.type` throws on null/undefined elements.
            if c.is_null() || is_undef(c) {
                return Err(format!(
                    "TypeError: Cannot read properties of {} (reading 'type')",
                    if c.is_null() { "null" } else { "undefined" }
                ));
            }
            let t = get(c, "type").and_then(js_string);
            if t.as_deref() == Some("text") {
                // join element ToString: null/undefined → ""
                let txt = get(c, "text").cloned().unwrap_or(Value::Null);
                if txt.is_null() || is_undef(&txt) {
                    texts.push(String::new());
                } else {
                    texts.push(js_to_string(&txt));
                }
            }
        }
        return Ok(Value::String(texts.join(&sep)));
    }
    Ok(Value::String(String::new()))
}

/// Port of `tryParseJSON` (`gemini.js:134`) = `safeParseJSON(str, null)`.
pub fn try_parse_json_value(str: serde_json::Value) -> Result<serde_json::Value, String> {
    let Some(text) = js_string(&str) else {
        return Ok(str);
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(v) => Ok(v),
        Err(_) => {
            // JSON.parse accepts f64-overflow literals ("1e999" → Infinity).
            let t = js_trim(&text);
            if is_json_number_literal(t)
                && let Ok(n) = t.parse::<f64>()
            {
                return Ok(js_values::js::number(n));
            }
            Ok(Value::Null)
        }
    }
}

/// Port of `cleanJSONSchemaForAntigravity` (`gemini.js:439`).
pub fn clean_json_schema_for_antigravity_value(
    schema: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if !js_truthy(&schema) || !js_is_object(&schema) {
        return Ok(schema);
    }
    let mut cleaned = schema;

    convert_const_to_enum(&mut cleaned)?;
    convert_enum_values_to_strings(&mut cleaned)?;
    merge_all_of(&mut cleaned)?;
    convert_prefix_items(&mut cleaned)?;
    flatten_any_of_one_of(&mut cleaned)?;
    flatten_type_arrays(&mut cleaned)?;
    ensure_object_type(&mut cleaned)?;
    ensure_array_items(&mut cleaned)?;
    remove_unsupported_keywords(&mut cleaned, UNSUPPORTED_SCHEMA_CONSTRAINTS)?;
    cleanup_required(&mut cleaned)?;
    add_placeholders(&mut cleaned)?;
    enforce_type_constraints(&mut cleaned)?;

    canonicalize(&mut cleaned);
    Ok(cleaned)
}

/// `GEMINI_RESERVED_RESPONSE_KEYS` — gemini.js:537.
fn reserved_key(key: &str) -> &str {
    if key == "$ref" { "_ref" } else { key }
}

/// Port of `sanitizeFunctionResponsePayload` (`gemini.js:540`).
pub fn sanitize_function_response_payload_value(
    value: serde_json::Value,
) -> Result<serde_json::Value, String> {
    match value {
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(sanitize_function_response_payload_value(item)?);
            }
            Ok(Value::Array(out))
        }
        v if !js_truthy(&v) || !js_is_object(&v) => Ok(v),
        Value::Object(o) => {
            let mut out = Map::new();
            for (k, val) in o {
                out.insert(
                    reserved_key(&k).to_string(),
                    sanitize_function_response_payload_value(val)?,
                );
            }
            let mut res = Value::Object(out);
            canonicalize(&mut res);
            Ok(res)
        }
        _ => Ok(value),
    }
}

/// `sanitizeFunctionResponsePart` — gemini.js:551.
fn sanitize_function_response_part(part: &Value) -> Value {
    let fr = opt_get(Some(part), "functionResponse");
    let response = opt_get(fr, "response");
    let keep = response.is_some_and(|r| js_truthy(r) && js_is_object(r));
    if !keep {
        return part.clone();
    }
    // `{ ...part, functionResponse: { ...fr, response: sanitize(response) } }`
    let mut out = spread_props(part);
    let mut fr_out = fr.map(spread_props).unwrap_or_default();
    fr_out.insert(
        "response".to_string(),
        sanitize_function_response_payload_value(response.cloned().unwrap_or(Value::Null))
            .unwrap_or(Value::Null),
    );
    out.insert("functionResponse".to_string(), Value::Object(fr_out));
    Value::Object(out)
}

/// `moveFunctionResponsesLast` — gemini.js:558.
fn move_function_responses_last(parts: Vec<Value>) -> Vec<Value> {
    let responses: Vec<Value> = parts
        .iter()
        .filter(|p| get(p, "functionResponse").is_some_and(js_truthy))
        .cloned()
        .collect();
    if responses.is_empty() {
        return parts;
    }
    let rest: Vec<Value> = parts
        .into_iter()
        .filter(|p| !get(p, "functionResponse").is_some_and(js_truthy))
        .collect();
    rest.into_iter().chain(responses).collect()
}

/// `isGemini4Model` — providers/capabilities.js:27 →
/// `/(?:^|\/)gemini-4(?:$|[-.])/i.test(String(model || ""))`.
fn is_gemini4_model(model: Option<&Value>) -> bool {
    let m = model.filter(|m| js_truthy(m));
    let s = match m {
        Some(v) => js_to_string(v).to_lowercase(),
        None => String::new(),
    };
    let bytes = s.as_bytes();
    let needle = b"gemini-4";
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let prev_ok = i == 0 || bytes[i - 1] == b'/';
            let next = i + needle.len();
            let next_ok = next == bytes.len() || matches!(bytes[next], b'-' | b'.');
            if prev_ok && next_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Port of `normalizeGeminiContents` (`gemini.js:565`).
pub fn normalize_gemini_contents_value(
    contents: serde_json::Value,
    model: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let fr_last = is_gemini4_model(model.as_ref());
    let mut out: Vec<Value> = Vec::new();

    // `for (const c of contents || [])` — falsy → empty; non-iterable
    // throws the V8 source-text error for this exact loop expression
    // (`js/9router/open-sse/translator/formats/gemini.js:568`).
    let items = if js_truthy(&contents) {
        match &contents {
            Value::Array(a) => a.clone(),
            Value::String(s) => s.chars().map(|c| Value::String(c.to_string())).collect(),
            _ => {
                return Err("TypeError: (contents || []) is not iterable".to_string());
            }
        }
    } else {
        Vec::new()
    };

    for c in &items {
        // `!c?.role || !Array.isArray(c.parts)` → skip
        let role = opt_get(Some(c), "role");
        if !role.is_some_and(js_truthy) {
            continue;
        }
        let parts_v = opt_get(Some(c), "parts");
        let Some(Value::Array(raw_parts)) = parts_v else {
            continue;
        };
        // `c.parts.filter(p => p && Object.keys(p).length > 0)`
        let mut parts: Vec<Value> = Vec::new();
        for p in raw_parts {
            if js_truthy(p) && js_key_count(p) > 0 {
                parts.push(sanitize_function_response_part(p));
            }
        }
        if parts.is_empty() {
            continue;
        }
        // merge with last when roles are strictly equal (`===`)
        let role_v = opt_get(Some(c), "role");
        let last_role = out.last().and_then(|l| opt_get(Some(l), "role"));
        let same_role = match (role_v, last_role) {
            (Some(a), Some(b)) => {
                if js_is_string(a) && js_is_string(b) {
                    js_string(a) == js_string(b)
                } else {
                    js_strict_eq(a, b)
                }
            }
            _ => false,
        };
        if same_role {
            if let Some(Value::Object(last)) = out.last_mut()
                && let Some(Value::Array(lp)) = last.get_mut("parts")
            {
                lp.extend(parts);
                if fr_last {
                    let moved = move_function_responses_last(std::mem::take(lp));
                    *lp = moved;
                }
            }
        } else {
            // `{ ...c, parts: [...parts] }`
            let mut node = spread_props(c);
            node.insert("parts".to_string(), Value::Array(parts));
            out.push(Value::Object(node));
        }
    }

    if let Some(first) = out.first() {
        let first_role = opt_get(Some(first), "role").and_then(js_string);
        if first_role.as_deref() != Some("user") {
            out.insert(0, json!({ "role": "user", "parts": [{ "text": "..." }] }));
        }
    }
    if let Some(last) = out.last() {
        let last_role = opt_get(Some(last), "role").and_then(js_string);
        if last_role.as_deref() == Some("model") {
            let last_parts = opt_get(Some(last), "parts").cloned().unwrap_or(Value::Null);
            let fn_calls: Vec<Value> = match &last_parts {
                Value::Array(ps) => ps
                    .iter()
                    .filter(|p| js_truthy(p) && get(p, "functionCall").is_some_and(js_truthy))
                    .cloned()
                    .collect(),
                _ => Vec::new(),
            };
            if !fn_calls.is_empty() {
                let responses: Vec<Value> = fn_calls
                    .iter()
                    .map(|p| {
                        let call = get(p, "functionCall").cloned().unwrap_or(Value::Null);
                        let call = if js_truthy(&call) { call } else { json!({}) };
                        let name = get(&call, "name")
                            .filter(|n| js_truthy(n))
                            .cloned()
                            .unwrap_or_else(|| Value::String("tool".to_string()));
                        let mut fr = Map::new();
                        fr.insert("name".to_string(), name);
                        fr.insert("response".to_string(), json!({ "result": "Continue." }));
                        if let Some(id) = get(&call, "id")
                            && js_truthy(id)
                        {
                            fr.insert("id".to_string(), id.clone());
                        }
                        json!({ "functionResponse": Value::Object(fr) })
                    })
                    .collect();
                out.push(json!({ "role": "user", "parts": responses }));
            } else {
                out.push(json!({ "role": "user", "parts": [{ "text": "Continue." }] }));
            }
        }
    }

    let mut result = Value::Array(out);
    canonicalize(&mut result);
    Ok(result)
}

/// Typed wrapper over the `convert_open_ai_content_to_parts_value` engine (former micro-crate lib API).
pub fn convert_open_ai_content_to_parts(content: &Value) -> Result<Value, String> {
    convert_open_ai_content_to_parts_value(content.clone())
}

/// Typed wrapper over the `extract_text_content_value` engine (former micro-crate lib API).
pub fn extract_text_content(content: &Value, separator: Option<String>) -> Result<Value, String> {
    extract_text_content_value(content.clone(), separator)
}

/// Typed wrapper over the `try_parse_json_value` engine (former micro-crate lib API).
pub fn try_parse_json(s: &Value) -> Result<Value, String> {
    try_parse_json_value(s.clone())
}

/// Typed wrapper over the `clean_json_schema_for_antigravity_value` engine (former micro-crate lib API).
pub fn clean_json_schema_for_antigravity(schema: &Value) -> Result<Value, String> {
    clean_json_schema_for_antigravity_value(schema.clone())
}

/// Typed wrapper over the `sanitize_function_response_payload_value` engine (former micro-crate lib API).
pub fn sanitize_function_response_payload(value: &Value) -> Result<Value, String> {
    sanitize_function_response_payload_value(value.clone())
}

/// Typed wrapper over the `normalize_gemini_contents_value` engine (former micro-crate lib API).
pub fn normalize_gemini_contents(contents: &Value, model: Option<&Value>) -> Result<Value, String> {
    normalize_gemini_contents_value(contents.clone(), model.cloned())
}
