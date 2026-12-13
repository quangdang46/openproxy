#![forbid(unsafe_code)]

//! OpenAI → Cursor request translation.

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
// ── openai-to-cursor request domain ─────────────────────────────────────────
// request/openai-to-cursor.js — openaiToCursorRequest(model, body, stream,
// credentials). Pure: no state, no mutation, no entropy. model/stream/
// credentials are accepted but unused by the JS.

fn oc_read(v: &Value, key: &str) -> Result<Value, String> {
    Ok(js_prop_read(v, key)?
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

// `a || b` — returns b (even falsy) when a is falsy
fn oc_or(a: Value, b: Value) -> Value {
    if js_truthy(&a) { a } else { b }
}

// strict `v === "lit"` for string literals
fn oc_is(v: &Value, lit: &str) -> bool {
    js_typeof(v) == "string" && string_units_of(v) == u16s(lit)
}

// for..of: arrays → elements; strings → code points; $map/$set →
// entries/items; $bytes/$buffer → byte numbers; else V8 TypeError naming
// the iterated expression's source text.
fn oc_iterate(v: &Value, expr: &str) -> Result<Vec<Value>, String> {
    match js_typeof(v) {
        "string" => {
            let units = string_units_of(v);
            let mut out = Vec::new();
            let mut i = 0;
            while i < units.len() {
                let u = units[i];
                if (0xD800..0xDC00).contains(&u)
                    && i + 1 < units.len()
                    && (0xDC00..0xE000).contains(&units[i + 1])
                {
                    let cp =
                        0x10000 + (((u as u32 - 0xD800) << 10) | (units[i + 1] as u32 - 0xDC00));
                    out.push(val_of_str(
                        &char::from_u32(cp).unwrap_or('\u{FFFD}').to_string(),
                    ));
                    i += 2;
                } else {
                    out.push(val_of(&units[i..i + 1]));
                    i += 1;
                }
            }
            Ok(out)
        }
        "object" => {
            if v == &Value::Null {
                return Err(format!("TypeError: {expr} is not iterable"));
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
            if let Some(Value::Array(entries)) = v.get("$map") {
                return Ok(entries.clone());
            }
            if let Some(Value::Array(items)) = v.get("$set") {
                return Ok(items.clone());
            }
            Err(format!("TypeError: {expr} is not iterable"))
        }
        _ => Err(format!("TypeError: {expr} is not iterable")),
    }
}

// SameValueZero for toolCallMetaMap keys (primitives only — object keys are
// reference-typed and can never compare equal across the wire).
fn oc_key_eq(a: &Value, b: &Value) -> bool {
    let (ta, tb) = (js_typeof(a), js_typeof(b));
    match (ta, tb) {
        ("string", "string") => string_units_of(a) == string_units_of(b),
        ("number", "number") => {
            let (x, y) = (js_values::js::as_number(a), js_values::js::as_number(b));
            match (x, y) {
                (Some(p), Some(q)) => p == q || (p.is_nan() && q.is_nan()),
                _ => false,
            }
        }
        ("undefined", "undefined") => true,
        ("boolean", "boolean") => a == b,
        ("bigint", "bigint") => mark(a, "$bigint") == mark(b, "$bigint"),
        _ => false,
    }
}

fn oc_meta_get<'a>(meta: &'a [(Value, Value)], key: &Value) -> Option<&'a Value> {
    meta.iter().find(|(k, _)| oc_key_eq(k, key)).map(|(_, v)| v)
}

// Map.set — overwrite on SameValueZero hit, else append.
fn oc_meta_set(meta: &mut Vec<(Value, Value)>, key: Value, val: Value) {
    if let Some(slot) = meta.iter_mut().find(|(k, _)| oc_key_eq(k, &key)) {
        slot.1 = val;
    } else {
        meta.push((key, val));
    }
}

// normalizeToolCallId: string → text before first "\n"; else "".
fn oc_normalize_id(id: &Value) -> Value {
    if js_typeof(id) != "string" {
        return val_of_str("");
    }
    let units = string_units_of(id);
    let end = units.iter().position(|u| *u == 0x0A).unwrap_or(units.len());
    val_of(&units[..end])
}

// rememberToolMeta(toolCallId, toolName)
fn oc_remember(meta: &mut Vec<(Value, Value)>, tool_call_id: Value, tool_name: Value) {
    if !js_truthy(&tool_call_id) {
        return;
    }
    let name = oc_or(tool_name, val_of_str("tool"));
    let mut entry = Map::new();
    js_set(&mut entry, "name", name.clone());
    let entry = Value::Object(entry);
    oc_meta_set(meta, tool_call_id.clone(), entry.clone());
    let normalized = oc_normalize_id(&tool_call_id);
    // normalized && normalized !== toolCallId — strict !==: only equal when
    // toolCallId is a string with identical UTF-16 units.
    let neq = !(js_typeof(&tool_call_id) == "string"
        && string_units_of(&normalized) == string_units_of(&tool_call_id));
    if js_truthy(&normalized) && neq {
        oc_meta_set(meta, normalized, entry);
    }
}

// extractContent(content) → always a string Value.
fn oc_extract_content(content: &Value) -> Result<Value, String> {
    if js_typeof(content) == "string" {
        return Ok(content.clone());
    }
    if let Value::Array(arr) = content {
        let mut out: Vec<u16> = Vec::new();
        for part in arr {
            if !js_truthy(part) || js_typeof(part) != "object" {
                continue;
            }
            let pt = oc_read(part, "type")?;
            if !oc_is(&pt, "text") {
                continue;
            }
            let ptx = oc_read(part, "text")?;
            if js_typeof(&ptx) == "string" {
                out.extend(string_units_of(&ptx));
            }
        }
        return Ok(val_of(&out));
    }
    Ok(val_of_str(""))
}

// text.replace-style failure for non-string receivers inside the
// sanitize/escape helpers (param name `text` per the JS source).
fn oc_text_replace_err(v: &Value) -> String {
    if v == &Value::Null {
        "TypeError: Cannot read properties of null (reading 'replace')".into()
    } else if js_values::js::is_undefined(v) {
        "TypeError: Cannot read properties of undefined (reading 'replace')".into()
    } else {
        "TypeError: text.replace is not a function".into()
    }
}

// sanitizeToolResultText: strip [\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F]
// per UTF-16 code unit (regex semantics).
fn oc_sanitize(v: &Value) -> Result<Vec<u16>, String> {
    if js_typeof(v) != "string" {
        return Err(oc_text_replace_err(v));
    }
    Ok(string_units_of(v)
        .into_iter()
        .filter(|u| !matches!(u, 0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F | 0x7F))
        .collect())
}

// escapeXml on raw UTF-16 units: & first, then <, then > (single pass over
// the original — equivalent to the chained /g replaces).
fn oc_escape_units(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    for u in units {
        match *u {
            0x26 => out.extend(u16s("&amp;")),
            0x3C => out.extend(u16s("&lt;")),
            0x3E => out.extend(u16s("&gt;")),
            _ => out.push(*u),
        }
    }
    out
}

fn oc_escape_xml(v: &Value) -> Result<Vec<u16>, String> {
    if js_typeof(v) != "string" {
        return Err(oc_text_replace_err(v));
    }
    Ok(oc_escape_units(&string_units_of(v)))
}

fn oc_concat(parts: &[Vec<u16>], sep: &[u16]) -> Vec<u16> {
    let mut out = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(sep);
        }
        out.extend_from_slice(p);
    }
    out
}

// buildToolResultBlock(toolName, toolCallId, resultText)
fn oc_tool_result_block(name: &Value, id: &Value, result_text: &Value) -> Result<Value, String> {
    let rt = oc_or(result_text.clone(), val_of_str(""));
    let clean = oc_sanitize(&rt)?;
    let tn = oc_or(name.clone(), val_of_str("tool"));
    let ti = oc_or(id.clone(), val_of_str(""));
    let tn_e = oc_escape_xml(&tn)?;
    let ti_e = oc_escape_xml(&ti)?;
    let r_e = oc_escape_units(&clean);
    let mut tn_line = u16s("<tool_name>");
    tn_line.extend(tn_e);
    tn_line.extend(u16s("</tool_name>"));
    let mut ti_line = u16s("<tool_call_id>");
    ti_line.extend(ti_e);
    ti_line.extend(u16s("</tool_call_id>"));
    let mut r_line = u16s("<result>");
    r_line.extend(r_e);
    r_line.extend(u16s("</result>"));
    let lines = [
        u16s("<tool_result>"),
        tn_line,
        ti_line,
        r_line,
        u16s("</tool_result>"),
    ];
    Ok(val_of(&oc_concat(&lines, &u16s("\n"))))
}

// `x.length` for the indexed pass — arrays/strings/typed arrays have real
// lengths; plain objects read an own "length" prop; everything else is
// undefined (→ NaN in the `i < length` compare → loop skipped).
fn oc_length(v: &Value) -> Result<Value, String> {
    match js_typeof(v) {
        "undefined" => {
            Err("TypeError: Cannot read properties of undefined (reading 'length')".into())
        }
        "object" => {
            if v == &Value::Null {
                return Err("TypeError: Cannot read properties of null (reading 'length')".into());
            }
            if let Value::Array(a) = v {
                return Ok(js_values::js::number(a.len() as f64));
            }
            if let Some(tag) = marker(v).map(|(k, _)| k)
                && (tag == "$bytes" || tag == "$buffer")
                && let Some(b) = mark(v, tag).and_then(|x| x.as_array())
            {
                return Ok(js_values::js::number(b.len() as f64));
            }
            Ok(oc_read(v, "length")?)
        }
        "string" => Ok(js_values::js::number(string_units_of(v).len() as f64)),
        _ => Ok(js_values::js::undefined()),
    }
}

// messages[i] — index_read covers arrays/strings(UTF-16 units)/$bytes/
// objects; absent → undefined (whose .role read then throws, faithfully).
fn oc_index(v: &Value, i: u64) -> Result<Value, String> {
    Ok(index_read(v, &i.to_string())?.unwrap_or_else(js_values::js::undefined))
}

// Own enumerable string-keyed props for rest destructuring, minus `exclude`.
// js_object_keys mishandles $set/$date/$bytes markers, so enumerate here.
fn oc_rest(v: &Value, exclude: &[&str]) -> Result<Value, String> {
    let mut keys: Vec<String> = Vec::new();
    match js_typeof(v) {
        "object" => {
            if v == &Value::Null {
                return Err(
                    "TypeError: Cannot destructure property of 'null' as it is null".into(),
                );
            }
            if let Value::Array(a) = v {
                keys = (0..a.len()).map(|i| i.to_string()).collect();
            } else if let Value::Object(_) = v {
                match marker(v).map(|(k, _)| k) {
                    Some("$map") | Some("$set") | Some("$date") => {}
                    Some("$bytes") | Some("$buffer") => {
                        let bytes = mark(v, "$bytes")
                            .or_else(|| mark(v, "$buffer"))
                            .and_then(|x| x.as_array());
                        if let Some(b) = bytes {
                            keys = (0..b.len()).map(|i| i.to_string()).collect();
                        }
                    }
                    _ => keys = js_own_keys_ordered(v),
                }
            }
        }
        "string" => {
            keys = (0..string_units_of(v).len())
                .map(|i| i.to_string())
                .collect();
        }
        _ => {}
    }
    let mut out = Map::new();
    for k in keys {
        if exclude.contains(&k.as_str()) {
            continue;
        }
        let val = index_read(v, &k)?.unwrap_or_else(js_values::js::undefined);
        js_set(&mut out, &k, val);
    }
    Ok(Value::Object(out))
}

// `msg.tool_calls.map(tc => { const { index, ...rest } = tc || {}; return rest })`
fn oc_map_tool_calls(tcs: &Value) -> Result<Value, String> {
    if let Value::Array(arr) = tcs {
        let mut out = Vec::with_capacity(arr.len());
        for tc in arr {
            let t = oc_or(tc.clone(), Value::Object(Map::new()));
            out.push(oc_rest(&t, &["index"])?);
        }
        return Ok(Value::Array(out));
    }
    // %TypedArray%.prototype.map exists — callback results ToNumber→0 for
    // objects, so the mapped typed array is zero-filled.
    if let Some(tag) = marker(tcs).map(|(k, _)| k)
        && (tag == "$bytes" || tag == "$buffer")
        && let Some(b) = mark(tcs, tag).and_then(|x| x.as_array())
    {
        let zeros = vec![json!(0u64); b.len()];
        let mut m = Map::new();
        js_set(&mut m, tag, Value::Array(zeros));
        return Ok(Value::Object(m));
    }
    Err("TypeError: msg.tool_calls.map is not a function".into())
}

fn oc_push_msg(result: &mut Vec<Value>, role: Value, content: Value) {
    let mut m = Map::new();
    js_set(&mut m, "role", role);
    js_set(&mut m, "content", content);
    result.push(Value::Object(m));
}

// convertMessages(messages)
fn oc_convert_messages(messages: &Value) -> Result<Value, String> {
    let mut meta: Vec<(Value, Value)> = Vec::new();
    let empty_obj = || Value::Object(Map::new());

    // Pass 1: build toolCallMetaMap over ALL messages (for..of).
    for msg in oc_iterate(messages, "messages")? {
        let role = oc_read(&msg, "role")?;
        if !oc_is(&role, "assistant") {
            continue;
        }
        let tcs = oc_read(&msg, "tool_calls")?;
        if js_truthy(&tcs) {
            for tc in oc_iterate(&tcs, "msg.tool_calls")? {
                let id = oc_or(oc_read(&tc, "id")?, val_of_str(""));
                let f = oc_read(&tc, "function")?;
                let fname = if loose_nullish(&f) {
                    val_of_str("tool")
                } else {
                    oc_or(oc_read(&f, "name")?, val_of_str("tool"))
                };
                oc_remember(&mut meta, id, fname);
            }
        }
        let content = oc_read(&msg, "content")?;
        if let Value::Array(parts) = &content {
            for part in parts {
                let pt = opt_read(part, "type")?;
                let is_tu = pt.as_ref().map(|v| oc_is(v, "tool_use")).unwrap_or(false);
                if !is_tu {
                    continue;
                }
                let id = oc_or(oc_read(part, "id")?, val_of_str(""));
                let name = oc_or(oc_read(part, "name")?, val_of_str("tool"));
                oc_remember(&mut meta, id, name);
            }
        }
    }

    // Pass 2: indexed loop `for (let i = 0; i < messages.length; i++)`.
    let len_v = oc_length(messages)?;
    let len = js_to_number(&len_v);
    let mut result: Vec<Value> = Vec::new();
    let mut i = 0f64;
    while i < len {
        let msg = oc_index(messages, i as u64)?;
        i += 1.0;
        let role = oc_read(&msg, "role")?;

        if oc_is(&role, "system") {
            let cv = oc_read(&msg, "content")?;
            let text = oc_extract_content(&cv)?;
            let mut prefix = u16s("[System Instructions]\n");
            prefix.extend(string_units_of(&text));
            oc_push_msg(&mut result, val_of_str("user"), val_of(&prefix));
            continue;
        }

        if oc_is(&role, "tool") {
            let cv = oc_read(&msg, "content")?;
            let tool_content = oc_extract_content(&cv)?;
            let tcid = oc_or(oc_read(&msg, "tool_call_id")?, val_of_str(""));
            let tm = oc_meta_get(&meta, &tcid);
            let tool_meta = tm.cloned().unwrap_or_else(empty_obj);
            let mname = oc_read(&msg, "name")?;
            let tmname = oc_read(&tool_meta, "name")?;
            let tool_name = oc_or(oc_or(mname, tmname), val_of_str("tool"));
            let block = oc_tool_result_block(&tool_name, &tcid, &tool_content)?;
            oc_push_msg(&mut result, val_of_str("user"), block);
            continue;
        }

        if !(oc_is(&role, "user") || oc_is(&role, "assistant")) {
            continue;
        }
        let is_user = oc_is(&role, "user");
        let is_assistant = oc_is(&role, "assistant");

        // USER + array content → text/tool_result block scan, then continue.
        if is_user {
            let cv = oc_read(&msg, "content")?;
            if let Value::Array(blocks) = &cv {
                let mut parts: Vec<Value> = Vec::new();
                for block in blocks {
                    if !js_truthy(block) || js_typeof(block) != "object" {
                        continue;
                    }
                    let bt = oc_read(block, "type")?;
                    if oc_is(&bt, "text") {
                        let btx = oc_read(block, "text")?;
                        if js_typeof(&btx) == "string" {
                            parts.push(oc_or(btx, val_of_str("")));
                        }
                        continue;
                    }
                    if oc_is(&bt, "tool_result") {
                        let bcid = oc_or(oc_read(block, "tool_use_id")?, val_of_str(""));
                        let norm = oc_normalize_id(&bcid);
                        let tm = oc_meta_get(&meta, &bcid).or_else(|| oc_meta_get(&meta, &norm));
                        let tname = match tm {
                            Some(o) => oc_or(oc_read(o, "name")?, val_of_str("tool")),
                            None => val_of_str("tool"),
                        };
                        let bc = oc_read(block, "content")?;
                        let tc = oc_extract_content(&bc)?;
                        parts.push(oc_tool_result_block(&tname, &bcid, &tc)?);
                    }
                }
                // parts.filter(Boolean).join("\n")
                let mut joined: Vec<u16> = Vec::new();
                let mut first = true;
                for p in &parts {
                    if !js_truthy(p) {
                        continue;
                    }
                    if !first {
                        joined.extend(u16s("\n"));
                    }
                    first = false;
                    joined.extend(string_units_of(p));
                }
                let joined = val_of(&joined);
                if js_truthy(&joined) {
                    oc_push_msg(&mut result, val_of_str("user"), joined);
                }
                continue;
            }
        }

        let content = oc_extract_content(&oc_read(&msg, "content")?)?;

        if is_assistant {
            let tcs = oc_read(&msg, "tool_calls")?;
            if js_truthy(&tcs) {
                let l = oc_length(&tcs)?;
                if js_to_number(&l) > 0.0 {
                    let mapped = oc_map_tool_calls(&tcs)?;
                    let mut am = Map::new();
                    js_set(&mut am, "role", val_of_str("assistant"));
                    js_set(&mut am, "content", content.clone());
                    js_set(&mut am, "tool_calls", mapped);
                    result.push(Value::Object(am));
                    continue;
                }
            }
            let cv = oc_read(&msg, "content")?;
            if let Value::Array(carr) = &cv {
                let mut etc: Vec<Value> = Vec::new();
                for b in carr {
                    let bt = opt_read(b, "type")?;
                    let is_tu = bt.as_ref().map(|v| oc_is(v, "tool_use")).unwrap_or(false);
                    if !is_tu {
                        continue;
                    }
                    let id = oc_or(oc_read(b, "id")?, val_of_str(""));
                    let name = oc_or(oc_read(b, "name")?, val_of_str("tool"));
                    let inp = oc_or(oc_read(b, "input")?, empty_obj());
                    let args = js_json_stringify(&inp)?
                        .map(|u| val_of(&u))
                        .unwrap_or_else(js_values::js::undefined);
                    let mut f = Map::new();
                    js_set(&mut f, "name", name);
                    js_set(&mut f, "arguments", args);
                    let mut tc = Map::new();
                    js_set(&mut tc, "id", id.clone());
                    js_set(&mut tc, "type", val_of_str("function"));
                    js_set(&mut tc, "function", Value::Object(f));
                    etc.push(Value::Object(tc));
                }
                // .filter(tc => tc.id) — truthy id
                etc.retain(|tc| oc_read(tc, "id").map(|v| js_truthy(&v)).unwrap_or(false));
                if !etc.is_empty() {
                    let mut am = Map::new();
                    js_set(&mut am, "role", val_of_str("assistant"));
                    js_set(&mut am, "content", content.clone());
                    js_set(&mut am, "tool_calls", Value::Array(etc));
                    result.push(Value::Object(am));
                } else if js_truthy(&content) {
                    oc_push_msg(&mut result, val_of_str("assistant"), content);
                }
                continue;
            }
        }

        // Final else: user (non-array) or assistant without tool_calls/array.
        if js_truthy(&content) {
            oc_push_msg(&mut result, role.clone(), content);
        }
    }

    Ok(Value::Array(result))
}

pub fn openai_to_cursor_request_value(
    _model: Value,
    body: Value,
    _stream: Value,
    _credentials: Value,
) -> Result<Value, String> {
    let messages_in = oc_or(oc_read(&body, "messages")?, Value::Array(Vec::new()));
    let messages = oc_convert_messages(&messages_in)?;
    let rest = oc_rest(
        &body,
        &[
            "user",
            "metadata",
            "tool_choice",
            "stream_options",
            "system",
        ],
    )?;
    let mut out = match rest {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    js_set(&mut out, "messages", messages);
    js_set(&mut out, "max_tokens", js_values::js::number(32000.0));
    Ok(Value::Object(out))
}

/// Typed wrapper over the `openai_to_cursor_request_value` engine (former micro-crate lib API).
pub fn openai_to_cursor_request(
    model: &Value,
    body: &Value,
    stream: &Value,
    credentials: &Value,
) -> Result<Value, String> {
    openai_to_cursor_request_value(
        model.clone(),
        body.clone(),
        stream.clone(),
        credentials.clone(),
    )
}
