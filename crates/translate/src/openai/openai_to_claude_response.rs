#![forbid(unsafe_code)]

//! OpenAI → Claude response translation.

#![allow(dead_code)] // shared JS-semantics toolkit: not every helper is used by every unit

use serde_json::{Map, Value, json};

// ── JS value helpers ─────────────────────────────────────────────────────────

const KNOWN_MARKERS: [&str; 9] = [
    "$undefined",
    "$utf16",
    "$num",
    "$bigint",
    "$date",
    "$bytes",
    "$buffer",
    "$map",
    "$set",
];

fn marker(v: &Value) -> Option<(&str, &Value)> {
    if let Value::Object(m) = v
        && m.len() == 1
    {
        let (k, val) = m.iter().next().unwrap();
        if KNOWN_MARKERS.contains(&k.as_str()) {
            return Some((k.as_str(), val));
        }
    }
    None
}

/// `marker(v)` filtered to one tag — max-tokens convention.
fn mark<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    marker(v).and_then(|(k, p)| (k == key).then_some(p))
}
fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => match marker(v) {
            Some(("$undefined", _)) => "undefined",
            Some(("$num", _)) => "number",
            Some(("$utf16", _)) => "string",
            Some(("$bigint", _)) => "bigint",
            _ => "object",
        },
    }
}

fn js_truthy(v: &Value) -> bool {
    match js_typeof(v) {
        "undefined" => false,
        "object" => v != &Value::Null,
        "boolean" => v == &Value::Bool(true),
        "number" => match marker(v) {
            Some(("$num", _)) => js_values::js::as_number(v)
                .map(|f| f != 0.0 && !f.is_nan())
                .unwrap_or(false),
            _ => v.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        },
        "string" => !string_units_of(v).is_empty(),
        "bigint" => match marker(v) {
            Some(("$bigint", n)) => n.as_str().map(|s| s != "0").unwrap_or(true),
            _ => true,
        },
        _ => true,
    }
}

fn string_units_of(v: &Value) -> Vec<u16> {
    match marker(v) {
        Some(("$utf16", u)) => u
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_f64().map(|f| f as u16))
                    .collect()
            })
            .unwrap_or_default(),
        _ => js_values::js::string_units(v).unwrap_or_default(),
    }
}

fn u16s(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn val_of(u: &[u16]) -> Value {
    js_values::js::utf16_string(u)
}

fn val_of_str(s: &str) -> Value {
    val_of(&u16s(s))
}

/// JS property read `v[key]`: throws TypeError on null/undefined; primitives
/// box (named props absent over the wire); objects/arrays look up own props.
fn js_prop_read<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    match js_typeof(v) {
        "undefined" => Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{key}')"
        )),
        "object" if v == &Value::Null => Err(format!(
            "TypeError: Cannot read properties of null (reading '{key}')"
        )),
        "object" => {
            if let Value::Object(m) = v {
                if marker(v).map(|m| m.0) == Some("$map") {
                    return Ok(None); // JS Map has no string-keyed props
                }
                Ok(m.get(key))
            } else {
                Ok(None) // arrays: no such own prop over the wire
            }
        }
        _ => Ok(None), // primitives box; named props absent
    }
}

/// JS `String(value)` — full ToPrimitive→ToString for the wire domain.
/// `$date` renders V8's Date.toString shape in UTC (the host zone name is
/// not reproducible without ICU data — same approximation as
/// responsesapi-rs; recorded host-TZ outputs are inherently non-portable).
fn js_to_string(v: &Value) -> Result<Vec<u16>, String> {
    match js_typeof(v) {
        "undefined" => Ok(u16s("undefined")),
        "object" => {
            if v == &Value::Null {
                return Ok(u16s("null"));
            }
            match marker(v) {
                Some(("$num", _)) => Ok(js_values::js::string_units(v).unwrap_or_default()),
                Some(("$utf16", _)) | Some(("$bigint", _)) => Ok(string_units_of(v)),
                Some(("$date", _)) => js_date_to_string(v),
                Some(("$map", _)) => Ok(u16s("[object Map]")),
                Some(("$set", _)) => Ok(u16s("[object Set]")),
                Some(("$bytes", b)) => {
                    // Uint8Array.prototype.toString → Array join(",")
                    let mut parts: Vec<Vec<u16>> = Vec::new();
                    if let Some(a) = b.as_array() {
                        for item in a {
                            parts.push(js_to_string(item)?);
                        }
                    }
                    Ok(join_units(&parts))
                }
                Some(("$buffer", b)) => {
                    // Buffer.prototype.toString() → utf8 with U+FFFD
                    let bytes: Vec<u8> = b
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_u64().map(|n| n as u8))
                                .collect()
                        })
                        .unwrap_or_default();
                    Ok(u16s(&String::from_utf8_lossy(&bytes)))
                }
                _ => {
                    if let Value::Array(a) = v {
                        // Array.prototype.toString → join(","), nullish → ""
                        let mut parts: Vec<Vec<u16>> = Vec::new();
                        for item in a {
                            if loose_nullish(item) {
                                parts.push(Vec::new());
                            } else {
                                parts.push(js_to_string(item)?);
                            }
                        }
                        Ok(join_units(&parts))
                    } else {
                        Ok(u16s("[object Object]"))
                    }
                }
            }
        }
        "boolean" => Ok(u16s(if v == &Value::Bool(true) {
            "true"
        } else {
            "false"
        })),
        "number" => {
            let f = match marker(v) {
                Some(("$num", _)) => js_values::js::as_number(v).unwrap_or(f64::NAN),
                _ => v.as_f64().unwrap_or(f64::NAN),
            };
            Ok(u16s(&js_values::js::number_to_string(f)))
        }
        "string" => Ok(string_units_of(v)),
        "bigint" => {
            if let Some(("$bigint", n)) = marker(v)
                && let Some(s) = n.as_str()
            {
                return Ok(u16s(s));
            }
            Ok(string_units_of(v))
        }
        _ => Err("TypeError: Cannot convert object to primitive value".into()),
    }
}

fn join_units(parts: &[Vec<u16>]) -> Vec<u16> {
    let mut out = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.push(b',' as u16);
        }
        out.extend(p.iter().copied());
    }
    out
}

fn js_date_to_string(v: &Value) -> Result<Vec<u16>, String> {
    if let Some(("$date", d)) = marker(v)
        && let Some(s) = d.as_str()
    {
        if s == "Invalid" {
            return Ok(u16s("Invalid Date"));
        }
        return Ok(u16s(&v8_date_to_string_utc(s)));
    }
    Ok(u16s("Invalid Date"))
}

fn v8_date_to_string_utc(iso: &str) -> String {
    let b = iso.as_bytes();
    if b.len() < 20 {
        return iso.to_string();
    }
    // Fixed-offset fields via `get`: a malformed $date marker with
    // multibyte padding must not split a UTF-8 boundary, and an
    // out-of-range month/day must not index past the name tables
    // or underflow below. Such input renders as-is, like the
    // short-input path above.
    let field = |i: usize, n: usize| iso.get(i..i + n);
    let y: i32 = field(0, 4).and_then(|s| s.parse().ok()).unwrap_or(0);
    let mo: u32 = field(5, 2).and_then(|s| s.parse().ok()).unwrap_or(1);
    let d: u32 = field(8, 2).and_then(|s| s.parse().ok()).unwrap_or(1);
    let h: u32 = field(11, 2).and_then(|s| s.parse().ok()).unwrap_or(0);
    let mi: u32 = field(14, 2).and_then(|s| s.parse().ok()).unwrap_or(0);
    let se: u32 = field(17, 2).and_then(|s| s.parse().ok()).unwrap_or(0);
    if !(1..=12).contains(&mo) || d == 0 {
        return iso.to_string();
    }
    let days = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let mut days_since_epoch: i64 = 0;
    for yy in 1970..y {
        days_since_epoch += if (yy % 4 == 0 && yy % 100 != 0) || yy % 400 == 0 {
            366
        } else {
            365
        };
    }
    for m in 1..mo {
        days_since_epoch += days[(m - 1) as usize] as i64;
        if m == 2 && leap {
            days_since_epoch += 1;
        }
    }
    days_since_epoch += (d - 1) as i64;
    let wd = (days_since_epoch + 4).rem_euclid(7); // 0=Sun
    let wd_names = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let mo_names = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!(
        "{} {} {:02} {} {:02}:{:02}:{:02} GMT+0000 (Coordinated Universal Time)",
        wd_names[wd as usize],
        mo_names[(mo - 1) as usize],
        d,
        y,
        h,
        mi,
        se
    )
}

fn loose_nullish(v: &Value) -> bool {
    v == &Value::Null || js_typeof(v) == "undefined"
}

/// `obj[key] = value` — preserve_order keeps existing key positions.
fn js_set(m: &mut Map<String, Value>, k: &str, v: Value) {
    m.insert(k.to_string(), v);
}

fn date_ms(v: &Value) -> Option<f64> {
    let s = mark(v, "$date")?.as_str()?;
    if s == "Invalid" || s.is_empty() {
        return Some(f64::NAN);
    }
    // Fixed-width ISO: 2025-01-02T03:04:05.000Z
    let b = s.as_bytes();
    if b.len() != 24
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'.'
        || b[23] != b'Z'
    {
        return Some(f64::NAN);
    }
    let num = |i: usize, n: usize| s.get(i..i + n)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let (h, mi, sec) = (num(11, 2)?, num(14, 2)?, num(17, 2)?);
    let ms = num(20, 3)?;
    // days-from-civil (Howard Hinnant)
    let y = if mo <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86_400 + h * 3_600 + mi * 60 + sec) * 1_000 + ms) as f64)
}

fn js_to_number(v: &Value) -> f64 {
    match js_typeof(v) {
        "undefined" => f64::NAN,
        "object" => {
            if v.is_null() {
                0.0
            } else if let Some(n) = js_values::js::as_number(v) {
                n
            } else if mark(v, "$date").is_some() {
                // ToNumber(date) → valueOf → epoch ms (Invalid Date → NaN).
                date_ms(v).unwrap_or(f64::NAN)
            } else if let Some(units) = js_values::js::string_units(v) {
                js_str_to_number(&String::from_utf16_lossy(&units))
            } else {
                js_str_to_number(
                    &js_to_string(v)
                        .map(|u| String::from_utf16_lossy(&u))
                        .unwrap_or_default(),
                )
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
        // ToNumber(bigint) throws in JS; callers that can see a bigint
        // intercept it before reaching here (relational/`+` handle it).
        "bigint" => f64::NAN,
        _ => f64::NAN,
    }
}

/// JS `ToNumber(string)`: whole trimmed string must be a valid literal.
fn js_str_to_number(s: &str) -> f64 {
    const JS_WS: &[u16] = &[
        0x20, 0x09, 0x0a, 0x0d, 0x0b, 0x0c, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
        0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000,
        0xfeff,
    ];
    let units: Vec<u16> = s.encode_utf16().collect();
    let is_ws = |u: u16| JS_WS.contains(&u);
    let start = units.iter().position(|u| !is_ws(*u)).unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|u| !is_ws(*u))
        .map(|i| i + 1)
        .unwrap_or(start);
    let t = String::from_utf16_lossy(&units[start..end.max(start)]);
    if t.is_empty() {
        return 0.0;
    }
    if t == "Infinity" || t == "+Infinity" {
        return f64::INFINITY;
    }
    if t == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0b", 2),
        ("0B", 2),
        ("0o", 8),
        ("0O", 8),
    ] {
        if let Some(h) = t.strip_prefix(prefix) {
            if !h.is_empty() && h.chars().all(|c| c.is_digit(radix)) {
                return u128::from_str_radix(h, radix)
                    .map(|n| n as f64)
                    .unwrap_or(f64::NAN);
            }
            return f64::NAN;
        }
    }
    if is_js_decimal_literal(&t) {
        t.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

/// JS decimal literal grammar for ToNumber: optional sign, digits with
/// optional fraction and exponent — the entire string must match.
fn is_js_decimal_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let mut digits = false;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits = true;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits = true;
        }
    }
    if !digits {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == b.len()
}
fn js_add(a: &Value, b: &Value) -> Result<Value, String> {
    // ToPrimitive(default): Date prefers string, every other wire object
    // stringifies via toString; $num unwraps to its number.
    let prim = |v: &Value| -> Value {
        if js_typeof(v) == "object" && !v.is_null() {
            if let Some(n) = js_values::js::as_number(v) {
                js_values::js::number(n)
            } else {
                js_values::js::utf16_string(&js_to_string(v).unwrap_or_default())
            }
        } else {
            v.clone()
        }
    };
    let pa = prim(a);
    let pb = prim(b);
    if js_typeof(&pa) == "string" || js_typeof(&pb) == "string" {
        let mut units = js_to_string(&pa).unwrap_or_default();
        units.extend(js_to_string(&pb).unwrap_or_default());
        return Ok(js_values::js::utf16_string(&units));
    }
    let a_big = js_typeof(&pa) == "bigint";
    let b_big = js_typeof(&pb) == "bigint";
    if a_big || b_big {
        if a_big && b_big {
            let parse = |v: &Value| {
                mark(v, "$bigint")
                    .and_then(|x| x.as_str())
                    .and_then(|s| s.parse::<i128>().ok())
            };
            return match (parse(&pa), parse(&pb)) {
                (Some(x), Some(y)) => Ok(json!({ "$bigint": (x + y).to_string() })),
                _ => Ok(json!({ "$bigint": "0" })),
            };
        }
        return Err(
            "TypeError: Cannot mix BigInt and other types, use explicit conversions".into(),
        );
    }
    Ok(js_values::js::number(js_to_number(&pa) + js_to_number(&pb)))
}

// ── domain helpers ───────────────────────────────────────────────────────────

/// UTF-16 units → Rust String (lossy for lone surrogates — the wire cannot
/// carry them in object keys anyway).
fn units_str(u: &[u16]) -> String {
    String::from_utf16_lossy(u)
}

/// JS `ToPropertyKey`: strings stay, numbers → number_to_string, everything
/// else → ToPrimitive→ToString. Returns the key as a UTF-16-lossy String.
fn js_prop_key(v: &Value) -> Result<String, String> {
    match js_typeof(v) {
        "string" => Ok(units_str(&string_units_of(v))),
        "number" => {
            let f = js_values::js::as_number(v).unwrap_or(f64::NAN);
            Ok(js_values::js::number_to_string(f))
        }
        "undefined" => Ok("undefined".into()),
        "object" => {
            if v == &Value::Null {
                return Ok("null".into());
            }
            match marker(v) {
                Some(("$bigint", n)) => Ok(n.as_str().unwrap_or("0").to_string()),
                Some(("$num", _)) => {
                    let f = js_values::js::as_number(v).unwrap_or(f64::NAN);
                    Ok(js_values::js::number_to_string(f))
                }
                _ => Ok(units_str(&js_to_string(v)?)),
            }
        }
        "boolean" => Ok(if v == &Value::Bool(true) {
            "true".into()
        } else {
            "false".into()
        }),
        "bigint" => Ok(match mark(v, "$bigint").and_then(|n| n.as_str()) {
            Some(s) => s.to_string(),
            None => "0".into(),
        }),
        _ => Err("TypeError: Cannot convert a Symbol value to a string".into()),
    }
}

/// `Object.keys(obj)` order: canonical array-index keys ascending, then the
/// remaining string keys in insertion order (preserve_order Map).
fn js_own_keys_ordered(obj: &Value) -> Vec<String> {
    let Value::Object(m) = obj else {
        return Vec::new();
    };
    let mut indexed: Vec<(u64, String)> = Vec::new();
    let mut rest: Vec<String> = Vec::new();
    for k in m.keys() {
        // Canonical array index: ToString(ToUint32(k)) === k && k !== "4294967295"
        if let Ok(n) = k.parse::<u64>()
            && n < u32::MAX as u64
            && n.to_string() == *k
        {
            indexed.push((n, k.clone()));
        } else {
            rest.push(k.clone());
        }
    }
    indexed.sort_by_key(|(n, _)| *n);
    indexed.into_iter().map(|(_, k)| k).chain(rest).collect()
}

/// `state.toolNameMap?.get(name)` — toolNameMap arrives as a `{"$map":[[k,v]]}`
/// marker. SameValueZero on primitives ≈ strict equality + NaN===NaN.
fn map_get(map: &Value, key: &Value) -> Result<Option<Value>, String> {
    let Some((_, pairs)) = marker(map).filter(|(k, _)| *k == "$map") else {
        return Ok(None);
    };
    let Some(arr) = pairs.as_array() else {
        return Ok(None);
    };
    for pair in arr {
        if let Value::Array(kv) = pair
            && kv.len() == 2
        {
            let k = &kv[0];
            let kt = js_typeof(k);
            let et = js_typeof(key);
            let eq = match (kt, et) {
                ("string", "string") => string_units_of(k) == string_units_of(key),
                ("number", "number") => {
                    let (a, b) = (js_values::js::as_number(k), js_values::js::as_number(key));
                    match (a, b) {
                        (Some(x), Some(y)) => x == y || (x.is_nan() && y.is_nan()),
                        _ => false,
                    }
                }
                ("undefined", "undefined") => true,
                ("boolean", "boolean") => k == key,
                ("bigint", "bigint") => mark(k, "$bigint") == mark(key, "$bigint"),
                _ => false,
            };
            if eq {
                return Ok(Some(kv[1].clone()));
            }
        }
    }
    Ok(None)
}

/// Iterate `for (const x of iterable)` — arrays yield items, strings yield
/// code points, $bytes/$buffer (Uint8Array/Buffer) yield byte numbers.
/// Anything else throws V8's `delta.tool_calls is not iterable`.
fn for_of_items(v: &Value) -> Result<Vec<Value>, String> {
    match js_typeof(v) {
        "object" => {
            if v == &Value::Null {
                return Err("delta.tool_calls is not iterable".into());
            }
            if let Value::Array(a) = v {
                return Ok(a.clone());
            }
            if let Some(tag) = marker(v).map(|(k, _)| k)
                && (tag == "$bytes" || tag == "$buffer")
                && let Some(b) = mark(v, tag).and_then(|x| x.as_array())
            {
                return Ok(b
                    .iter()
                    .map(|n| n.as_u64().map(|u| json!(u)).unwrap_or(Value::Null))
                    .collect());
            }
            Err("delta.tool_calls is not iterable".into())
        }
        "string" => {
            let s = units_str(&string_units_of(v));
            Ok(s.chars().map(|c| json!(c.to_string())).collect())
        }
        _ => Err("delta.tool_calls is not iterable".into()),
    }
}

/// Spec-level JSON grammar check — accepts out-of-range numbers that JS
/// parses as ±Infinity but serde_json rejects.
fn json_parse_ok(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0usize;
    fn ws(b: &[u8], i: &mut usize) {
        while *i < b.len() && matches!(b[*i], b' ' | 0x09 | 0x0A | 0x0D) {
            *i += 1;
        }
    }
    fn jstring(b: &[u8], i: &mut usize) -> bool {
        if *i >= b.len() || b[*i] != b'"' {
            return false;
        }
        *i += 1;
        while *i < b.len() {
            match b[*i] {
                b'"' => {
                    *i += 1;
                    return true;
                }
                b'\\' => {
                    *i += 1;
                    if *i >= b.len() {
                        return false;
                    }
                    *i += 1;
                }
                0x00..=0x1F => return false,
                _ => *i += 1,
            }
        }
        false
    }
    fn value(b: &[u8], i: &mut usize) -> bool {
        ws(b, i);
        if *i >= b.len() {
            return false;
        }
        match b[*i] {
            b'{' => {
                *i += 1;
                ws(b, i);
                if *i < b.len() && b[*i] == b'}' {
                    *i += 1;
                    return true;
                }
                loop {
                    ws(b, i);
                    if !jstring(b, i) {
                        return false;
                    }
                    ws(b, i);
                    if *i >= b.len() || b[*i] != b':' {
                        return false;
                    }
                    *i += 1;
                    if !value(b, i) {
                        return false;
                    }
                    ws(b, i);
                    if *i >= b.len() {
                        return false;
                    }
                    if b[*i] == b',' {
                        *i += 1;
                        continue;
                    }
                    if b[*i] == b'}' {
                        *i += 1;
                        return true;
                    }
                    return false;
                }
            }
            b'[' => {
                *i += 1;
                ws(b, i);
                if *i < b.len() && b[*i] == b']' {
                    *i += 1;
                    return true;
                }
                loop {
                    if !value(b, i) {
                        return false;
                    }
                    ws(b, i);
                    if *i >= b.len() {
                        return false;
                    }
                    if b[*i] == b',' {
                        *i += 1;
                        continue;
                    }
                    if b[*i] == b']' {
                        *i += 1;
                        return true;
                    }
                    return false;
                }
            }
            b'"' => jstring(b, i),
            b't' => {
                if b[*i..].starts_with(b"true") {
                    *i += 4;
                    true
                } else {
                    false
                }
            }
            b'f' => {
                if b[*i..].starts_with(b"false") {
                    *i += 5;
                    true
                } else {
                    false
                }
            }
            b'n' => {
                if b[*i..].starts_with(b"null") {
                    *i += 4;
                    true
                } else {
                    false
                }
            }
            _ => {
                // number literal — range ignored (JS accepts 1e999 → Infinity)
                let start = *i;
                if b[*i] == b'-' {
                    *i += 1;
                }
                if *i >= b.len() {
                    return false;
                }
                if b[*i] == b'0' {
                    *i += 1;
                } else if b[*i].is_ascii_digit() {
                    while *i < b.len() && b[*i].is_ascii_digit() {
                        *i += 1;
                    }
                } else {
                    return false;
                }
                if *i < b.len() && b[*i] == b'.' {
                    *i += 1;
                    let ds = *i;
                    while *i < b.len() && b[*i].is_ascii_digit() {
                        *i += 1;
                    }
                    if *i == ds {
                        return false;
                    }
                }
                if *i < b.len() && (b[*i] == b'e' || b[*i] == b'E') {
                    *i += 1;
                    if *i < b.len() && (b[*i] == b'+' || b[*i] == b'-') {
                        *i += 1;
                    }
                    let ds = *i;
                    while *i < b.len() && b[*i].is_ascii_digit() {
                        *i += 1;
                    }
                    if *i == ds {
                        return false;
                    }
                }
                *i > start
            }
        }
    }
    if !value(b, &mut i) {
        return false;
    }
    ws(b, &mut i);
    i == b.len()
}

/// `JSON.parse(text)` → JS value. serde_json covers the common grammar; the
/// only divergence is out-of-range numbers (`1e999` → ±Infinity), handled by
/// a placeholder pass that emits `$num` markers.
fn js_json_parse(text: &str) -> Result<Value, String> {
    // Depth cap before serde_json (workspace-wide unbounded_depth):
    // V8 JSON.parse throws past its stack limit, so a client string
    // of 100k brackets (e.g. tool-call arguments) must error here,
    // not overflow the stack in the parser / Value drop.
    if openproxy_core::json_depth::check_json_depth(text.as_bytes()).is_err() {
        return Err("SyntaxError: Unexpected token in JSON".to_string());
    }
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        return Ok(v);
    }
    if !json_parse_ok(text) {
        return Err("SyntaxError: Unexpected token in JSON".to_string());
    }
    let (masked, repl) = mask_overflow_numbers(text);
    let mut v: Value = serde_json::from_str(&masked)
        .map_err(|_| "SyntaxError: Unexpected token in JSON".to_string())?;
    restore_overflow(&mut v, &repl);
    Ok(v)
}

/// Replace numeric literals that overflow f64 with string placeholders;
/// returns (masked_text, [(placeholder, is_neg)]).
fn mask_overflow_numbers(text: &str) -> (String, Vec<(String, bool)>) {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut repl: Vec<(String, bool)> = Vec::new();
    let mut i = 0usize;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if in_str {
            if c == b'\\' && i + 1 < b.len() {
                out.push(c as char);
                out.push(b[i + 1] as char);
                i += 2;
                continue;
            }
            out.push(c as char);
            if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
            continue;
        }
        let prev_ok = i == 0
            || matches!(
                b[i - 1],
                b' ' | 0x09 | 0x0a | 0x0d | b'{' | b'[' | b',' | b':'
            );
        if (c == b'-' || c.is_ascii_digit()) && prev_ok {
            let start = i;
            let mut j = i;
            if b[j] == b'-' {
                j += 1;
            }
            while j < b.len() && (b[j].is_ascii_digit() || b[j] == b'.') {
                j += 1;
            }
            if j < b.len() && (b[j] == b'e' || b[j] == b'E') {
                j += 1;
                if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
                    j += 1;
                }
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
            }
            let lit = &text[start..j];
            match lit.parse::<f64>() {
                Ok(f) if f.is_finite() => out.push_str(lit),
                Ok(_) => {
                    let idx = repl.len();
                    let ph = format!("__RA_OVF_{}__", idx);
                    out.push('"');
                    out.push_str(&ph);
                    out.push('"');
                    repl.push((ph, lit.starts_with('-')));
                }
                Err(_) => out.push_str(lit),
            }
            i = j;
            continue;
        }
        out.push(c as char);
        i += 1;
    }
    (out, repl)
}

fn restore_overflow(v: &mut Value, repl: &[(String, bool)]) {
    match v {
        Value::String(s) => {
            for (ph, neg) in repl {
                if s == ph {
                    *v = js_values::js::number(if *neg {
                        f64::NEG_INFINITY
                    } else {
                        f64::INFINITY
                    });
                    return;
                }
            }
        }
        Value::Array(a) => {
            for x in a.iter_mut() {
                restore_overflow(x, repl);
            }
        }
        Value::Object(m) => {
            for (_, x) in m.iter_mut() {
                restore_overflow(x, repl);
            }
        }
        _ => {}
    }
}

/// `reasonMap[finishReason]` — plain object literal: own keys are the four
/// finish strings; anything else falls through to Object.prototype members
/// (`toString`, `constructor`, `__proto__`, …). Function-valued members
/// cannot cross the wire — emitted as `$undefined` (JSON.stringify drops
/// function props identically); `__proto__` → Object.prototype → `{}`.
fn reason_map_get(finish: &Value) -> Result<Value, String> {
    let key = js_prop_key(finish)?;
    match key.as_str() {
        "stop" => return Ok(json!("STOP")),
        "length" => return Ok(json!("MAX_TOKENS")),
        "tool_calls" => return Ok(json!("STOP")),
        "content_filter" => return Ok(json!("SAFETY")),
        _ => {}
    }
    const PROTO_FNS: [&str; 11] = [
        "constructor",
        "hasOwnProperty",
        "isPrototypeOf",
        "propertyIsEnumerable",
        "toLocaleString",
        "toString",
        "valueOf",
        "__defineGetter__",
        "__defineSetter__",
        "__lookupGetter__",
        "__lookupSetter__",
    ];
    if PROTO_FNS.contains(&key.as_str()) {
        return Ok(js_values::js::undefined());
    }
    if key == "__proto__" {
        return Ok(json!({}));
    }
    Ok(json!("STOP"))
}

// ── property access helpers ──────────────────────────────────────────────────

/// `v[key]` read for arbitrary key strings — arrays/strings/typed arrays
/// index, objects look up own props, primitives box to undefined, nullish
/// throws the V8 TypeError.
fn index_read(v: &Value, key: &str) -> Result<Option<Value>, String> {
    match js_typeof(v) {
        "undefined" => Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{key}')"
        )),
        "object" => {
            if v == &Value::Null {
                return Err(format!(
                    "TypeError: Cannot read properties of null (reading '{key}')"
                ));
            }
            if let Value::Array(a) = v {
                if let Ok(n) = key.parse::<usize>()
                    && n.to_string() == key
                {
                    return Ok(a.get(n).cloned());
                }
                return Ok(None);
            }
            if let Value::Object(m) = v {
                if marker(v).map(|(k, _)| k) == Some("$map") {
                    return Ok(None);
                }
                return Ok(m.get(key).cloned());
            }
            // $bytes/$buffer: typed-array index read
            if let Some(tag) = marker(v).map(|(k, _)| k)
                && (tag == "$bytes" || tag == "$buffer")
                && let Ok(n) = key.parse::<usize>()
                && let Some(b) = mark(v, tag).and_then(|x| x.as_array())
            {
                return Ok(b.get(n).cloned());
            }
            Ok(None)
        }
        "string" => {
            // string[key]: canonical index → UTF-16 code unit as 1-char string
            let units = string_units_of(v);
            if let Ok(n) = key.parse::<usize>()
                && n.to_string() == key
                && n < units.len()
            {
                let u = [units[n]];
                return Ok(Some(val_of(&u)));
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// `obj[key] = val` — strict-mode semantics: primitives throw
/// `Cannot create property`, nullish throws `Cannot set properties`.
fn index_write(v: &mut Value, key: &str, val: Value) -> Result<(), String> {
    match js_typeof(v) {
        "undefined" => Err(format!(
            "TypeError: Cannot set properties of undefined (setting '{key}')"
        )),
        "object" => {
            if v == &Value::Null {
                return Err(format!(
                    "TypeError: Cannot set properties of null (setting '{key}')"
                ));
            }
            match v {
                Value::Object(m) => {
                    if m.len() == 1 && m.contains_key("$map") {
                        // expando on a Map — not representable; JS allows it but
                        // it is invisible to JSON.stringify(state). No-op.
                        return Ok(());
                    }
                    js_set(m, key, val);
                    Ok(())
                }
                Value::Array(a) => {
                    if let Ok(n) = key.parse::<usize>()
                        && n.to_string() == key
                    {
                        while a.len() <= n {
                            a.push(Value::Null);
                        }
                        a[n] = val;
                        return Ok(());
                    }
                    // named prop on array — invisible to JSON; no-op (see $map)
                    Ok(())
                }
                _ => Ok(()), // other markers: treat as opaque objects
            }
        }
        "string" => {
            let is_idx = key
                .parse::<usize>()
                .map(|n| n.to_string() == key)
                .unwrap_or(false);
            if is_idx {
                Err(format!(
                    "TypeError: Cannot assign to read only property '{key}' of string '{}'",
                    units_str(&string_units_of(v))
                ))
            } else {
                Err(format!(
                    "TypeError: Cannot create property '{key}' on string '{}'",
                    units_str(&string_units_of(v))
                ))
            }
        }
        other => {
            let disp = js_to_string(v).map(|u| units_str(&u)).unwrap_or_default();
            Err(format!(
                "TypeError: Cannot create property '{key}' on {other} '{disp}'"
            ))
        }
    }
}

/// `state[key] = val` on the root state param.
fn state_assign(state: &mut Value, key: &str, val: Value) -> Result<(), String> {
    index_write(state, key, val)
}

/// Mutable access to `state._toolCallAccum` (top-level object prop).
fn tool_call_accum_mut(state: &mut Value) -> Result<&mut Value, String> {
    match state {
        Value::Object(m) => Ok(m
            .entry("_toolCallAccum".to_string())
            .or_insert_with(|| json!({}))),
        _ => Err("TypeError: state is not an object".to_string()),
    }
}

/// `Object.keys(v)` — nullish throws, primitives give [] or string indices.
fn js_object_keys(v: &Value) -> Result<Vec<String>, String> {
    match js_typeof(v) {
        "undefined" => Err("TypeError: Cannot convert undefined or null to object".to_string()),
        "object" => {
            if v == &Value::Null {
                return Err("TypeError: Cannot convert undefined or null to object".to_string());
            }
            if let Value::Object(_) = v {
                if marker(v).map(|(k, _)| k) == Some("$map") {
                    return Ok(Vec::new()); // Map has no own enumerable string keys
                }
                return Ok(js_own_keys_ordered(v));
            }
            if let Value::Array(a) = v {
                let mut keys: Vec<String> = (0..a.len()).map(|i| i.to_string()).collect();
                // named props on arrays can't cross the wire — indices only
                keys.shrink_to_fit();
                return Ok(keys);
            }
            Ok(Vec::new())
        }
        "string" => Ok((0..string_units_of(v).len())
            .map(|i| i.to_string())
            .collect()),
        _ => Ok(Vec::new()),
    }
}

/// `a?.b` — nullish → undefined; otherwise a normal prop read (never throws
/// for the nullish-guarded receiver).
fn opt_read(v: &Value, key: &str) -> Result<Option<Value>, String> {
    if loose_nullish(v) {
        return Ok(None);
    }
    Ok(js_prop_read(v, key)?.cloned())
}

/// `a?.[0]` — index variant of the optional chain.
fn opt_index0(v: &Value) -> Result<Option<Value>, String> {
    if loose_nullish(v) {
        return Ok(None);
    }
    index_read(v, "0")
}

// ── JSON.stringify (from responsesapi-rs) ──

fn js_number_value(v: &Value) -> f64 {
    match marker(v) {
        Some(("$num", n)) => match n.as_str() {
            Some("NaN") => f64::NAN,
            Some("Infinity") => f64::INFINITY,
            Some("-Infinity") => f64::NEG_INFINITY,
            Some("-0") => -0.0,
            Some(s) => s.parse::<f64>().unwrap_or(f64::NAN),
            None => f64::NAN,
        },
        _ => v.as_f64().unwrap_or(f64::NAN),
    }
}

/// JSON string literal quoting of UTF-16 units: `"`/`\` escaped, control
/// chars use short escapes where JS does, other <0x20 and lone surrogates
/// become `\uXXXX`.
fn json_quote_str(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len() + 2);
    out.push(0x22); // "
    let mut i = 0usize;
    while i < units.len() {
        let u = units[i];
        // valid surrogate pair → emit both raw (well-formed scalar)
        if (0xD800..=0xDBFF).contains(&u)
            && i + 1 < units.len()
            && (0xDC00..=0xDFFF).contains(&units[i + 1])
        {
            out.push(u);
            out.push(units[i + 1]);
            i += 2;
            continue;
        }
        match u {
            0x22 => out.extend_from_slice(&[0x5C, 0x22]),
            0x5C => out.extend_from_slice(&[0x5C, 0x5C]),
            0x08 => out.extend_from_slice(&[0x5C, b'b' as u16]),
            0x09 => out.extend_from_slice(&[0x5C, b't' as u16]),
            0x0A => out.extend_from_slice(&[0x5C, b'n' as u16]),
            0x0C => out.extend_from_slice(&[0x5C, b'f' as u16]),
            0x0D => out.extend_from_slice(&[0x5C, b'r' as u16]),
            c if c < 0x20 => {
                out.extend_from_slice(&[0x5C, b'u' as u16]);
                let h = format!("{:04x}", c);
                out.extend(h.encode_utf16());
            }
            // lone surrogate → \uXXXX escape (JSON.stringify behavior)
            c if (0xD800..=0xDFFF).contains(&c) => {
                out.extend_from_slice(&[0x5C, b'u' as u16]);
                let h = format!("{:04x}", c);
                out.extend(h.encode_utf16());
            }
            c => out.push(c),
        }
        i += 1;
    }
    out.push(0x22);
    out
}

/// `JSON.stringify` array body: elements that stringify to `undefined`
/// become `null`.
fn json_stringify_array(a: &[Value]) -> Result<Vec<u16>, String> {
    let mut inner = String::from("[");
    for (i, it) in a.iter().enumerate() {
        if i > 0 {
            inner.push(',');
        }
        match js_json_stringify(it)? {
            Some(s) => inner.push_str(&units_str(&s)),
            None => inner.push_str("null"),
        }
    }
    inner.push(']');
    Ok(u16s(&inner))
}

/// `JSON.stringify(value)` → Ok(Some(units)) | Ok(None) (undefined) |
/// Err (throw). Mirrors V8 semantics for the wire value domain.
fn js_json_stringify(v: &Value) -> Result<Option<Vec<u16>>, String> {
    match js_typeof(v) {
        "undefined" => Ok(None),
        "object" => {
            if v == &Value::Null {
                return Ok(Some(u16s("null")));
            }
            match marker(v) {
                Some(("$date", d)) => {
                    // Date.prototype.toJSON → toISOString or null
                    if let Some(s) = d.as_str() {
                        if s == "Invalid" {
                            return Ok(Some(u16s("null")));
                        }
                        return Ok(Some(json_quote_str(&u16s(s))));
                    }
                    Ok(Some(u16s("null")))
                }
                Some(("$map", _)) | Some(("$set", _)) => Ok(Some(u16s("{}"))),
                Some(("$bytes", arr)) | Some(("$buffer", arr)) => {
                    let is_buffer = marker(v).map(|m| m.0) == Some("$buffer");
                    if let Value::Array(items) = arr {
                        if is_buffer {
                            // Buffer → {"type":"Buffer","data":[...]}
                            let data = json_stringify_array(items)?;
                            let mut inner = String::from("{\"type\":\"Buffer\",\"data\":");
                            inner.push_str(&units_str(&data));
                            inner.push('}');
                            Ok(Some(u16s(&inner)))
                        } else {
                            // Uint8Array → {"0":b,...}
                            let mut inner = String::from("{");
                            for (i, it) in items.iter().enumerate() {
                                if i > 0 {
                                    inner.push(',');
                                }
                                inner.push('"');
                                inner.push_str(&i.to_string());
                                inner.push_str("\":");
                                match js_json_stringify(it)? {
                                    Some(s) => inner.push_str(&units_str(&s)),
                                    None => inner.push_str("null"),
                                }
                            }
                            inner.push('}');
                            Ok(Some(u16s(&inner)))
                        }
                    } else {
                        Ok(Some(u16s("{}")))
                    }
                }
                _ => {
                    if let Value::Array(a) = v {
                        return json_stringify_array(a).map(Some);
                    }
                    if let Value::Object(m) = v {
                        let mut parts: Vec<String> = Vec::new();
                        for (k, val) in m {
                            // JSON.stringify skips undefined-valued props
                            if js_typeof(val) == "undefined" {
                                continue;
                            }
                            let sv = js_json_stringify(val)?;
                            let Some(s) = sv else { continue };
                            let keyq = json_quote_str(&u16s(k));
                            let mut piece = units_str(&keyq);
                            piece.push(':');
                            piece.push_str(&units_str(&s));
                            parts.push(piece);
                        }
                        return Ok(Some(u16s(&format!("{{{}}}", parts.join(",")))));
                    }
                    Ok(Some(u16s("{}")))
                }
            }
        }
        "boolean" => Ok(Some(u16s(if v == &Value::Bool(true) {
            "true"
        } else {
            "false"
        }))),
        "number" => {
            let f = js_number_value(v);
            if !f.is_finite() {
                return Ok(Some(u16s("null")));
            }
            Ok(Some(u16s(&js_values::js::number_to_string(f))))
        }
        "string" => Ok(Some(json_quote_str(&string_units_of(v)))),
        "bigint" => Err("TypeError: Do not know how to serialize a BigInt".into()),
        _ => Err("TypeError: JSON.stringify failed".into()),
    }
}

// ── array-state normalization (from openai-to-antigravity) ──

fn array_state_to_object(v: Value) -> Value {
    if let Value::Array(a) = v {
        let m: Map<String, Value> = a
            .into_iter()
            .enumerate()
            .map(|(i, x)| (i.to_string(), x))
            .collect();
        Value::Object(m)
    } else {
        v
    }
}

fn object_state_to_array(v: Value) -> Value {
    if let Value::Object(m) = v {
        // canonical array-index keys ascending → elements; holes → null;
        // named props (_toolCallAccum etc.) are JSON-invisible → dropped.
        let mut keyed: Vec<(u64, Value)> = Vec::new();
        for (k, val) in m {
            if let Ok(n) = k.parse::<u64>()
                && n < u32::MAX as u64
                && n.to_string() == k
            {
                keyed.push((n, val));
            }
        }
        keyed.sort_by_key(|(n, _)| *n);
        let mut out: Vec<Value> = Vec::new();
        let mut expect = 0u64;
        for (n, val) in keyed {
            while expect < n {
                out.push(Value::Null);
                expect += 1;
            }
            out.push(val);
            expect = n + 1;
        }
        Value::Array(out)
    } else {
        v
    }
}
/// Optional-chain read `v?.key`: nullish receiver → absent (no throw);
/// primitives box → absent; otherwise own-prop read.
fn opt_chain_read<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    if loose_nullish(v) {
        return Ok(None);
    }
    js_prop_read(v, key)
}

// ── gemini-to-openai domain ─────────────────────────────────────────────────

/// `entropy.now` — read eagerly like the oracle's argument evaluation:
/// throws on null/undefined entropy; absent → `undefined`.
fn entropy_now(entropy: &Value) -> Result<Value, String> {
    Ok(js_prop_read(entropy, "now")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

/// Template-literal `${now}` → JS ToString of the raw value.
fn now_string(now: &Value) -> Result<String, String> {
    Ok(units_str(&js_to_string(now)?))
}

fn chatcmpl_id(state: &Value) -> Result<Value, String> {
    let mid = js_prop_read(state, "messageId")?.cloned();
    let mid = mid.unwrap_or_else(js_values::js::undefined);
    Ok(val_of_str(&format!(
        "chatcmpl-{}",
        units_str(&js_to_string(&mid)?)
    )))
}

fn created_seconds(now: &Value) -> Value {
    js_values::js::number((js_to_number(now) / 1000.0).floor())
}

fn msg_id(now: &Value) -> Result<Value, String> {
    Ok(val_of_str(&format!("msg_{}", now_string(now)?)))
}

/// `n(v)` from concerns/usage.js: `typeof v === "number" ? v : 0`.
fn usage_n(v: Option<&Value>) -> f64 {
    match v {
        Some(x) if js_typeof(x) == "number" => js_values::js::as_number(x).unwrap_or(0.0),
        _ => 0.0,
    }
}

/// concerns `prop()`: own-prop read on plain objects only.
fn usage_prop<'a>(raw: &'a Value, key: &str) -> Option<&'a Value> {
    match raw {
        Value::Object(m) => m.get(key).filter(|x| !js_values::js::is_undefined(x)),
        _ => None,
    }
}

fn f64_json(f: f64) -> Value {
    serde_json::Number::from_f64(f)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}
/// `buildChunk({id,created,model}, delta, finishReason)`.
fn build_chunk(id: &Value, created: &Value, model: &Value, delta: Value, finish: Value) -> Value {
    let mut o = Map::new();
    js_set(&mut o, "id", id.clone());
    js_set(&mut o, "object", val_of_str("chat.completion.chunk"));
    js_set(&mut o, "created", created.clone());
    js_set(&mut o, "model", model.clone());
    let mut choice = Map::new();
    js_set(&mut choice, "index", js_values::js::number(0.0));
    js_set(&mut choice, "delta", delta);
    js_set(&mut choice, "finish_reason", finish);
    js_set(&mut o, "choices", Value::Array(vec![Value::Object(choice)]));
    Value::Object(o)
}
// ── openai-to-claude-response domain ────────────────────────────────────────
// response/openai-to-claude.js — openaiToClaudeResponse(chunk, state).
// Staged: (chunk, state, entropy{now}) -> {response, state}.

fn oc_read(v: &Value, key: &str) -> Result<Value, String> {
    Ok(js_prop_read(v, key)?
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

/// `v?.key` — nullish short-circuits to undefined WITHOUT the prop-read
/// TypeError; primitives box to undefined.
fn oc_opt_read(v: &Value, key: &str) -> Result<Value, String> {
    if v.is_null() || js_values::js::is_undefined(v) {
        return Ok(js_values::js::undefined());
    }
    oc_read(v, key)
}

fn oc_or(a: Value, b: Value) -> Value {
    if js_truthy(&a) { a } else { b }
}

fn u16s_of(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn oc_str_eq(v: &Value, s: &str) -> bool {
    js_typeof(v) == "string" && string_units_of(v) == u16s_of(s)
}

// ── Map/Set marker helpers ($map / $set) ────────────────────────────────────

fn oc_is_map(v: &Value) -> bool {
    matches!(marker(v), Some(("$map", _)))
}

fn oc_is_set(v: &Value) -> bool {
    matches!(marker(v), Some(("$set", _)))
}

fn oc_map_pairs(m: &Value) -> Result<&Vec<Value>, String> {
    if let Some(Value::Array(e)) = m.get("$map") {
        Ok(e)
    } else {
        Err("TypeError: not a Map".into())
    }
}

fn oc_set_items(s: &Value) -> Result<&Vec<Value>, String> {
    if let Some(Value::Array(e)) = s.get("$set") {
        Ok(e)
    } else {
        Err("TypeError: not a Set".into())
    }
}

// SameValueZero — Map/Set key equality.
fn oc_svz(a: &Value, b: &Value) -> bool {
    if js_values::js::is_undefined(a) && js_values::js::is_undefined(b) {
        return true;
    }
    let (ta, tb) = (js_typeof(a), js_typeof(b));
    if ta != tb {
        return false;
    }
    match ta {
        "number" => {
            let x = js_number_value(a);
            let y = js_number_value(b);
            if x.is_nan() && y.is_nan() {
                true
            } else {
                x == y
            }
        }
        "string" => string_units_of(a) == string_units_of(b),
        "bigint" => serde_json::to_string(a).ok() == serde_json::to_string(b).ok(),
        "boolean" => a == b,
        "undefined" => true,
        "object" => {
            if a.is_null() || b.is_null() {
                a.is_null() && b.is_null()
            } else {
                serde_json::to_string(a).ok() == serde_json::to_string(b).ok()
            }
        }
        _ => false,
    }
}

// `state.toolCalls` receiver check for `.has`/`.get`/`.set` — faithful V8
// ladder: nullish receiver reads the method name; non-Map (except Set.has)
// reports "state.toolCalls.METHOD is not a function".
fn oc_tc_recv(state: &Value, method: &str) -> Result<Value, String> {
    let tc = oc_read(state, "toolCalls")?;
    if js_values::js::is_undefined(&tc) {
        return Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{method}')"
        ));
    }
    if tc.is_null() {
        return Err(format!(
            "TypeError: Cannot read properties of null (reading '{method}')"
        ));
    }
    let ok = oc_is_map(&tc) || (oc_is_set(&tc) && method == "has");
    if !ok {
        return Err(format!(
            "TypeError: state.toolCalls.{method} is not a function"
        ));
    }
    Ok(tc)
}

fn oc_map_lookup(m: &Value, key: &Value) -> Result<Option<Value>, String> {
    for pair in oc_map_pairs(m)? {
        if let Value::Array(p) = pair
            && p.len() == 2
            && oc_svz(&p[0], key)
        {
            return Ok(Some(p[1].clone()));
        }
    }
    Ok(None)
}

// Shared $map replace-or-append. `expr` is the call-site source text for
// the (unreachable-here) not-a-function error.
fn oc_map_assign(m: &mut Value, key: Value, val: Value, expr: &str) -> Result<(), String> {
    let Value::Object(obj) = m else {
        return Err(format!("TypeError: {expr} is not a function"));
    };
    let Some(arr) = obj.get_mut("$map").and_then(Value::as_array_mut) else {
        return Err(format!("TypeError: {expr} is not a function"));
    };
    for pair in arr.iter_mut() {
        if let Value::Array(p) = pair
            && p.len() == 2
            && oc_svz(&p[0], &key)
        {
            p[1] = val;
            return Ok(());
        }
    }
    arr.push(Value::Array(vec![key, val]));
    Ok(())
}

// `state.toolCalls.set(idx, v)` — clone-modify-write-back.
fn oc_tc_set(state: &mut Value, key: Value, val: Value) -> Result<(), String> {
    let mut tc = oc_tc_recv(state, "set")?;
    oc_map_assign(&mut tc, key, val, "state.toolCalls.set")?;
    index_write(state, "toolCalls", tc)
}

// `state.toolCalls.get(idx)` -> Value|undefined (throws on non-Map).
fn oc_tc_get(state: &Value, key: &Value) -> Result<Value, String> {
    let tc = oc_tc_recv(state, "get")?;
    if oc_is_set(&tc) {
        return Err("TypeError: state.toolCalls.get is not a function".into());
    }
    Ok(oc_map_lookup(&tc, key)?.unwrap_or_else(js_values::js::undefined))
}

// `state.toolCalls.has(idx)` -> bool.
fn oc_tc_has(state: &Value, key: &Value) -> Result<bool, String> {
    let tc = oc_tc_recv(state, "has")?;
    if oc_is_set(&tc) {
        for item in oc_set_items(&tc)? {
            if oc_svz(item, key) {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    Ok(oc_map_lookup(&tc, key)?.is_some())
}

// `state.toolArgBuffers.get(idx)` — no `?.`; caller guarantees truthy.
fn oc_tab_get(state: &Value, idx: &Value) -> Result<Value, String> {
    let tb = oc_read(state, "toolArgBuffers")?;
    if js_values::js::is_undefined(&tb) {
        return Err("TypeError: Cannot read properties of undefined (reading 'get')".into());
    }
    if tb.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'get')".into());
    }
    if !oc_is_map(&tb) {
        return Err("TypeError: state.toolArgBuffers.get is not a function".into());
    }
    Ok(oc_map_lookup(&tb, idx)?.unwrap_or_else(js_values::js::undefined))
}

// `state.toolArgBuffers?.get(idx)` — nullish short-circuits to undefined.
fn oc_tab_opt_get(state: &Value, idx: &Value) -> Result<Value, String> {
    let tb = oc_read(state, "toolArgBuffers")?;
    if tb.is_null() || js_values::js::is_undefined(&tb) {
        return Ok(js_values::js::undefined());
    }
    if !oc_is_map(&tb) {
        return Err("TypeError: state.toolArgBuffers?.get is not a function".into());
    }
    Ok(oc_map_lookup(&tb, idx)?.unwrap_or_else(js_values::js::undefined))
}

// `state.toolArgBuffers.set(idx, v)` — clone-modify-write-back.
fn oc_tab_set(state: &mut Value, idx: Value, val: Value) -> Result<(), String> {
    let mut tb = oc_read(state, "toolArgBuffers")?;
    if js_values::js::is_undefined(&tb) {
        return Err("TypeError: Cannot read properties of undefined (reading 'set')".into());
    }
    if tb.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'set')".into());
    }
    if !oc_is_map(&tb) {
        return Err("TypeError: state.toolArgBuffers.set is not a function".into());
    }
    oc_map_assign(&mut tb, idx, val, "state.toolArgBuffers.set")?;
    index_write(state, "toolArgBuffers", tb)
}

// `state.toolArgBuffers = new Map()` — write an empty $map marker.
fn oc_tab_init(state: &mut Value) -> Result<(), String> {
    index_write(state, "toolArgBuffers", serde_json::json!({ "$map": [] }))
}

// ── for..of iteration ────────────────────────────────────────────────────────

/// `for (const x of v)` — yields item Values. Array→items, String→code
/// points, $map→[k,v] pair arrays, $set→items; everything else throws
/// "EXPR is not iterable" (V8 prints the member expression for
/// `for..of state.toolCalls` / `delta.tool_calls`).
fn oc_iterate(v: &Value, expr: &str) -> Result<Vec<Value>, String> {
    match js_typeof(v) {
        "object" => {
            if v.is_null() {
                return Err(format!("TypeError: {expr} is not iterable"));
            }
            if let Value::Array(a) = v {
                return Ok(a.clone());
            }
            if oc_is_map(v) {
                return Ok(oc_map_pairs(v)?
                    .iter()
                    .filter_map(|p| {
                        if let Value::Array(pair) = p {
                            Some(Value::Array(pair.clone()))
                        } else {
                            None
                        }
                    })
                    .collect());
            }
            if oc_is_set(v) {
                return Ok(oc_set_items(v)?.clone());
            }
            Err(format!("TypeError: {expr} is not iterable"))
        }
        "string" => {
            // JS string iteration yields code points.
            let s = units_str(&string_units_of(v));
            Ok(s.chars().map(|c| val_of_str(&c.to_string())).collect())
        }
        _ => Err(format!("TypeError: {expr} is not iterable")),
    }
}

/// V8's iterable-error value display for destructure targets.
fn oc_iter_err_display(v: &Value) -> String {
    match js_typeof(v) {
        "object" if !v.is_null() => "{}".to_string(),
        "undefined" => "undefined".to_string(),
        _ => units_str(&js_to_string(v).unwrap_or_default()),
    }
}

/// `const [a, b] = item` — destructure one iterable item (first two yields).
fn oc_destructure(item: &Value, forof_label: &str) -> Result<(Value, Value), String> {
    let it: Vec<Value> = match js_typeof(item) {
        "object" => {
            if item.is_null() {
                return Err(format!("TypeError: {} is not iterable", forof_label));
            }
            if let Value::Array(a) = item {
                a.clone()
            } else if oc_is_map(item) {
                oc_map_pairs(item)?
                    .iter()
                    .filter_map(|p| {
                        if let Value::Array(pair) = p {
                            Some(Value::Array(pair.clone()))
                        } else {
                            None
                        }
                    })
                    .collect()
            } else if oc_is_set(item) {
                oc_set_items(item)?.clone()
            } else {
                return Err(format!("TypeError: {} is not iterable", forof_label));
            }
        }
        "string" => {
            let s = units_str(&string_units_of(item));
            s.chars().map(|c| val_of_str(&c.to_string())).collect()
        }
        _ => {
            return Err(format!("TypeError: {} is not iterable", forof_label));
        }
    };
    let a = it.first().cloned().unwrap_or_else(js_values::js::undefined);
    let b = it.get(1).cloned().unwrap_or_else(js_values::js::undefined);
    Ok((a, b))
}

// ── inlined concerns ────────────────────────────────────────────────────────

/// `fromOpenAIFinish(reason, "claude")`.
fn oc_from_openai_finish(reason: &Value) -> Value {
    if oc_str_eq(reason, "stop") {
        val_of_str("end_turn")
    } else if oc_str_eq(reason, "length") {
        val_of_str("max_tokens")
    } else if oc_str_eq(reason, "tool_calls") {
        val_of_str("tool_use")
    } else if oc_str_eq(reason, "content_filter") {
        val_of_str("refusal")
    } else {
        val_of_str("end_turn")
    }
}

/// `extractReasoningText(delta)` — verbatim.
fn oc_extract_reasoning(delta: &Value) -> Result<Value, String> {
    if !js_truthy(delta) || js_typeof(delta) != "object" {
        return Ok(val_of_str(""));
    }
    let rc = oc_read(delta, "reasoning_content")?;
    if js_typeof(&rc) == "string" && js_truthy(&rc) {
        return Ok(rc);
    }
    let r = oc_read(delta, "reasoning")?;
    if js_typeof(&r) == "string" && js_truthy(&r) {
        return Ok(r);
    }
    let details = oc_read(delta, "reasoning_details")?;
    if let Value::Array(items) = &details {
        let mut out = String::new();
        for d in items {
            if js_typeof(d) == "string" {
                out.push_str(&units_str(&string_units_of(d)));
            } else {
                // d?.text || d?.content || "" — optional chains, no throw on null
                let t = oc_opt_read(d, "text")?;
                let c = if js_truthy(&t) {
                    t
                } else {
                    oc_opt_read(d, "content")?
                };
                let c = oc_or(c, val_of_str(""));
                out.push_str(&units_str(&js_to_string(&c)?));
            }
        }
        return Ok(js_values::js::utf16_string(&u16s_of(&out)));
    }
    Ok(val_of_str(""))
}

// ── sanitize helpers ────────────────────────────────────────────────────────

fn oc_digits_only(units: &[u16]) -> bool {
    !units.is_empty() && units.iter().all(|u| (48..=57).contains(u))
}

fn oc_signed_digits_only(units: &[u16]) -> bool {
    // /^-?\d+$/
    let u = if units.first() == Some(&45) {
        &units[1..]
    } else {
        units
    };
    oc_digits_only(u)
}

fn oc_pages_arg_ok(units: &[u16]) -> bool {
    // /^\d+(?:-\d+)?$/
    let s = units_str(units);
    let mut parts = s.split('-');
    let a = parts.next().unwrap_or("");
    let b = parts.next();
    if parts.next().is_some() {
        return false;
    }
    if a.is_empty() || !a.bytes().all(|c| c.is_ascii_digit()) {
        return false;
    }
    match b {
        None => true,
        Some(x) => !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit()),
    }
}

/// `isValidPdfPagesArg(filePath, pages)`.
fn oc_valid_pdf_pages(file_path: &Value, pages: &Value) -> bool {
    if js_typeof(file_path) != "string" {
        return false;
    }
    let fp = units_str(&string_units_of(file_path)).to_lowercase();
    if !fp.ends_with(".pdf") {
        return false;
    }
    if js_typeof(pages) != "string" {
        return false;
    }
    oc_pages_arg_ok(&string_units_of(pages))
}

/// `delete obj.key` — object removes; primitives throw (unreachable from
/// sanitizeReadArgs since `"pages" in` guards, kept faithful anyway).
fn oc_delete(obj: &mut Value, key: &str) -> Result<(), String> {
    if let Value::Object(m) = obj {
        m.remove(key);
        return Ok(());
    }
    Err(format!(
        "TypeError: Cannot delete property '{key}' of {}",
        oc_iter_err_display(obj)
    ))
}

/// JS `in` — own-or-prototype key check. JSON.parse objects carry only own
/// data props over the wire; Object.prototype members still count.
fn oc_in(obj: &Value, key: &str) -> Result<bool, String> {
    if let Value::Array(_) = obj {
        // "pages" is never an Array index/proto member for this call site.
        return Ok(false);
    }
    if let Value::Object(m) = obj {
        if m.contains_key(key) {
            return Ok(true);
        }
        const PROTO: [&str; 12] = [
            "constructor",
            "toString",
            "toLocaleString",
            "valueOf",
            "hasOwnProperty",
            "isPrototypeOf",
            "propertyIsEnumerable",
            "__proto__",
            "__defineGetter__",
            "__defineSetter__",
            "__lookupGetter__",
            "__lookupSetter__",
        ];
        return Ok(PROTO.contains(&key));
    }
    Err(format!(
        "TypeError: Cannot use 'in' operator to search for '{key}' in {}",
        oc_iter_err_display(obj)
    ))
}

/// `sanitizeReadArgs(args)` — mutates the parsed object in place. Any throw
/// propagates to sanitizeToolArgs' catch.
fn oc_sanitize_read_args(args: &mut Value) -> Result<(), String> {
    // limit: string matching /^\d+$/ -> Number
    let limit = index_read(args, "limit")?.unwrap_or_else(js_values::js::undefined);
    if js_typeof(&limit) == "string" {
        let u = string_units_of(&limit);
        if oc_digits_only(&u) {
            let n = units_str(&u).parse::<f64>().unwrap_or(f64::INFINITY);
            index_write(args, "limit", js_values::js::number(n))?;
        }
    }
    // offset: string matching /^-?\d+$/ -> Number
    let offset = index_read(args, "offset")?.unwrap_or_else(js_values::js::undefined);
    if js_typeof(&offset) == "string" {
        let u = string_units_of(&offset);
        if oc_signed_digits_only(&u) {
            let n = units_str(&u).parse::<f64>().unwrap_or(f64::INFINITY);
            index_write(args, "offset", js_values::js::number(n))?;
        }
    }
    // clamp limit — fresh reads like JS
    let limit = index_read(args, "limit")?.unwrap_or_else(js_values::js::undefined);
    if js_typeof(&limit) == "number" {
        if js_number_value(&limit) > 2000.0 {
            index_write(args, "limit", js_values::js::number(2000.0))?;
        }
        let limit = index_read(args, "limit")?.unwrap_or_else(js_values::js::undefined);
        if js_typeof(&limit) == "number" && js_number_value(&limit) < 1.0 {
            oc_delete(args, "limit")?;
        }
    }
    // clamp offset
    let offset = index_read(args, "offset")?.unwrap_or_else(js_values::js::undefined);
    if js_typeof(&offset) == "number" && js_number_value(&offset) < 0.0 {
        index_write(args, "offset", js_values::js::number(0.0))?;
    }
    // `"pages" in args` — throws on primitives (caught upstream -> argsJson)
    if oc_in(args, "pages")? {
        let fp = index_read(args, "file_path")?.unwrap_or_else(js_values::js::undefined);
        let pg = index_read(args, "pages")?.unwrap_or_else(js_values::js::undefined);
        if !oc_valid_pdf_pages(&fp, &pg) {
            oc_delete(args, "pages")?;
        }
    }
    Ok(())
}

fn oc_starts_with(units: &[u16], prefix: &[u16]) -> bool {
    units.len() >= prefix.len() && &units[..prefix.len()] == prefix
}

/// `sanitizeToolArgs(toolName, argsJson)` — sanitized JSON string, or the
/// original argsJson on ANY failure (faithful try/catch).
fn oc_sanitize_tool_args(tool_name: &Value, args_json: &Value) -> Result<Value, String> {
    let attempt = (|| -> Result<Value, String> {
        // JSON.parse(argsJson) — ToString coercion first
        let text = js_to_string(args_json)?;
        let mut args = js_json_parse(&units_str(&text))?;
        // name = toolName.startsWith("proxy_") ? toolName.slice(6) : toolName
        if js_typeof(tool_name) != "string" {
            return Err("TypeError: toolName.startsWith is not a function".into());
        }
        let tu = string_units_of(tool_name);
        let name = if oc_starts_with(&tu, &u16s_of("proxy_")) {
            val_of(&tu[6..])
        } else {
            tool_name.clone()
        };
        if oc_str_eq(&name, "Read") {
            oc_sanitize_read_args(&mut args)?;
        }
        // JSON.stringify(args)
        let s = js_json_stringify(&args)?.unwrap_or_default();
        Ok(val_of(&s))
    })();
    match attempt {
        Ok(v) => Ok(v),
        Err(_) => Ok(args_json.clone()),
    }
}

// `state.nextBlockIndex++` — postfix: returns ToNumber(old), stores +1.
fn oc_postfix_inc(state: &mut Value, key: &str) -> Result<Value, String> {
    let old = oc_read(state, key)?;
    let n = js_to_number(&old);
    index_write(state, key, js_values::js::number(n + 1.0))?;
    Ok(js_values::js::number(n))
}

fn oc_stop_block(
    state: &mut Value,
    started_key: &str,
    index_key: &str,
    closed_key: Option<&str>,
    results: &mut Vec<Value>,
) -> Result<(), String> {
    let started = oc_read(state, started_key)?;
    if !js_truthy(&started) {
        return Ok(());
    }
    if let Some(ck) = closed_key {
        let closed = oc_read(state, ck)?;
        if js_truthy(&closed) {
            return Ok(());
        }
        index_write(state, ck, Value::Bool(true))?;
    }
    let idx = oc_read(state, index_key)?;
    let mut ev = Map::new();
    js_set(&mut ev, "type", val_of_str("content_block_stop"));
    js_set(&mut ev, "index", idx);
    results.push(Value::Object(ev));
    index_write(state, started_key, Value::Bool(false))?;
    Ok(())
}

fn oc_inner(chunk: &Value, state: &mut Value, now: &Value) -> Result<Value, String> {
    if !js_truthy(chunk) {
        return Ok(Value::Null);
    }
    // `!chunk || !chunk.choices?.[0]` — choices read on primitives -> undefined
    let choices = oc_read(chunk, "choices")?;
    if choices.is_null() || js_values::js::is_undefined(&choices) {
        return Ok(Value::Null);
    }
    let c0 = index_read(&choices, "0")?;
    let choice = match c0 {
        Some(v) if js_truthy(&v) => v,
        _ => return Ok(Value::Null),
    };

    let mut results: Vec<Value> = Vec::new();
    let delta = oc_read(&choice, "delta")?;

    // ── usage tracking ──
    let usage = oc_read(chunk, "usage")?;
    if js_truthy(&usage) && js_typeof(&usage) == "object" {
        let pt = oc_read(&usage, "prompt_tokens")?;
        let ot = oc_read(&usage, "completion_tokens")?;
        let prompt_tokens = if js_typeof(&pt) == "number" {
            js_number_value(&pt)
        } else {
            0.0
        };
        let output_tokens = if js_typeof(&ot) == "number" {
            js_number_value(&ot)
        } else {
            0.0
        };
        // prompt_tokens_details?.cached_tokens / ?.cache_creation_tokens
        let ptd = oc_opt_read(&usage, "prompt_tokens_details")?;
        let cached = if ptd.is_null() || js_values::js::is_undefined(&ptd) {
            js_values::js::undefined()
        } else {
            oc_read(&ptd, "cached_tokens")?
        };
        let cache_creation = if ptd.is_null() || js_values::js::is_undefined(&ptd) {
            js_values::js::undefined()
        } else {
            oc_read(&ptd, "cache_creation_tokens")?
        };
        let cache_read_tokens = if js_typeof(&cached) == "number" {
            js_number_value(&cached)
        } else {
            0.0
        };
        let cache_create_tokens = if js_typeof(&cache_creation) == "number" {
            js_number_value(&cache_creation)
        } else {
            0.0
        };
        let input_tokens = prompt_tokens - cache_read_tokens - cache_create_tokens;

        let mut u = Map::new();
        js_set(&mut u, "input_tokens", js_values::js::number(input_tokens));
        js_set(
            &mut u,
            "output_tokens",
            js_values::js::number(output_tokens),
        );
        if cache_read_tokens > 0.0 {
            js_set(
                &mut u,
                "cache_read_input_tokens",
                js_values::js::number(cache_read_tokens),
            );
        }
        if cache_create_tokens > 0.0 {
            js_set(
                &mut u,
                "cache_creation_input_tokens",
                js_values::js::number(cache_create_tokens),
            );
        }
        index_write(state, "usage", Value::Object(u))?;
    }

    // ── message_start (first chunk only) ──
    let mss = oc_read(state, "messageStartSent")?;
    if !js_truthy(&mss) {
        index_write(state, "messageStartSent", Value::Bool(true))?;
        // state.messageId = chunk.id?.replace("chatcmpl-", "") || `msg_${now}`
        let idv = oc_opt_read(chunk, "id")?;
        let replaced = if idv.is_null() || js_values::js::is_undefined(&idv) {
            js_values::js::undefined()
        } else if js_typeof(&idv) == "string" {
            oc_str_replace_first(&idv, "chatcmpl-", "")
        } else {
            return Err("TypeError: chunk.id?.replace is not a function".into());
        };
        let msg_now = val_of_str(&format!("msg_{}", now_string(now)?));
        let mid = oc_or(replaced, msg_now);
        index_write(state, "messageId", mid)?;
        // validation: !mid || mid === "chat" || mid.length < 8
        let mid_now = oc_read(state, "messageId")?;
        let mid_len = if js_typeof(&mid_now) == "string" {
            string_units_of(&mid_now).len() as f64
        } else {
            f64::NAN
        };
        let needs_fallback = !js_truthy(&mid_now) || oc_str_eq(&mid_now, "chat") || mid_len < 8.0;
        if needs_fallback {
            // chunk.extend_fields?.requestId || ?.traceId || msg_${now}
            let ef = oc_opt_read(chunk, "extend_fields")?;
            let req = if ef.is_null() || js_values::js::is_undefined(&ef) {
                js_values::js::undefined()
            } else {
                oc_read(&ef, "requestId")?
            };
            let tr = if ef.is_null() || js_values::js::is_undefined(&ef) {
                js_values::js::undefined()
            } else {
                oc_read(&ef, "traceId")?
            };
            let mid2 = oc_or(
                oc_or(req, tr),
                val_of_str(&format!("msg_{}", now_string(now)?)),
            );
            index_write(state, "messageId", mid2)?;
        }
        let model = oc_read(chunk, "model")?;
        index_write(state, "model", oc_or(model, val_of_str("unknown")))?;
        index_write(state, "nextBlockIndex", js_values::js::number(0.0))?;

        // emit message_start
        let mid_e = oc_read(state, "messageId")?;
        let model_e = oc_read(state, "model")?;
        let mut msg = Map::new();
        js_set(&mut msg, "id", mid_e);
        js_set(&mut msg, "type", val_of_str("message"));
        js_set(&mut msg, "role", val_of_str("assistant"));
        js_set(&mut msg, "model", model_e);
        js_set(&mut msg, "content", Value::Array(vec![]));
        js_set(&mut msg, "stop_reason", Value::Null);
        js_set(&mut msg, "stop_sequence", Value::Null);
        let mut u0 = Map::new();
        js_set(&mut u0, "input_tokens", js_values::js::number(0.0));
        js_set(&mut u0, "output_tokens", js_values::js::number(0.0));
        js_set(&mut msg, "usage", Value::Object(u0));
        let mut ev = Map::new();
        js_set(&mut ev, "type", val_of_str("message_start"));
        js_set(&mut ev, "message", Value::Object(msg));
        results.push(Value::Object(ev));
    }

    // ── reasoning (thinking) ──
    let reasoning = oc_extract_reasoning(&delta)?;
    if js_truthy(&reasoning) {
        oc_stop_block(
            state,
            "textBlockStarted",
            "textBlockIndex",
            Some("textBlockClosed"),
            &mut results,
        )?;
        let tbs = oc_read(state, "thinkingBlockStarted")?;
        if !js_truthy(&tbs) {
            let nbi = oc_postfix_inc(state, "nextBlockIndex")?;
            index_write(state, "thinkingBlockIndex", nbi.clone())?;
            index_write(state, "thinkingBlockStarted", Value::Bool(true))?;
            let tbi = oc_read(state, "thinkingBlockIndex")?;
            let mut cb = Map::new();
            js_set(&mut cb, "type", val_of_str("thinking"));
            js_set(&mut cb, "thinking", val_of_str(""));
            let mut ev = Map::new();
            js_set(&mut ev, "type", val_of_str("content_block_start"));
            js_set(&mut ev, "index", tbi);
            js_set(&mut ev, "content_block", Value::Object(cb));
            results.push(Value::Object(ev));
        }
        let tbi = oc_read(state, "thinkingBlockIndex")?;
        let mut d = Map::new();
        js_set(&mut d, "type", val_of_str("thinking_delta"));
        js_set(&mut d, "thinking", reasoning);
        let mut ev = Map::new();
        js_set(&mut ev, "type", val_of_str("content_block_delta"));
        js_set(&mut ev, "index", tbi);
        js_set(&mut ev, "delta", Value::Object(d));
        results.push(Value::Object(ev));
    }

    // ── regular content ──
    let content = oc_opt_read(&delta, "content")?;
    if js_truthy(&content) {
        oc_stop_block(
            state,
            "thinkingBlockStarted",
            "thinkingBlockIndex",
            None,
            &mut results,
        )?;
        let tbs = oc_read(state, "textBlockStarted")?;
        if !js_truthy(&tbs) {
            let nbi = oc_postfix_inc(state, "nextBlockIndex")?;
            index_write(state, "textBlockIndex", nbi.clone())?;
            index_write(state, "textBlockStarted", Value::Bool(true))?;
            index_write(state, "textBlockClosed", Value::Bool(false))?;
            let tbi = oc_read(state, "textBlockIndex")?;
            let mut cb = Map::new();
            js_set(&mut cb, "type", val_of_str("text"));
            js_set(&mut cb, "text", val_of_str(""));
            let mut ev = Map::new();
            js_set(&mut ev, "type", val_of_str("content_block_start"));
            js_set(&mut ev, "index", tbi);
            js_set(&mut ev, "content_block", Value::Object(cb));
            results.push(Value::Object(ev));
        }
        let tbi = oc_read(state, "textBlockIndex")?;
        let mut d = Map::new();
        js_set(&mut d, "type", val_of_str("text_delta"));
        js_set(&mut d, "text", content);
        let mut ev = Map::new();
        js_set(&mut ev, "type", val_of_str("content_block_delta"));
        js_set(&mut ev, "index", tbi);
        js_set(&mut ev, "delta", Value::Object(d));
        results.push(Value::Object(ev));
    }

    // ── tool_calls ──
    let tcs = oc_opt_read(&delta, "tool_calls")?;
    if js_truthy(&tcs) {
        for tc in oc_iterate(&tcs, "delta.tool_calls")? {
            // const idx = tc.index ?? 0 — tc null throws 'index' read first
            let tcidx_raw = oc_read(&tc, "index")?;
            let idx = if tcidx_raw.is_null() || js_values::js::is_undefined(&tcidx_raw) {
                js_values::js::number(0.0)
            } else {
                tcidx_raw
            };
            // if (tc.id && !state.toolCalls.has(idx))
            let tcid = oc_read(&tc, "id")?;
            if js_truthy(&tcid) && !oc_tc_has(state, &idx)? {
                oc_stop_block(
                    state,
                    "thinkingBlockStarted",
                    "thinkingBlockIndex",
                    None,
                    &mut results,
                )?;
                oc_stop_block(
                    state,
                    "textBlockStarted",
                    "textBlockIndex",
                    Some("textBlockClosed"),
                    &mut results,
                )?;
                let tool_block_index = oc_postfix_inc(state, "nextBlockIndex")?;
                // name stored RAW: tc.function?.name || ""
                let f = oc_opt_read(&tc, "function")?;
                let fname = if f.is_null() || js_values::js::is_undefined(&f) {
                    js_values::js::undefined()
                } else {
                    oc_read(&f, "name")?
                };
                let stored_name = oc_or(fname.clone(), val_of_str(""));
                let mut info = Map::new();
                js_set(&mut info, "id", tcid.clone());
                js_set(&mut info, "name", stored_name);
                js_set(&mut info, "blockIndex", tool_block_index.clone());
                oc_tc_set(state, idx.clone(), Value::Object(info))?;
                // toolName strip — may throw "toolName.startsWith is not a function"
                let tool_name = oc_or(fname, val_of_str(""));
                let stripped = if js_typeof(&tool_name) != "string" {
                    return Err("TypeError: toolName.startsWith is not a function".into());
                } else {
                    let tu = string_units_of(&tool_name);
                    if oc_starts_with(&tu, &u16s_of("proxy_")) {
                        val_of(&tu[6..])
                    } else {
                        tool_name
                    }
                };
                let mut cb = Map::new();
                js_set(&mut cb, "type", val_of_str("tool_use"));
                js_set(&mut cb, "id", tcid);
                js_set(&mut cb, "name", stripped);
                js_set(&mut cb, "input", Value::Object(Map::new()));
                let mut ev = Map::new();
                js_set(&mut ev, "type", val_of_str("content_block_start"));
                js_set(&mut ev, "index", tool_block_index);
                js_set(&mut ev, "content_block", Value::Object(cb));
                results.push(Value::Object(ev));
            }
            // if (tc.function?.arguments) — buffer append
            let f2 = oc_opt_read(&tc, "function")?;
            let fargs = if f2.is_null() || js_values::js::is_undefined(&f2) {
                js_values::js::undefined()
            } else {
                oc_read(&f2, "arguments")?
            };
            if js_truthy(&fargs) {
                let tool_info = oc_tc_get(state, &idx)?;
                if js_truthy(&tool_info) {
                    // if (!state.toolArgBuffers) state.toolArgBuffers = new Map()
                    let tab = oc_read(state, "toolArgBuffers")?;
                    if !js_truthy(&tab) {
                        oc_tab_init(state)?;
                    }
                    // state.toolArgBuffers.set(idx, (get(idx) || "") + args)
                    // arg eval order: .get call BEFORE .set call check
                    let prev = oc_tab_get(state, &idx)?;
                    let prev_or = oc_or(prev, val_of_str(""));
                    let sum = js_add(&prev_or, &fargs)?;
                    oc_tab_set(state, idx, sum)?;
                }
            }
        }
    }

    // ── finish ──
    let fr = oc_read(&choice, "finish_reason")?;
    if js_truthy(&fr) {
        oc_stop_block(
            state,
            "thinkingBlockStarted",
            "thinkingBlockIndex",
            None,
            &mut results,
        )?;
        oc_stop_block(
            state,
            "textBlockStarted",
            "textBlockIndex",
            Some("textBlockClosed"),
            &mut results,
        )?;

        // for (const [idx, toolInfo] of state.toolCalls)
        let tc_field = oc_read(state, "toolCalls")?;
        let items = oc_iterate(&tc_field, "state.toolCalls")?;
        for item in items {
            let (idx, tool_info) = oc_destructure(&item, ".for")?;
            // const buffered = state.toolArgBuffers?.get(idx)
            let buffered = oc_tab_opt_get(state, &idx)?;
            if js_truthy(&buffered) {
                let tname = oc_read(&tool_info, "name")?;
                let sanitized = oc_sanitize_tool_args(&tname, &buffered)?;
                let bidx = oc_read(&tool_info, "blockIndex")?;
                let mut d = Map::new();
                js_set(&mut d, "type", val_of_str("input_json_delta"));
                js_set(&mut d, "partial_json", sanitized);
                let mut ev = Map::new();
                js_set(&mut ev, "type", val_of_str("content_block_delta"));
                js_set(&mut ev, "index", bidx);
                js_set(&mut ev, "delta", Value::Object(d));
                results.push(Value::Object(ev));
            }
            let bidx = oc_read(&tool_info, "blockIndex")?;
            let mut ev = Map::new();
            js_set(&mut ev, "type", val_of_str("content_block_stop"));
            js_set(&mut ev, "index", bidx);
            results.push(Value::Object(ev));
        }

        index_write(state, "finishReason", fr.clone())?;
        let su = oc_read(state, "usage")?;
        let final_usage = oc_or(
            su,
            serde_json::json!({ "input_tokens": 0, "output_tokens": 0 }),
        );
        let mut d = Map::new();
        js_set(&mut d, "stop_reason", oc_from_openai_finish(&fr));
        let mut ev = Map::new();
        js_set(&mut ev, "type", val_of_str("message_delta"));
        js_set(&mut ev, "delta", Value::Object(d));
        js_set(&mut ev, "usage", final_usage);
        results.push(Value::Object(ev));
        let mut ev = Map::new();
        js_set(&mut ev, "type", val_of_str("message_stop"));
        results.push(Value::Object(ev));
    }

    if results.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(Value::Array(results))
    }
}

/// `String.prototype.replace("chatcmpl-", "")` — first literal occurrence.
fn oc_str_replace_first(v: &Value, pat: &str, rep: &str) -> Value {
    let units = string_units_of(v);
    let p = u16s_of(pat);
    let r = u16s_of(rep);
    if p.is_empty() {
        let mut out = r.clone();
        out.extend(units.iter().copied());
        return val_of(&out);
    }
    if units.len() < p.len() {
        return v.clone();
    }
    // find first occurrence
    let mut found = None;
    'outer: for i in 0..=units.len() - p.len() {
        for j in 0..p.len() {
            if units[i + j] != p[j] {
                continue 'outer;
            }
        }
        found = Some(i);
        break;
    }
    match found {
        Some(i) => {
            let mut out = Vec::with_capacity(units.len() + r.len());
            out.extend(units[..i].iter().copied());
            out.extend(r.iter().copied());
            out.extend(units[i + p.len()..].iter().copied());
            val_of(&out)
        }
        None => v.clone(),
    }
}

pub fn openai_to_claude_response_value(
    chunk: Value,
    state: Value,
    entropy: Value,
) -> Result<Value, String> {
    // `entropy.now` evaluated eagerly by the oracle wrapper — throws on null
    // entropy even for falsy chunks.
    let now = entropy_now(&entropy)?;
    let was_array = matches!(state, Value::Array(_));
    let mut st = if was_array {
        array_state_to_object(state)
    } else {
        state
    };
    let response = oc_inner(&chunk, &mut st, &now)?;
    let st_out = if was_array {
        object_state_to_array(std::mem::take(&mut st))
    } else {
        st
    };
    Ok(serde_json::json!({ "response": response, "state": st_out }))
}

/// Typed wrapper over the `openai_to_claude_response_value` engine (former micro-crate lib API).
pub fn openai_to_claude_response(
    chunk: &Value,
    state: &Value,
    entropy: &Value,
) -> Result<Value, String> {
    openai_to_claude_response_value(chunk.clone(), state.clone(), entropy.clone())
}
