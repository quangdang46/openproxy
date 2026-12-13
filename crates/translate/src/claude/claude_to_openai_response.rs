#![forbid(unsafe_code)]

//! Claude → OpenAI response translation.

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
// ── claude-to-openai-response domain ────────────────────────────────────────
// response/claude-to-openai.js — claudeToOpenAIResponse(chunk, state).
// Staged: (chunk, state, entropy{now}) -> {response, state}.

fn cr_read(v: &Value, key: &str) -> Result<Value, String> {
    Ok(js_prop_read(v, key)?
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

fn cr_or(a: Value, b: Value) -> Value {
    if js_truthy(&a) { a } else { b }
}

fn cr_str_eq(v: &Value, s: &str) -> bool {
    js_typeof(v) == "string" && string_units_of(v) == u16s_of(s)
}

fn u16s_of(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

// JS `===` for the comparisons this unit needs (index vs serverToolBlockIndex,
// stop_reason === "refusal", block?.type === const — the const compares use
// cr_str_eq; this is the general one).
fn cr_strict_eq(a: &Value, b: &Value) -> bool {
    let au = js_values::js::is_undefined(a);
    let bu = js_values::js::is_undefined(b);
    if au || bu {
        return au && bu;
    }
    let (ta, tb) = (js_typeof(a), js_typeof(b));
    if ta != tb {
        return false;
    }
    match ta {
        "number" => {
            let x = js_number_value(a);
            let y = js_number_value(b);
            x == y // NaN !== NaN falls out; -0 === +0
        }
        "string" => string_units_of(a) == string_units_of(b),
        "boolean" | "undefined" => a == b,
        "bigint" => serde_json::to_string(a).ok() == serde_json::to_string(b).ok(),
        "object" => {
            if a.is_null() || b.is_null() {
                a.is_null() && b.is_null()
            } else {
                // identity cannot cross the wire — structural approx
                serde_json::to_string(a).ok() == serde_json::to_string(b).ok()
            }
        }
        _ => false,
    }
}

fn cr_is_map(v: &Value) -> bool {
    matches!(marker(v), Some(("$map", _)))
}

// SameValueZero for Map keys (NaN ≡ NaN, +0 ≡ -0, strings by units).
fn cr_svz(a: &Value, b: &Value) -> bool {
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

// state.toolCalls read for .set/.get — faithful error ladder.
fn cr_tool_calls(state: &Value, op: &str) -> Result<Value, String> {
    let tc = cr_read(state, "toolCalls")?;
    if js_values::js::is_undefined(&tc) {
        return Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{op}')"
        ));
    }
    if tc.is_null() {
        return Err(format!(
            "TypeError: Cannot read properties of null (reading '{op}')"
        ));
    }
    if !cr_is_map(&tc) {
        return Err(format!("TypeError: state.toolCalls.{op} is not a function"));
    }
    Ok(tc)
}

fn cr_map_entries(map: &Value) -> Result<&Vec<Value>, String> {
    if let Some(Value::Array(e)) = map.get("$map") {
        Ok(e)
    } else {
        Err("TypeError: state.toolCalls is not a Map".into())
    }
}

// state.toolCalls.set(chunk.index, toolCall) — SameValueZero replace-or-append.
fn cr_tool_calls_set(state: &mut Value, key: &Value, val: Value) -> Result<(), String> {
    let mut tc = cr_tool_calls(state, "set")?;
    if let Value::Object(m) = &mut tc
        && let Some(Value::Array(entries)) = m.get_mut("$map")
    {
        for pair in entries.iter_mut() {
            if let Value::Array(p) = pair
                && p.len() == 2
                && cr_svz(&p[0], key)
            {
                p[1] = val;
                return index_write(state, "toolCalls", tc);
            }
        }
        entries.push(Value::Array(vec![key.clone(), val]));
        return index_write(state, "toolCalls", tc);
    }
    Err("TypeError: state.toolCalls is not a Map".into())
}

// state.toolCalls.get(chunk.index) -> Option<Value>
fn cr_tool_calls_get(state: &Value, key: &Value) -> Result<Option<Value>, String> {
    let tc = cr_tool_calls(state, "get")?;
    if let Some(Value::Array(entries)) = tc.get("$map") {
        for pair in entries {
            if let Value::Array(p) = pair
                && p.len() == 2
                && cr_svz(&p[0], key)
            {
                return Ok(Some(p[1].clone()));
            }
        }
        return Ok(None);
    }
    Err("TypeError: state.toolCalls is not a Map".into())
}

// toolCall.function.arguments += delta.partial_json, writing back into the
// Map entry (the stored object is mutated in place in JS).
fn cr_tool_call_append_args(
    state: &mut Value,
    key: &Value,
    partial: &Value,
) -> Result<Option<(Value, Value)>, String> {
    // returns (index, id) for the emitted chunk when a toolCall was found
    let Some(mut tc_entry) = cr_tool_calls_get(state, key)? else {
        return Ok(None);
    };
    if !js_truthy(&tc_entry) {
        return Ok(None); // `if (toolCall)` — falsy entries skipped
    }
    // toolCall.function.arguments += partial
    let f = cr_read(&tc_entry, "function")?;
    let old_args = cr_read(&f, "arguments")?;
    let sum = js_add(&old_args, partial)?;
    let mut f2 = f.clone();
    index_write(&mut f2, "arguments", sum)?;
    index_write(&mut tc_entry, "function", f2)?;
    // write mutated entry back into the map (replace by position)
    let mut tc = cr_tool_calls(state, "set")?;
    if let Value::Object(m) = &mut tc
        && let Some(Value::Array(entries)) = m.get_mut("$map")
    {
        for pair in entries.iter_mut() {
            if let Value::Array(p) = pair
                && p.len() == 2
                && cr_svz(&p[0], key)
            {
                p[1] = tc_entry.clone();
                break;
            }
        }
        index_write(state, "toolCalls", tc)?;
    }
    let idx = cr_read(&tc_entry, "index")?;
    let id = cr_read(&tc_entry, "id")?;
    Ok(Some((idx, id)))
}

// state.toolNameMap?.get(block.name) || block.name
fn cr_tool_name(state: &Value, name: &Value) -> Result<Value, String> {
    let tnm = cr_read(state, "toolNameMap")?;
    if tnm.is_null() || js_values::js::is_undefined(&tnm) {
        return Ok(name.clone());
    }
    if !cr_is_map(&tnm) {
        return Err("TypeError: state.toolNameMap?.get is not a function".into());
    }
    let got = cr_map_entries(&tnm)?.iter().find_map(|p| {
        if let Value::Array(pair) = p
            && pair.len() == 2
            && cr_svz(&pair[0], name)
        {
            Some(pair[1].clone())
        } else {
            None
        }
    });
    Ok(cr_or(
        got.unwrap_or_else(js_values::js::undefined),
        name.clone(),
    ))
}

// state.toolCalls?.size > 0 — optional chain + prop read
fn cr_tool_calls_size_gt0(state: &Value) -> Result<bool, String> {
    let tc = cr_read(state, "toolCalls")?;
    if tc.is_null() || js_values::js::is_undefined(&tc) {
        return Ok(false); // undefined > 0 -> false
    }
    let size = if cr_is_map(&tc) {
        cr_map_entries(&tc)?.len() as f64
    } else if matches!(marker(&tc), Some(("$set", _)))
        && let Some(Value::Array(items)) = tc.get("$set")
    {
        items.len() as f64
    } else {
        js_number_value(&cr_read(&tc, "size")?)
    };
    Ok(size > 0.0)
}

// reasoningDelta(text) — withRole=false
fn cr_reasoning_delta(text: &Value) -> Value {
    let mut d = Map::new();
    js_set(&mut d, "reasoning_content", text.clone());
    Value::Object(d)
}

// toOpenAIFinish(reason, "claude")
fn cr_finish(reason: &Value) -> Value {
    let r = if cr_str_eq(reason, "end_turn") || cr_str_eq(reason, "stop_sequence") {
        "stop"
    } else if cr_str_eq(reason, "max_tokens") {
        "length"
    } else if cr_str_eq(reason, "tool_use") {
        "tool_calls"
    } else if cr_str_eq(reason, "refusal") {
        "content_filter"
    } else {
        "stop"
    };
    val_of_str(r)
}

// toOpenAIUsage(raw, "claude") -> usage Value | null
fn cr_openai_usage(raw: &Value) -> Value {
    if raw.is_null() || js_typeof(raw) != "object" {
        return Value::Null;
    }
    let input = usage_n(usage_prop(raw, "input_tokens"));
    let output = usage_n(usage_prop(raw, "output_tokens"));
    let cache_read = usage_n(usage_prop(raw, "cache_read_input_tokens"));
    let cache_create = usage_n(usage_prop(raw, "cache_creation_input_tokens"));
    let prompt = input + cache_read + cache_create;
    // buildUsage — claude never passes reasoningTokens
    let mut u = Map::new();
    js_set(&mut u, "prompt_tokens", js_values::js::number(prompt));
    js_set(&mut u, "completion_tokens", js_values::js::number(output));
    js_set(
        &mut u,
        "total_tokens",
        js_values::js::number(prompt + output),
    );
    if cache_read > 0.0 || cache_create > 0.0 {
        let mut det = Map::new();
        if cache_read > 0.0 {
            js_set(&mut det, "cached_tokens", js_values::js::number(cache_read));
        }
        if cache_create > 0.0 {
            js_set(
                &mut det,
                "cache_creation_tokens",
                js_values::js::number(cache_create),
            );
        }
        js_set(&mut u, "prompt_tokens_details", Value::Object(det));
    }
    Value::Object(u)
}

fn cr_inner(chunk: &Value, state: &mut Value, now: &Value) -> Result<Value, String> {
    if !js_truthy(chunk) {
        return Ok(Value::Null);
    }
    let mut results: Vec<Value> = Vec::new();
    let event = cr_read(chunk, "type")?;

    // createChunk(delta, finishReason) — state.messageId/model reads throw on
    // nullish state like the original.
    let make_chunk = |state: &Value, delta: Value, finish: Value| -> Result<Value, String> {
        // literal order: id (messageId) -> created -> model
        let id = chatcmpl_id(state)?;
        let model = cr_read(state, "model")?;
        Ok(build_chunk(
            &id,
            &created_seconds(now),
            &model,
            delta,
            finish,
        ))
    };

    if cr_str_eq(&event, "message_start") {
        let message = opt_chain_read(chunk, "message")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let mid = opt_chain_read(&message, "id")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let new_id = cr_or(mid, msg_id(now)?);
        index_write(state, "messageId", new_id)?;
        let model = opt_chain_read(&message, "model")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        index_write(state, "model", model)?;
        index_write(state, "toolCallIndex", js_values::js::number(0.0))?;

        let start_usage = opt_chain_read(&message, "usage")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if js_truthy(&start_usage) && js_typeof(&start_usage) == "object" {
            let it = opt_chain_read(&start_usage, "input_tokens")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let crt = opt_chain_read(&start_usage, "cache_read_input_tokens")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let cct = opt_chain_read(&start_usage, "cache_creation_input_tokens")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let is_num = |v: &Value| js_typeof(v) == "number";
            let input_tokens = if is_num(&it) {
                it
            } else {
                js_values::js::number(0.0)
            };
            let cache_read = if is_num(&crt) {
                crt
            } else {
                js_values::js::number(0.0)
            };
            let cache_create = if is_num(&cct) {
                cct
            } else {
                js_values::js::number(0.0)
            };
            let fi = js_number_value(&input_tokens);
            let fr = js_number_value(&cache_read);
            let fc = js_number_value(&cache_create);
            let prompt = fi + fr + fc;
            let mut usage = Map::new();
            js_set(&mut usage, "prompt_tokens", js_values::js::number(prompt));
            js_set(&mut usage, "completion_tokens", js_values::js::number(0.0));
            js_set(&mut usage, "total_tokens", js_values::js::number(prompt));
            js_set(&mut usage, "input_tokens", input_tokens);
            js_set(&mut usage, "output_tokens", js_values::js::number(0.0));
            if fr > 0.0 {
                js_set(
                    &mut usage,
                    "cache_read_input_tokens",
                    js_values::js::number(fr),
                );
            }
            if fc > 0.0 {
                js_set(
                    &mut usage,
                    "cache_creation_input_tokens",
                    js_values::js::number(fc),
                );
            }
            index_write(state, "usage", Value::Object(usage))?;
        }
        let mut d = Map::new();
        js_set(&mut d, "role", val_of_str("assistant"));
        results.push(make_chunk(state, Value::Object(d), Value::Null)?);
    } else if cr_str_eq(&event, "content_block_start") {
        let block = cr_read(chunk, "content_block")?;
        let bt = opt_chain_read(&block, "type")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if cr_str_eq(&bt, "server_tool_use") {
            let idx = cr_read(chunk, "index")?;
            index_write(state, "serverToolBlockIndex", idx)?;
        } else if cr_str_eq(&bt, "text") {
            index_write(state, "textBlockStarted", Value::Bool(true))?;
        } else if cr_str_eq(&bt, "tool_use") {
            // state.toolCallIndex++ — postfix returns ToNumber(old)
            let old_idx = cr_read(state, "toolCallIndex")?;
            let num = js_to_number(&old_idx);
            index_write(state, "toolCallIndex", js_values::js::number(num + 1.0))?;
            let bname = opt_chain_read(&block, "name")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let tool_name = cr_tool_name(state, &bname)?;
            let bid = opt_chain_read(&block, "id")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let mut f = Map::new();
            js_set(&mut f, "name", tool_name);
            js_set(&mut f, "arguments", val_of_str(""));
            let mut tc = Map::new();
            js_set(&mut tc, "index", js_values::js::number(num));
            js_set(&mut tc, "id", bid);
            js_set(&mut tc, "type", val_of_str("function"));
            js_set(&mut tc, "function", Value::Object(f));
            let tool_call = Value::Object(tc);
            let cidx = cr_read(chunk, "index")?;
            cr_tool_calls_set(state, &cidx, tool_call.clone())?;
            let mut d = Map::new();
            js_set(&mut d, "tool_calls", Value::Array(vec![tool_call]));
            results.push(make_chunk(state, Value::Object(d), Value::Null)?);
        }
    } else if cr_str_eq(&event, "content_block_delta") {
        let cidx = cr_read(chunk, "index")?;
        let stbi = cr_read(state, "serverToolBlockIndex")?;
        if !cr_strict_eq(&cidx, &stbi) {
            let delta = cr_read(chunk, "delta")?;
            let dt = opt_chain_read(&delta, "type")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            if cr_str_eq(&dt, "text_delta") {
                let text = opt_chain_read(&delta, "text")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if js_truthy(&text) {
                    let mut d = Map::new();
                    js_set(&mut d, "content", text);
                    results.push(make_chunk(state, Value::Object(d), Value::Null)?);
                }
            } else if cr_str_eq(&dt, "thinking_delta") {
                let thinking = opt_chain_read(&delta, "thinking")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if js_truthy(&thinking) {
                    results.push(make_chunk(
                        state,
                        cr_reasoning_delta(&thinking),
                        Value::Null,
                    )?);
                }
            } else if cr_str_eq(&dt, "input_json_delta") {
                let pj = opt_chain_read(&delta, "partial_json")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if js_truthy(&pj)
                    && let Some((tidx, tid)) = cr_tool_call_append_args(state, &cidx, &pj)?
                {
                    let mut f = Map::new();
                    js_set(&mut f, "arguments", pj);
                    let mut tc = Map::new();
                    js_set(&mut tc, "index", tidx);
                    js_set(&mut tc, "id", tid);
                    js_set(&mut tc, "function", Value::Object(f));
                    let mut d = Map::new();
                    js_set(&mut d, "tool_calls", Value::Array(vec![Value::Object(tc)]));
                    results.push(make_chunk(state, Value::Object(d), Value::Null)?);
                }
            }
        }
    } else if cr_str_eq(&event, "content_block_stop") {
        let cidx = cr_read(chunk, "index")?;
        let stbi = cr_read(state, "serverToolBlockIndex")?;
        if cr_strict_eq(&cidx, &stbi) {
            index_write(state, "serverToolBlockIndex", js_values::js::number(-1.0))?;
        } else {
            index_write(state, "textBlockStarted", Value::Bool(false))?;
            index_write(state, "thinkingBlockStarted", Value::Bool(false))?;
        }
    } else if cr_str_eq(&event, "message_delta") {
        let usage = cr_read(chunk, "usage")?;
        if js_truthy(&usage) && js_typeof(&usage) == "object" {
            let prev = cr_or(cr_read(state, "usage")?, json!({}));
            // input/cache fields fall back to prev.* || 0; output_tokens
            // falls back to literal 0 (no prev read in the original).
            let input_tokens = {
                let v = opt_chain_read(&usage, "input_tokens")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if js_typeof(&v) == "number" {
                    v
                } else {
                    let pv = opt_chain_read(&prev, "input_tokens")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    cr_or(pv, js_values::js::number(0.0))
                }
            };
            let output_tokens = {
                let v = opt_chain_read(&usage, "output_tokens")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if js_typeof(&v) == "number" {
                    v
                } else {
                    js_values::js::number(0.0)
                }
            };
            let cache_read = {
                let v = opt_chain_read(&usage, "cache_read_input_tokens")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if js_typeof(&v) == "number" {
                    v
                } else {
                    let pv = opt_chain_read(&prev, "cache_read_input_tokens")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    cr_or(pv, js_values::js::number(0.0))
                }
            };
            let cache_create = {
                let v = opt_chain_read(&usage, "cache_creation_input_tokens")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if js_typeof(&v) == "number" {
                    v
                } else {
                    let pv = opt_chain_read(&prev, "cache_creation_input_tokens")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    cr_or(pv, js_values::js::number(0.0))
                }
            };
            let fi = js_number_value(&input_tokens);
            let fo = js_number_value(&output_tokens);
            let fr = js_number_value(&cache_read);
            let fc = js_number_value(&cache_create);
            let prompt = fi + fr + fc;
            let mut usage_obj = Map::new();
            js_set(
                &mut usage_obj,
                "prompt_tokens",
                js_values::js::number(prompt),
            );
            js_set(
                &mut usage_obj,
                "completion_tokens",
                js_values::js::number(fo),
            );
            js_set(
                &mut usage_obj,
                "total_tokens",
                js_values::js::number(prompt + fo),
            );
            js_set(&mut usage_obj, "input_tokens", input_tokens);
            js_set(&mut usage_obj, "output_tokens", output_tokens);
            if fr > 0.0 {
                js_set(
                    &mut usage_obj,
                    "cache_read_input_tokens",
                    js_values::js::number(fr),
                );
            }
            if fc > 0.0 {
                js_set(
                    &mut usage_obj,
                    "cache_creation_input_tokens",
                    js_values::js::number(fc),
                );
            }
            index_write(state, "usage", Value::Object(usage_obj))?;
        }

        let cdelta = opt_chain_read(chunk, "delta")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let stop_reason = opt_chain_read(&cdelta, "stop_reason")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if js_truthy(&stop_reason) {
            let finish = cr_finish(&stop_reason);
            index_write(state, "finishReason", finish.clone())?;
            // refusalNote: stop_reason === "refusal" && stop_details?.explanation
            let is_refusal = cr_str_eq(&stop_reason, "refusal");
            if is_refusal {
                let stop_details = opt_chain_read(&cdelta, "stop_details")?;
                let expl = match stop_details {
                    Some(sd) => opt_chain_read(sd, "explanation")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined),
                    None => js_values::js::undefined(),
                };
                if js_truthy(&expl) {
                    let mut d = Map::new();
                    js_set(&mut d, "content", expl);
                    results.push(make_chunk(state, Value::Object(d), Value::Null)?);
                }
            }
            let final_chunk = make_chunk(state, json!({}), finish)?;
            let susage = cr_read(state, "usage")?;
            if js_truthy(&susage) {
                // toOpenAIUsage({input_tokens: ||0, output_tokens: ||0,
                //   cache_read_input_tokens, cache_creation_input_tokens}, "claude")
                let pick = |k: &str| -> Value {
                    let v = opt_chain_read(&susage, k)
                        .ok()
                        .flatten()
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    cr_or(v, js_values::js::number(0.0))
                };
                // cache_* are passed RAW (no ||0) in the original
                let raw_cache_r = opt_chain_read(&susage, "cache_read_input_tokens")
                    .ok()
                    .flatten()
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let raw_cache_c = opt_chain_read(&susage, "cache_creation_input_tokens")
                    .ok()
                    .flatten()
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let mut raw = Map::new();
                js_set(&mut raw, "input_tokens", pick("input_tokens"));
                js_set(&mut raw, "output_tokens", pick("output_tokens"));
                js_set(&mut raw, "cache_read_input_tokens", raw_cache_r);
                js_set(&mut raw, "cache_creation_input_tokens", raw_cache_c);
                if let Value::Object(mut fc_obj) = final_chunk {
                    js_set(&mut fc_obj, "usage", cr_openai_usage(&Value::Object(raw)));
                    results.push(Value::Object(fc_obj));
                }
            } else {
                results.push(final_chunk);
            }
            index_write(state, "finishReasonSent", Value::Bool(true))?;
        }
    } else if cr_str_eq(&event, "message_stop") {
        let sent = cr_read(state, "finishReasonSent")?;
        if !js_truthy(&sent) {
            let fr = cr_read(state, "finishReason")?;
            let finish = if js_truthy(&fr) {
                fr
            } else if cr_tool_calls_size_gt0(state)? {
                val_of_str("tool_calls")
            } else {
                val_of_str("stop")
            };
            let susage = cr_read(state, "usage")?;
            let base = make_chunk(state, json!({}), finish)?;
            let mut chunk_obj = if let Value::Object(m) = base {
                m
            } else {
                Map::new()
            };
            if js_truthy(&susage) && js_typeof(&susage) == "object" {
                let i = opt_chain_read(&susage, "input_tokens")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let o = opt_chain_read(&susage, "output_tokens")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let fi = cr_or(i, js_values::js::number(0.0));
                let fo = cr_or(o, js_values::js::number(0.0));
                let mut u = Map::new();
                js_set(&mut u, "prompt_tokens", fi.clone());
                js_set(&mut u, "completion_tokens", fo.clone());
                js_set(
                    &mut u,
                    "total_tokens",
                    js_add(&fi, &fo).unwrap_or_else(|_| js_values::js::number(f64::NAN)),
                );
                let mut uo = Map::new();
                js_set(&mut uo, "usage", Value::Object(u));
                for (k, v) in uo {
                    chunk_obj.insert(k, v);
                }
            }
            results.push(Value::Object(chunk_obj));
            index_write(state, "finishReasonSent", Value::Bool(true))?;
        }
    }

    if results.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(Value::Array(results))
    }
}

pub fn claude_to_open_ai_response_value(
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
    let response = cr_inner(&chunk, &mut st, &now)?;
    let st_out = if was_array {
        object_state_to_array(std::mem::take(&mut st))
    } else {
        st
    };
    Ok(serde_json::json!({ "response": response, "state": st_out }))
}

/// Typed wrapper over the `claude_to_open_ai_response_value` engine (former micro-crate lib API).
pub fn claude_to_open_ai_response(
    chunk: &Value,
    state: &Value,
    entropy: &Value,
) -> Result<Value, String> {
    claude_to_open_ai_response_value(chunk.clone(), state.clone(), entropy.clone())
}
