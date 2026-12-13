#![forbid(unsafe_code)]

use serde_json::{Map, Value};

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

/// JS `typeof` for the marker-carrying wire values.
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

/// JS null/undefined.
fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

/// `obj.key` read that never throws: nullish/primitive → miss (JS boxes
/// primitives; `?.` guards nullish). Objects (incl. marker stand-ins for
/// Map/Set/Date/etc.) only see their own marker key, which real JS class
/// instances also lack for arbitrary props.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// `v?.key` — nullish → undefined; otherwise same as safe_prop.
fn opt_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if is_nullish(v) {
        None
    } else {
        safe_prop(v, key)
    }
}

/// `a ?? b` for optional-chain reads: nullish/absent → the fallback read.
fn coalesce_prop<'a>(
    v: Option<&'a Value>,
    fallback: impl FnOnce() -> Option<&'a Value>,
) -> Option<&'a Value> {
    match v {
        Some(x) if !is_nullish(x) => Some(x),
        _ => fallback(),
    }
}

const JS_WS_UNITS: &[u16] = &[
    0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
    0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000, 0xfeff,
];

fn is_js_ws(u: u16) -> bool {
    JS_WS_UNITS.contains(&u)
}

/// `String.prototype.trim` on UTF-16 units.
fn trim_units(units: &[u16]) -> &[u16] {
    let start = units
        .iter()
        .position(|u| !is_js_ws(*u))
        .unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|u| !is_js_ws(*u))
        .map(|i| i + 1)
        .unwrap_or(start);
    &units[start..end.max(start)]
}

/// UTF-16-unit equality against an ASCII literal.
fn units_is(u: &[u16], s: &str) -> bool {
    u.len() == s.len() && u.iter().copied().eq(s.encode_utf16())
}

fn string_value(v: &Value) -> Option<Vec<u16>> {
    js_values::js::string_units(v)
}

/// ---- String()/Number() coercions (from kimchi-models) ----------------------
/// `String(v)` — enough fidelity for the coercions this module performs.
fn js_to_string(v: &Value) -> String {
    match js_typeof(v) {
        "undefined" => "undefined".into(),
        "object" => {
            if v.is_null() {
                "null".into()
            } else if let Some(units) = js_values::js::string_units(v) {
                String::from_utf16_lossy(&units)
            } else if marker(v, "$date").is_some() {
                // Date.prototype.toString is locale/TZ dependent; recordings
                // are machine-local so this approximation is documented.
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
                            if is_nullish(x) {
                                String::new()
                            } else {
                                js_to_string(x)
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
fn js_to_number(v: &Value) -> f64 {
    match js_typeof(v) {
        "undefined" => f64::NAN,
        "object" => {
            if v.is_null() {
                0.0
            } else if let Some(n) = js_values::js::as_number(v) {
                n
            } else if let Some(units) = js_values::js::string_units(v) {
                js_str_to_number(&String::from_utf16_lossy(&units))
            } else if marker(v, "$date").is_some() {
                // Number(date) → valueOf → epoch ms.
                marker(v, "$date")
                    .and_then(|d| d.as_str())
                    .and_then(iso_to_epoch_ms)
                    .unwrap_or(f64::NAN)
            } else {
                js_str_to_number(&js_to_string(v))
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
        "string" => js_str_to_number(&String::from_utf16_lossy(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        "bigint" => f64::NAN,
        _ => f64::NAN,
    }
}

/// `Number(v)` — JS allows `Number(bigint)`; wire bigints parse like numbers.
fn js_number_coerce(v: &Value) -> f64 {
    if let Some(s) = marker(v, "$bigint").and_then(|b| b.as_str()) {
        return s.parse::<f64>().unwrap_or(f64::NAN);
    }
    js_to_number(v)
}

/// JS `ToNumber(string)`: the whole trimmed string must be a valid literal.
fn js_str_to_number(s: &str) -> f64 {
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

/// Minimal ISO-8601 → epoch ms for `{$date: "…"}` markers (the codec stores
/// `Date#toISOString()` or `'Invalid'`).
fn iso_to_epoch_ms(s: &str) -> Option<f64> {
    // "YYYY-MM-DDTHH:MM:SS[.sss]Z" — the only shape toISOString emits.
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't') {
        return None;
    }
    let num = |i: usize, n: usize| -> Option<i64> { s.get(i..i + n)?.parse().ok() };
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (h, mi, sec) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    // Optional .fff and trailing Z.
    let mut idx = 19;
    let mut frac_ms = 0i64;
    if b.get(idx) == Some(&b'.') {
        idx += 1;
        let start = idx;
        while idx < b.len() && b[idx].is_ascii_digit() {
            idx += 1;
        }
        let digits = &s[start..idx];
        if digits.is_empty() || digits.len() > 3 {
            // toISOString always emits exactly 3 — accept 1-3, pad right.
            if digits.len() > 3 {
                return None;
            }
        }
        let mut v = digits.parse::<i64>().ok()?;
        for _ in digits.len()..3 {
            v *= 10;
        }
        frac_ms = v;
    }
    if b.get(idx) != Some(&b'Z') && b.get(idx) != Some(&b'z') {
        return None;
    }
    // Days-from-civil (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86400 + h * 3600 + mi * 60 + sec) * 1000 + frac_ms) as f64)
}

fn is_js_decimal_literal(s: &str) -> bool {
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

// ---- equality ---------------------------------------------------------------

/// `SameValueZero` (Set/Map keys, `Array.prototype.includes`).
fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
        ("string", "string") => js_values::js::string_units(a) == js_values::js::string_units(b),
        ("number", "number") => {
            let (x, y) = (
                js_values::js::as_number(a).unwrap_or(f64::NAN),
                js_values::js::as_number(b).unwrap_or(f64::NAN),
            );
            x == y || (x.is_nan() && y.is_nan())
        }
        ("undefined", "undefined") => true,
        ("boolean", "boolean") => a == b,
        ("bigint", "bigint") => {
            marker(a, "$bigint").and_then(|m| m.as_str())
                == marker(b, "$bigint").and_then(|m| m.as_str())
        }
        ("object", "object") => {
            if a.is_null() || b.is_null() {
                return a.is_null() && b.is_null();
            }
            // Distinct wire objects are never reference-equal.
            false
        }
        _ => false,
    }
}

/// Strict equality `===`/`!==` — like SameValueZero except NaN !== NaN and
/// objects are never equal (distinct wire identities).
fn strict_eq(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
        ("number", "number") => {
            let (x, y) = (
                js_values::js::as_number(a).unwrap_or(f64::NAN),
                js_values::js::as_number(b).unwrap_or(f64::NAN),
            );
            x == y // NaN == NaN is false → !== holds, matching JS
        }
        _ => same_value_zero(a, b),
    }
}

// ---- property keys / member access -------------------------------------------

/// Canonical array-index check on UTF-16 units:
/// `ToString(ToUint32(k)) === k` and `ToUint32(k) !== 2^32-1`.
fn canonical_index_units(key: &[u16]) -> Option<usize> {
    if key.is_empty() || !key.iter().all(|u| (0x30..=0x39).contains(u)) {
        return None;
    }
    if key.len() > 1 && key[0] == 0x30 {
        return None;
    }
    let mut n: u64 = 0;
    for u in key {
        n = n.checked_mul(10)?.checked_add((u - 0x30) as u64)?;
        if n >= u32::MAX as u64 {
            return None;
        }
    }
    Some(n as usize)
}

/// `ToPropertyKey(v)` — the string used for `obj[v]` / `probabilities[v]`.
/// Lone-surrogate strings degrade through `from_utf16_lossy` (documented —
/// the JSON codec cannot carry lone-surrogate object keys anyway).
fn property_key(v: &Value) -> String {
    js_to_string(v)
}

/// `container[key]` for the dynamic-key reads in `orderModelsByChoice`.
/// Mirrors JS member access on arrays/objects/typed arrays; class instances
/// (Map/Set/Date) expose no indexed props → miss. `Object.prototype` members
/// resolve to function markers (they coerce to NaN under `-`, unlike a miss
/// which `?? 0` turns into 0).
fn member_get(container: &Value, key: &str) -> Option<Value> {
    match container {
        Value::Array(items) => canonical_index_str(key).and_then(|i| items.get(i)).cloned(),
        Value::Object(o) => {
            if marker(container, "$bytes").is_some() || marker(container, "$buffer").is_some() {
                return canonical_index_str(key).and_then(|i| {
                    marker(container, "$bytes")
                        .or_else(|| marker(container, "$buffer"))
                        .and_then(|b| b.as_array())
                        .and_then(|a| a.get(i))
                        .cloned()
                });
            }
            if marker(container, "$aliasproto").is_some() {
                return match key {
                    "constructor"
                    | "hasOwnProperty"
                    | "isPrototypeOf"
                    | "propertyIsEnumerable"
                    | "toLocaleString"
                    | "toString"
                    | "valueOf"
                    | "__defineGetter__"
                    | "__defineSetter__"
                    | "__lookupGetter__"
                    | "__lookupSetter__" => Some(serde_json::json!(
                        { "$aliasproto": "function" }
                    )),
                    _ => None, // "__proto__" → null → ?? 0, same as a miss
                };
            }
            o.get(key).cloned()
        }
        _ => None,
    }
}

/// JS own-property ordering for a freshly built object: canonical array-index
/// keys ascending first, then remaining string keys in insertion order.
fn js_ordered_entries(keys: &[String]) -> Vec<String> {
    let mut indexed: Vec<(usize, String)> = Vec::new();
    let mut rest: Vec<String> = Vec::new();
    for k in keys {
        match canonical_index_str(k) {
            Some(i) => indexed.push((i, k.clone())),
            None => rest.push(k.clone()),
        }
    }
    indexed.sort_by_key(|(i, _)| *i);
    indexed.into_iter().map(|(_, k)| k).chain(rest).collect()
}

fn canonical_index_str(key: &str) -> Option<usize> {
    canonical_index_units(&key.encode_utf16().collect::<Vec<u16>>())
}

/// JS own-property ordering over UTF-16 unit keys (same rule, lossless).
fn js_ordered_unit_keys(keys: &[Vec<u16>]) -> Vec<Vec<u16>> {
    let mut indexed: Vec<(usize, Vec<u16>)> = Vec::new();
    let mut rest: Vec<Vec<u16>> = Vec::new();
    for k in keys {
        match canonical_index_units(k) {
            Some(i) => indexed.push((i, k.clone())),
            None => rest.push(k.clone()),
        }
    }
    indexed.sort_by_key(|(i, _)| *i);
    indexed.into_iter().map(|(_, k)| k).chain(rest).collect()
}

fn units_to_json(units: &[u16]) -> Value {
    Value::Array(units.iter().map(|u| Value::from(*u as u64)).collect())
}

// ---- slice / trim ------------------------------------------------------------

/// `ToIntegerOrInfinity(v)` — throws the V8 BigInt TypeError.
fn to_integer_or_infinity(v: &Value) -> Result<f64, String> {
    if marker(v, "$bigint").is_some() {
        return Err("TypeError: Cannot convert a BigInt value to a number".into());
    }
    let n = js_to_number(v);
    if n.is_nan() { Ok(0.0) } else { Ok(n.trunc()) }
}

/// `str.slice(0, end)` on UTF-16 units — end is a JS value coerced via
/// ToIntegerOrInfinity with slice's negative-from-end semantics.
fn slice_zero_end(units: &[u16], end_val: &Value) -> Result<Vec<u16>, String> {
    let n = to_integer_or_infinity(end_val)?;
    let len = units.len() as f64;
    // slice end: negative counts from the end; +Inf clamps to len.
    let end = if n < 0.0 {
        (len + n).max(0.0)
    } else {
        n.min(len)
    };
    Ok(units[..(end as usize).min(units.len())].to_vec())
}

// ---- extractPromptState ------------------------------------------------------

/// `extractTextFromContent(content)`.
fn extract_text_from_content(content: Option<&Value>) -> Value {
    let content = match content {
        Some(c) => c,
        None => return Value::String(String::new()),
    };
    match js_typeof(content) {
        "string" => content.clone(),
        "object" => {
            if let Value::Array(parts) = content {
                let mut kept: Vec<Vec<u16>> = Vec::new();
                for part in parts {
                    let text: Option<Value> = if js_typeof(part) == "string" {
                        Some(part.clone())
                    } else {
                        let is_text = opt_prop(part, "type")
                            .and_then(string_value)
                            .is_some_and(|u| units_is(&u, "text"));
                        if is_text {
                            opt_prop(part, "text")
                                .filter(|t| js_typeof(t) == "string")
                                .cloned()
                        } else {
                            None
                        }
                    };
                    if let Some(t) = text {
                        let u = string_value(&t).unwrap_or_default();
                        if !u.is_empty() {
                            kept.push(u);
                        }
                    }
                }
                // .join(" ") on the kept strings.
                let mut out: Vec<u16> = Vec::new();
                for (i, u) in kept.iter().enumerate() {
                    if i > 0 {
                        out.push(0x20);
                    }
                    out.extend_from_slice(u);
                }
                js_values::js::utf16_string(&out)
            } else {
                Value::String(String::new())
            }
        }
        _ => Value::String(String::new()),
    }
}

/// `text.trim().slice(0, maxChars)` — trim on units, slice end coerced.
fn trim_slice(text: &Value, max_chars: &Value) -> Result<Value, String> {
    let units = string_value(text).unwrap_or_default();
    let trimmed = trim_units(&units);
    let sliced = slice_zero_end(trimmed, max_chars)?;
    Ok(js_values::js::utf16_string(&sliced))
}

/// `extractPromptState(body, maxChars = MAX_STATE_CHARS)`.
pub fn extract_prompt_state(body: Value, max_chars: Value) -> Result<Value, String> {
    const DEFAULT_MAX: f64 = 2000.0;
    // Default param fires only on `undefined`.
    let max_chars = if is_undef(&max_chars) {
        js_values::js::number(DEFAULT_MAX)
    } else {
        max_chars
    };

    // `!body || typeof body !== "object"` → ""
    if !js_truthy(&body) || js_typeof(&body) != "object" {
        return Ok(Value::String(String::new()));
    }

    // messages = Array.isArray(body.messages) ? … : (Array.isArray(body.input) ? … : null)
    let messages: Option<&Vec<Value>> =
        ["messages", "input"]
            .iter()
            .find_map(|k| match safe_prop(&body, k) {
                Some(Value::Array(items)) => Some(items),
                _ => None,
            });
    // JS tries messages first, then input — find_map order matches.

    if let Some(items) = messages
        && !items.is_empty()
    {
        // Latest qualifying user-ish message, scanning from the end.
        for msg in items.iter().rev() {
            let role = opt_prop(msg, "role");
            let mtype = opt_prop(msg, "type");
            let cond = role
                .and_then(string_value)
                .is_some_and(|u| units_is(&u, "user"))
                || mtype
                    .and_then(string_value)
                    .is_some_and(|u| units_is(&u, "message"))
                || (role.is_none_or(|r| !js_truthy(r))
                    && opt_prop(msg, "content").is_some_and(js_truthy));
            if !cond {
                continue;
            }
            // `msg.content ?? msg.text` — msg is guaranteed non-nullish
            // here (the predicate can't pass on nullish/primitive msgs).
            let content = coalesce_prop(safe_prop(msg, "content"), || safe_prop(msg, "text"));
            let text = extract_text_from_content(content);
            let units = string_value(&text).unwrap_or_default();
            if js_truthy(&text) && !trim_units(&units).is_empty() {
                return trim_slice(&text, &max_chars);
            }
        }
        // Fallback: latest message of any role.
        let last = items.last().unwrap();
        let content = coalesce_prop(opt_prop(last, "content"), || opt_prop(last, "text"));
        let text = extract_text_from_content(content);
        if js_truthy(&text) {
            return trim_slice(&text, &max_chars);
        }
    }

    // String prompt / input
    for key in ["prompt", "input"] {
        if let Some(p) = safe_prop(&body, key)
            && js_typeof(p) == "string"
        {
            let units = string_value(p).unwrap_or_default();
            if !trim_units(&units).is_empty() {
                // `body.prompt.trim().slice(0, maxChars)` — trim first.
                let trimmed = js_values::js::utf16_string(trim_units(&units));
                return trim_slice(&trimmed, &max_chars);
            }
        }
    }

    Ok(Value::String(String::new()))
}

// ---- buildChoiceCriteria -----------------------------------------------------

/// `buildChoiceCriteria(models)`.
///
/// Keys are kept as UTF-16 units end-to-end: a trimmed model string can hold
/// lone surrogates, which serde_json object keys cannot represent. When every
/// key round-trips through `String::from_utf16` the result is a plain object;
/// otherwise it is wrapped as `{"$utf16obj": [[units, value], …]}` and
pub fn build_choice_criteria(models: Value) -> Result<Value, String> {
    if !matches!(models, Value::Array(_)) {
        return Ok(Value::Object(Map::new()));
    }
    let Value::Array(items) = &models else {
        unreachable!()
    };
    // Unique trimmed keys in first-insertion order (unit-wise dedup).
    let mut keys: Vec<Vec<u16>> = Vec::new();
    for m in items {
        if js_typeof(m) != "string" {
            continue;
        }
        let units = string_value(m).unwrap_or_default();
        let trimmed = trim_units(&units);
        if trimmed.is_empty() {
            continue;
        }
        // `criteria["__proto__"] = null` mutates the prototype — unobservable
        // over the JSON wire (documented), so the key is skipped.
        if units_is(trimmed, "__proto__") {
            continue;
        }
        if !keys.iter().any(|k| k.as_slice() == trimmed) {
            keys.push(trimmed.to_vec());
        }
    }
    let ordered = js_ordered_unit_keys(&keys);

    if ordered.iter().all(|u| String::from_utf16(u).is_ok()) {
        let mut out = Map::new();
        for u in &ordered {
            out.insert(String::from_utf16(u).unwrap(), Value::Null);
        }
        return Ok(Value::Object(out));
    }

    let entries: Vec<Value> = ordered
        .iter()
        .map(|u| Value::Array(vec![units_to_json(u), Value::Null]))
        .collect();
    let mut wrap = Map::new();
    wrap.insert("$utf16obj".into(), Value::Array(entries));
    Ok(Value::Object(wrap))
}

// ---- parseSystemOneRouteAnswer ----------------------------------------------

/// `parseSystemOneRouteAnswer(json)`.
pub fn parse_system_one_route_answer(json: Value) -> Result<Value, String> {
    // `!json || typeof json !== "object"` → null
    if !js_truthy(&json) || js_typeof(&json) != "object" {
        return Ok(Value::Null);
    }
    // `json.answers?.route`
    let answers = opt_prop(&json, "answers");
    let route = answers.and_then(|a| opt_prop(a, "route"));
    let route = match route {
        Some(r) if js_truthy(r) && js_typeof(r) == "object" => r,
        _ => return Ok(Value::Null),
    };

    // `typeof route.choice === "string" ? route.choice.trim() : ""`
    let choice_units = opt_prop(route, "choice")
        .filter(|c| js_typeof(c) == "string")
        .and_then(string_value)
        .map(|u| trim_units(&u).to_vec())
        .unwrap_or_default();
    if choice_units.is_empty() {
        return Ok(Value::Null);
    }

    // confidence
    let confidence = match opt_prop(route, "confidence") {
        Some(c) if js_typeof(c) == "number" => {
            let n = js_values::js::as_number(c).unwrap_or(f64::NAN);
            if n.is_finite() {
                Some(js_values::js::number(n))
            } else {
                None
            }
        }
        _ => None,
    };

    // probabilities
    let mut probabilities: Option<Map<String, Value>> = None;
    if let Some(p) = opt_prop(route, "probabilities")
        && js_truthy(p)
        && js_typeof(p) == "object"
        && !matches!(p, Value::Array(_))
    {
        let mut vals: Vec<(String, Value)> = Vec::new();
        if let Value::Object(o) = p {
            if marker(p, "$bytes").is_some() || marker(p, "$buffer").is_some() {
                // TypedArray: Object.entries yields index keys.
                let bytes = marker(p, "$bytes")
                    .or_else(|| marker(p, "$buffer"))
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                for (i, b) in bytes.iter().enumerate() {
                    vals.push((i.to_string(), b.clone()));
                }
            } else if marker(p, "$map").is_some()
                || marker(p, "$set").is_some()
                || marker(p, "$date").is_some()
            {
                // Class instances have no own enumerable props.
            } else {
                for (k, v) in o.iter() {
                    vals.push((k.clone(), v.clone()));
                }
            }
        }
        let mut kept: Vec<(String, Value)> = Vec::new();
        for (k, v) in vals {
            if k == "__proto__" {
                continue;
            }
            let num = js_number_coerce(&v);
            if num.is_finite() {
                kept.push((k, js_values::js::number(num)));
            }
        }
        // JS own-key order: canonical indices ascending, then insertion.
        let all_keys: Vec<String> = kept.iter().map(|(k, _)| k.clone()).collect();
        let mut ordered = Map::new();
        for k in js_ordered_entries(&all_keys) {
            if let Some((_, v)) = kept.iter().find(|(kk, _)| *kk == k) {
                ordered.insert(k, v.clone());
            }
        }
        probabilities = Some(ordered);
    }

    let mut result = Map::new();
    result.insert("choice".into(), js_values::js::utf16_string(&choice_units));
    // `confidence`/`probabilities` default to null, not undefined.
    result.insert("confidence".into(), confidence.unwrap_or(Value::Null));
    result.insert(
        "probabilities".into(),
        probabilities.map(Value::Object).unwrap_or(Value::Null),
    );
    Ok(Value::Object(result))
}

// ---- orderModelsByChoice -----------------------------------------------------

/// `models.includes(x)` — SameValueZero.
fn includes(models: &[Value], x: &Value) -> bool {
    models.iter().any(|m| same_value_zero(m, x))
}

/// `orderModelsByChoice(models, choiceResult)`.
pub fn order_models_by_choice(models: Value, choice_result: Value) -> Result<Value, String> {
    // `!Array.isArray(models) || models.length <= 1` → `models || []`
    let items = match &models {
        Value::Array(a) if a.len() > 1 => a.clone(),
        Value::Array(a) => return Ok(Value::Array(a.clone())),
        other => {
            return Ok(if js_truthy(other) {
                other.clone()
            } else {
                Value::Array(Vec::new())
            });
        }
    };

    // `!choiceResult?.choice || !models.includes(choiceResult.choice)`
    let choice = opt_prop(&choice_result, "choice");
    let choice = match choice {
        Some(c) if js_truthy(c) => c.clone(),
        _ => return Ok(Value::Array(items)),
    };
    if !includes(&items, &choice) {
        return Ok(Value::Array(items));
    }

    let probabilities = opt_prop(&choice_result, "probabilities");

    // `others = models.filter(m => m !== choice)`
    let mut others: Vec<Value> = items
        .iter()
        .filter(|m| !strict_eq(m, &choice))
        .cloned()
        .collect();

    // `if (probabilities && typeof probabilities === "object")` — arrays
    // pass typeof object in JS.
    if let Some(p) = probabilities
        && js_truthy(p)
        && js_typeof(p) == "object"
    {
        let prob_get = |m: &Value| -> f64 {
            let key = property_key(m);
            let v = member_get(p, &key).unwrap_or_else(|| js_values::js::number(0.0));
            let v = if is_nullish(&v) {
                js_values::js::number(0.0)
            } else {
                v
            };
            js_to_number(&v)
        };
        js_values::js::sort(&mut others, |a, b| {
            let pa = prob_get(a);
            let pb = prob_get(b);
            let diff = pb - pa;
            if diff.is_nan() { 0.0 } else { diff }
        });
    }

    let mut out = Vec::with_capacity(others.len() + 1);
    out.push(choice);
    out.extend(others);
    Ok(Value::Array(out))
}
