#![forbid(unsafe_code)]

//! OpenAI → CommandCode request translation (sha256 session UUIDs).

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
// ── antigravity-to-openai request domain ────────────────────────────────────
// request/antigravity-to-openai.js — antigravityToOpenAIRequest(model, body,
// stream). Pure: no state, no mutation, no entropy.
// Inlined deps: adjustMaxTokens(+64000/32000), encodeDataUri, collapseTextParts,
// budgetToEffort, ROLE/GEMINI_ROLE/OPENAI_BLOCK constants.

fn cc_read(v: &Value, key: &str) -> Result<Value, String> {
    Ok(js_prop_read(v, key)?
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

fn cc_opt_read(v: &Value, key: &str) -> Result<Value, String> {
    if v.is_null() || js_values::js::is_undefined(v) {
        return Ok(js_values::js::undefined());
    }
    cc_read(v, key)
}

// `a || b` — returns b (even falsy) when a is falsy
fn cc_or(a: Value, b: Value) -> Value {
    if js_truthy(&a) { a } else { b }
}

fn cc_str(v: &Value) -> Result<String, String> {
    Ok(units_str(&js_to_string(v)?))
}

// JS Abstract Relational Comparison (`<`, `<=`, `>`, `>=`).
// $bigint payload → canonical decimal string ("-"? digits).
fn cc_bigint_str(v: &Value) -> Option<String> {
    mark(v, "$bigint")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
}

// Compare two decimal integer strings mathematically.
fn cc_cmp_bigint_str(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    let parse = |s: &str| -> (bool, String) {
        let (neg, rest) = match s.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, s.strip_prefix('+').unwrap_or(s)),
        };
        let digits = rest.trim_start_matches('0');
        (
            neg,
            if digits.is_empty() {
                "0".into()
            } else {
                digits.into()
            },
        )
    };
    let (an, ad) = parse(a);
    let (bn, bd) = parse(b);
    let az = ad == "0";
    let bz = bd == "0";
    if az && bz {
        return Equal;
    }
    if an != bn {
        // negative < non-negative (zero counts as non-negative)
        return if an { Less } else { Greater };
    }
    let c = ad.len().cmp(&bd.len()).then_with(|| ad.cmp(&bd));
    if an { c.reverse() } else { c }
}

// Ordering of a decimal bigint vs a finite f64 (mathematical).
// i128 exact path when the bigint fits; floor() trick for fractional f.
fn cc_cmp_bigint_f64(bi: &str, f: f64) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering::*;
    if f.is_nan() {
        return None;
    }
    if f == f64::INFINITY {
        return Some(Less);
    }
    if f == f64::NEG_INFINITY {
        return Some(Greater);
    }
    if let Ok(b) = bi.parse::<i128>() {
        let ff = f.floor();
        if ff.abs() < 1e38 {
            let fi = ff as i128; // exact: ff is integral and in range
            return Some(match b.cmp(&fi) {
                Less => Less,       // b < floor(f) <= f
                Greater => Greater, // b > floor(f) => b >= floor(f)+1 > f
                Equal => {
                    if f == ff {
                        Equal
                    } else {
                        Less // b == floor(f) < f (f fractional)
                    }
                }
            });
        }
    }
    // Fallback: f64 approximation (huge bigint or huge f).
    let bf = bi.parse::<f64>().unwrap_or(if bi.starts_with('-') {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    });
    bf.partial_cmp(&f)
}

// StringToBigInt for the mixed BigInt/String relational case: trims JS
// whitespace, optional sign, decimal digits only; "" → 0. Throws
// SyntaxError on anything else (e.g. "20.5", "abc").
fn cc_string_to_bigint(s: &Value) -> Result<String, String> {
    let units = string_units_of(s);
    let text = String::from_utf16_lossy(&units);
    let t = text.trim();
    let (neg, digits) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if digits.is_empty() {
        // "" (or whitespace-only) → 0n; a lone sign is a SyntaxError.
        return if t.is_empty() {
            Ok("0".into())
        } else {
            Err(format!("SyntaxError: Cannot convert {text} to a BigInt"))
        };
    }
    if !digits.bytes().all(|c| c.is_ascii_digit()) {
        return Err(format!("SyntaxError: Cannot convert {text} to a BigInt"));
    }
    let trimmed = digits.trim_start_matches('0');
    let body = if trimmed.is_empty() { "0" } else { trimmed };
    Ok(if neg && body != "0" {
        format!("-{body}")
    } else {
        body.to_string()
    })
}

// JS Abstract Relational Comparison (`<`, `<=`, `>`, `>=`) — BigInt-aware:
// both-strings → UTF-16 code-unit order; BigInt involved → mathematical
// comparison (String operand → StringToBigInt, may throw SyntaxError);
// else ToNumber both, NaN → false.
fn cc_rel(a: &Value, b: &Value, op: u8) -> Result<bool, String> {
    if js_typeof(a) == "string" && js_typeof(b) == "string" {
        let au = string_units_of(a);
        let bu = string_units_of(b);
        return Ok(match op {
            b'<' => au < bu,
            b'l' => au <= bu,
            b'>' => au > bu,
            _ => au >= bu,
        });
    }
    let a_big = js_typeof(a) == "bigint";
    let b_big = js_typeof(b) == "bigint";
    if a_big || b_big {
        // Mixed BigInt/String → StringToBigInt (throws on non-integer).
        let mut sa = cc_bigint_str(a);
        let mut sb = cc_bigint_str(b);
        if a_big && js_typeof(b) == "string" {
            sb = Some(cc_string_to_bigint(b)?);
        }
        if b_big && js_typeof(a) == "string" {
            sa = Some(cc_string_to_bigint(a)?);
        }
        if let (Some(x), Some(y)) = (&sa, &sb) {
            // both bigint → exact decimal compare
            let ord = cc_cmp_bigint_str(x, y);
            return Ok(match op {
                b'<' => ord == std::cmp::Ordering::Less,
                b'l' => ord != std::cmp::Ordering::Greater,
                b'>' => ord == std::cmp::Ordering::Greater,
                _ => ord != std::cmp::Ordering::Less,
            });
        }
        // BigInt vs Number/other → mathematical compare; other side via
        // ToNumber (objects → NaN mostly, undefined → NaN).
        let (bi, other) = if a_big {
            (sa.unwrap_or_default(), b)
        } else {
            (sb.unwrap_or_default(), a)
        };
        let f = js_to_number(other);
        let ord = cc_cmp_bigint_f64(&bi, f);
        return Ok(match ord {
            None => false,
            Some(o) => match op {
                b'<' => o == std::cmp::Ordering::Less,
                b'l' => o != std::cmp::Ordering::Greater,
                b'>' => o == std::cmp::Ordering::Greater,
                _ => o != std::cmp::Ordering::Less,
            },
        });
    }
    let (x, y) = (js_to_number(a), js_to_number(b));
    if x.is_nan() || y.is_nan() {
        return Ok(false);
    }
    Ok(match op {
        b'<' => x < y,
        b'l' => x <= y,
        b'>' => x > y,
        _ => x >= y,
    })
}

// `Number(v)` constructor semantics — unlike ToNumber (js_to_number), the
// Number() call converts BigInt to its numeric value instead of throwing.
fn cc_number_ctor(v: &Value) -> f64 {
    if js_typeof(v) == "bigint" {
        return cc_bigint_str(v)
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(f64::NAN);
    }
    js_to_number(v)
}

// for..of: arrays → elements; strings ($utf16-aware) → code points;
// $map → [k,v] entry pairs; $set → items; $bytes/$buffer → byte numbers;
// anything else → TypeError with the source expression name.
fn cc_iterate(v: &Value, expr: &str) -> Result<Vec<Value>, String> {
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
            if let Value::Array(a) = v {
                return Ok(a.clone());
            }
            if let Some(Value::Array(entries)) = mark(v, "$map") {
                return Ok(entries.clone());
            }
            if let Some(Value::Array(items)) = mark(v, "$set") {
                return Ok(items.clone());
            }
            if let Some(tag @ ("$bytes" | "$buffer")) = marker(v).map(|(k, _)| k)
                && let Some(b) = mark(v, tag).and_then(|x| x.as_array())
            {
                return Ok(b
                    .iter()
                    .map(|n| n.as_u64().map(|u| json!(u)).unwrap_or(Value::Null))
                    .collect());
            }
            Err(format!("TypeError: {expr} is not iterable"))
        }
        _ => Err(format!("TypeError: {expr} is not iterable")),
    }
}

// Array.prototype.join(sep) — ToString each element; null/undefined → ""
fn cc_join(arr: &[Value], sep: &str) -> Result<Vec<u16>, String> {
    let mut out: Vec<u16> = Vec::new();
    for (i, el) in arr.iter().enumerate() {
        if i > 0 {
            out.extend(u16s(sep));
        }
        if el.is_null() || js_values::js::is_undefined(el) {
            continue;
        }
        out.extend(js_to_string(el)?);
    }
    Ok(out)
}

// encodeDataUri(mimeType, base64)
// ── openai-to-commandcode request domain ────────────────────────────────────
// request/openai-to-commandcode.js — openaiToCommandCodeRequest(model, body,
// stream, credentials). Staged contract adds trailing `entropy` = {now, uuid}
// replacing `new Date()` and `randomUUID()`; process.cwd()/process.platform
// are read natively (same-process env).
// Inlined deps: flattenText, toNativeImageBlock, toContentBlocks, safeParseJson,
// convertMessages(+toolCallIdToName Map), convertTools, toCommandCodeSessionUuid
// (sha256), parseDataUri/encodeDataUri, ROLE/OPENAI_BLOCK/CLAUDE_BLOCK consts,
// COMMAND_CODE_MAX_TOKENS=64000.

fn cc_nullish(v: &Value) -> bool {
    loose_nullish(v)
}

// `a ?? b`
fn cc_q(q: &Value, alt: Value) -> Value {
    if cc_nullish(q) { alt } else { q.clone() }
}

// JS String.prototype.trim whitespace: WhiteSpace + LineTerminator + FEFF.
fn js_trim_unit(u: u16) -> bool {
    let c = char::from_u32(u as u32).unwrap_or('\u{FFFD}');
    c.is_whitespace() || u == 0xFEFF
}

fn js_trim_units(u: &[u16]) -> Vec<u16> {
    let mut s = 0;
    let mut e = u.len();
    while s < e && js_trim_unit(u[s]) {
        s += 1;
    }
    while e > s && js_trim_unit(u[e - 1]) {
        e -= 1;
    }
    u[s..e].to_vec()
}

// parseDataUri(url) — /^data:([^;]+);base64,([\s\S]+)$/
fn cc_parse_data_uri(url: &Value) -> Result<Option<Value>, String> {
    if js_typeof(url) != "string" {
        return Ok(None);
    }
    let units = string_units_of(url);
    let s = units_str(&units);
    if !s.starts_with("data:") {
        return Ok(None);
    }
    // mime = [^;]+ up to first ';' — must be non-empty and followed by ";base64,"
    let rest = &s[5..];
    let semi = match rest.find(';') {
        Some(i) => i,
        None => return Ok(None),
    };
    let mime = &rest[..semi];
    if mime.is_empty() {
        return Ok(None);
    }
    let after = &rest[semi..];
    if !after.starts_with(";base64,") {
        return Ok(None);
    }
    let payload = &after[";base64,".len()..];
    if payload.is_empty() {
        return Ok(None);
    }
    // Re-slice on UTF-16 units to preserve lone surrogates.
    let mime_u: Vec<u16> = mime.encode_utf16().collect();
    let payload_u: Vec<u16> = payload.encode_utf16().collect();
    let mut m = Map::new();
    js_set(&mut m, "mimeType", val_of(&mime_u));
    js_set(&mut m, "base64", val_of(&payload_u));
    Ok(Some(Value::Object(m)))
}

// encodeDataUri(mimeType, base64) — template literal ToString on both args.
fn cc_encode_data_uri(mime: &Value, data: &Value) -> Result<Value, String> {
    let m = js_to_string(mime)?;
    let d = js_to_string(data)?;
    let mut out = u16s("data:");
    out.extend(m);
    out.extend(u16s(";base64,"));
    out.extend(d);
    Ok(val_of(&out))
}

// flattenText(content) -> string Value
fn cc_flatten_text(content: &Value) -> Result<Value, String> {
    if cc_nullish(content) {
        return Ok(val_of_str(""));
    }
    if js_typeof(content) == "string" {
        return Ok(content.clone());
    }
    if let Value::Array(a) = content {
        let mut parts: Vec<Value> = Vec::new();
        for p in a {
            if js_typeof(p) == "string" {
                parts.push(p.clone());
            } else if js_truthy(p) && js_typeof(p) == "object" {
                let t = cc_read(p, "text")?;
                if js_typeof(&t) == "string" {
                    parts.push(t);
                }
            }
        }
        let joined = cc_join(&parts, "\n")?;
        return Ok(val_of(&joined));
    }
    let s = js_to_string(content)?;
    Ok(val_of(&s))
}

// toNativeImageBlock(part) -> object or null
fn cc_to_native_image_block(part: &Value) -> Result<Option<Value>, String> {
    if !js_truthy(part) || js_typeof(part) != "object" {
        return Ok(None);
    }
    let ptype = cc_read(part, "type")?;

    if cc_str(&ptype)? == "image_url" {
        let iu = cc_read(part, "image_url")?;
        let url = if js_typeof(&iu) == "string" {
            iu
        } else {
            // image_url?.url — optional chain on the image_url value
            match opt_chain_read(&iu, "url")? {
                Some(v) => v.clone(),
                None => js_values::js::undefined(),
            }
        };
        let parsed = cc_parse_data_uri(&url)?;
        let Some(parsed) = parsed else {
            return Ok(None);
        };
        let pm = cc_read(&parsed, "mimeType")?;
        let pb = cc_read(&parsed, "base64")?;
        let image = cc_encode_data_uri(&pm, &pb)?;
        let mut m = Map::new();
        js_set(&mut m, "type", val_of_str("image"));
        js_set(&mut m, "image", image);
        js_set(&mut m, "mimeType", pm.clone());
        js_set(&mut m, "mediaType", pm);
        return Ok(Some(Value::Object(m)));
    }

    let pt = cc_str(&ptype)?;
    if pt == "image" {
        let image_v = cc_read(part, "image")?;
        let is_data = js_typeof(&image_v) == "string"
            && string_units_of(&image_v).starts_with(&u16s("data:"));
        if is_data {
            let parsed = cc_parse_data_uri(&image_v)?;
            // mime = part.mimeType || parsed?.mimeType || "image/png"
            let pmt = cc_read(part, "mimeType")?;
            let parsed_mime = match &parsed {
                Some(p) => match opt_chain_read(p, "mimeType")? {
                    Some(v) => v.clone(),
                    None => js_values::js::undefined(),
                },
                None => js_values::js::undefined(),
            };
            let mime = cc_or(cc_or(pmt, parsed_mime), val_of_str("image/png"));
            let mut m = Map::new();
            js_set(&mut m, "type", val_of_str("image"));
            js_set(&mut m, "image", image_v);
            js_set(&mut m, "mimeType", mime.clone());
            js_set(&mut m, "mediaType", mime);
            return Ok(Some(Value::Object(m)));
        }
        let source = cc_read(part, "source")?;
        // source?.type === "base64" && typeof source.data === "string"
        let st = match opt_chain_read(&source, "type")? {
            Some(v) => v.clone(),
            None => js_values::js::undefined(),
        };
        if cc_str(&st)? == "base64" {
            let sdata = match opt_chain_read(&source, "data")? {
                Some(v) => v.clone(),
                None => js_values::js::undefined(),
            };
            if js_typeof(&sdata) == "string" {
                let smt = cc_read(&source, "media_type")?;
                let mime = cc_or(smt, val_of_str("image/png"));
                let image = cc_encode_data_uri(&mime, &sdata)?;
                let mut m = Map::new();
                js_set(&mut m, "type", val_of_str("image"));
                js_set(&mut m, "image", image);
                js_set(&mut m, "mimeType", mime.clone());
                js_set(&mut m, "mediaType", mime);
                return Ok(Some(Value::Object(m)));
            }
        }
    }
    Ok(None)
}

// toContentBlocks(content) -> array of blocks
fn cc_to_content_blocks(content: &Value) -> Result<Value, String> {
    let empty_text = || {
        let mut m = Map::new();
        js_set(&mut m, "type", val_of_str("text"));
        js_set(&mut m, "text", val_of_str(""));
        Value::Object(m)
    };
    if cc_nullish(content) {
        return Ok(Value::Array(vec![empty_text()]));
    }
    if js_typeof(content) == "string" {
        let mut m = Map::new();
        js_set(&mut m, "type", val_of_str("text"));
        js_set(&mut m, "text", content.clone());
        return Ok(Value::Array(vec![Value::Object(m)]));
    }
    if let Value::Array(a) = content {
        let mut blocks: Vec<Value> = Vec::new();
        for part in a {
            if js_typeof(part) == "string" {
                let mut m = Map::new();
                js_set(&mut m, "type", val_of_str("text"));
                js_set(&mut m, "text", part.clone());
                blocks.push(Value::Object(m));
            } else if js_truthy(part) && js_typeof(part) == "object" {
                let ptype = cc_read(part, "type")?;
                let ptext = cc_read(part, "text")?;
                if cc_str(&ptype)? == "text" && js_typeof(&ptext) == "string" {
                    let mut m = Map::new();
                    js_set(&mut m, "type", val_of_str("text"));
                    js_set(&mut m, "text", ptext);
                    blocks.push(Value::Object(m));
                } else {
                    match cc_to_native_image_block(part)? {
                        Some(img) => blocks.push(img),
                        None => {
                            if js_typeof(&ptext) == "string" {
                                let mut m = Map::new();
                                js_set(&mut m, "type", val_of_str("text"));
                                js_set(&mut m, "text", ptext);
                                blocks.push(Value::Object(m));
                            }
                        }
                    }
                }
            }
        }
        if blocks.is_empty() {
            blocks.push(empty_text());
        }
        return Ok(Value::Array(blocks));
    }
    let s = js_to_string(content)?;
    let mut m = Map::new();
    js_set(&mut m, "type", val_of_str("text"));
    js_set(&mut m, "text", val_of(&s));
    Ok(Value::Array(vec![Value::Object(m)]))
}

// safeParseJson(s)
fn cc_safe_parse_json(s: &Value) -> Result<Value, String> {
    if cc_nullish(s) {
        return Ok(Value::Object(Map::new()));
    }
    if js_typeof(s) != "string" {
        return Ok(s.clone());
    }
    let trimmed = js_trim_units(&string_units_of(s));
    if trimmed.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let text = units_str(&trimmed);
    match js_json_parse(&text) {
        Ok(parsed) => {
            if js_truthy(&parsed) && js_typeof(&parsed) == "object" {
                Ok(parsed)
            } else {
                let mut m = Map::new();
                js_set(&mut m, "value", parsed);
                Ok(Value::Object(m))
            }
        }
        Err(_) => {
            let mut m = Map::new();
            js_set(&mut m, "raw", s.clone());
            Ok(Value::Object(m))
        }
    }
}

// SameValueZero-ish equality for the internal toolCallIdToName map.
// Objects compare by deep JSON equality (wire loses identity — approximation).
fn cc_svz_eq(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
        ("number", "number") => {
            let fa = js_to_number(a);
            let fb = js_to_number(b);
            if fa.is_nan() && fb.is_nan() {
                return true;
            }
            fa == fb // +0 == -0 in IEEE
        }
        ("string", "string") => string_units_of(a) == string_units_of(b),
        ("bigint", "bigint") => cc_bigint_str(a) == cc_bigint_str(b),
        ("boolean", "boolean") => a == b,
        ("undefined", "undefined") => true,
        ("object", "object") => {
            if a.is_null() || b.is_null() {
                return a.is_null() && b.is_null();
            }
            // deep equality approximation for object keys
            serde_json::to_string(a).ok() == serde_json::to_string(b).ok()
        }
        _ => false,
    }
}

// convertMessages(messages = []) -> { messages, system }
fn cc_convert_messages(messages: &Value) -> Result<Value, String> {
    // default param: undefined -> []
    let messages = if js_values::js::is_undefined(messages) {
        Value::Array(vec![])
    } else {
        messages.clone()
    };
    let mut out: Vec<Value> = Vec::new();
    let mut system_texts: Vec<Value> = Vec::new();
    // toolCallIdToName: Vec<(id, name)> preserving insertion, Map.set overwrites.
    let mut id_to_name: Vec<(Value, Value)> = Vec::new();

    // pass 1
    for m in cc_iterate(&messages, "messages")? {
        // m?.role === "assistant" && Array.isArray(m.tool_calls)
        let role = match opt_chain_read(&m, "role")? {
            Some(v) => v.clone(),
            None => js_values::js::undefined(),
        };
        if cc_str(&role)? == "assistant" {
            let tcs = cc_read(&m, "tool_calls")?;
            if let Value::Array(tcs) = &tcs {
                for tc in tcs {
                    // name = tc?.function?.name || tc?.name
                    let fname = match opt_chain_read(tc, "function")? {
                        Some(f) => match opt_chain_read(f, "name")? {
                            Some(v) => v.clone(),
                            None => js_values::js::undefined(),
                        },
                        None => js_values::js::undefined(),
                    };
                    let tname = match opt_chain_read(tc, "name")? {
                        Some(v) => v.clone(),
                        None => js_values::js::undefined(),
                    };
                    let name = cc_or(fname, tname);
                    // tc?.id && name
                    let tid = match opt_chain_read(tc, "id")? {
                        Some(v) => v.clone(),
                        None => js_values::js::undefined(),
                    };
                    if js_truthy(&tid) && js_truthy(&name) {
                        // Map.set — replace existing key (SameValueZero)
                        if let Some(slot) = id_to_name.iter_mut().find(|(k, _)| cc_svz_eq(k, &tid))
                        {
                            slot.1 = name;
                        } else {
                            id_to_name.push((tid, name));
                        }
                    }
                }
            }
        }
    }

    // pass 2
    for m in cc_iterate(&messages, "messages")? {
        if !js_truthy(&m) {
            continue;
        }
        let role = cc_read(&m, "role")?;
        let rt = cc_str(&role)?;

        if rt == "system" {
            let t = cc_flatten_text(&cc_read(&m, "content")?)?;
            if js_truthy(&t) {
                system_texts.push(t);
            }
            continue;
        }

        if rt == "tool" {
            let content = cc_read(&m, "content")?;
            let value = if js_typeof(&content) == "string" {
                content
            } else {
                cc_flatten_text(&content)?
            };
            // isError = Boolean(m.is_error || m.status === "error")
            let status = cc_read(&m, "status")?;
            let status_is_error = Value::Bool(cc_str(&status)? == "error");
            let or_val = cc_or(cc_read(&m, "is_error")?, status_is_error);
            let is_error_bool = js_truthy(&or_val);

            // toolName = m.name || (m.tool_call_id ? map.get : null) || "unknown"
            let mname = cc_read(&m, "name")?;
            let tcid_for_name = cc_read(&m, "tool_call_id")?;
            let mapped = if js_truthy(&tcid_for_name) {
                id_to_name
                    .iter()
                    .find(|(k, _)| cc_svz_eq(k, &tcid_for_name))
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(js_values::js::undefined)
            } else {
                Value::Null
            };
            let tool_name = cc_or(cc_or(mname, mapped), val_of_str("unknown"));
            let tcid = cc_read(&m, "tool_call_id")?;
            let tool_call_id = cc_or(tcid, val_of_str(""));

            let mut out_block = Map::new();
            js_set(&mut out_block, "type", val_of_str("tool-result"));
            js_set(&mut out_block, "toolCallId", tool_call_id);
            js_set(&mut out_block, "toolName", tool_name);
            let mut output = Map::new();
            js_set(
                &mut output,
                "type",
                val_of_str(if is_error_bool { "error-text" } else { "text" }),
            );
            js_set(&mut output, "value", value);
            js_set(&mut out_block, "output", Value::Object(output));
            let mut msg = Map::new();
            js_set(&mut msg, "role", val_of_str("tool"));
            js_set(
                &mut msg,
                "content",
                Value::Array(vec![Value::Object(out_block)]),
            );
            out.push(Value::Object(msg));
            continue;
        }

        if rt == "assistant" {
            let mut blocks: Vec<Value> = Vec::new();
            // rc = m.reasoning_content || m.thought || m.reasoning
            let rc = cc_or(
                cc_or(cc_read(&m, "reasoning_content")?, cc_read(&m, "thought")?),
                cc_read(&m, "reasoning")?,
            );
            if js_truthy(&rc) && js_typeof(&rc) == "string" {
                let trimmed = js_trim_units(&string_units_of(&rc));
                if !trimmed.is_empty() {
                    let mut b = Map::new();
                    js_set(&mut b, "type", val_of_str("reasoning"));
                    js_set(&mut b, "text", rc);
                    blocks.push(Value::Object(b));
                }
            }
            let text = cc_flatten_text(&cc_read(&m, "content")?)?;
            if js_truthy(&text) {
                let mut b = Map::new();
                js_set(&mut b, "type", val_of_str("text"));
                js_set(&mut b, "text", text);
                blocks.push(Value::Object(b));
            }
            let tcs = cc_read(&m, "tool_calls")?;
            if let Value::Array(tcs) = &tcs {
                for tc in tcs {
                    // const fn = tc.function || {}  — tc null throws here
                    let fn_v = cc_or(cc_read(tc, "function")?, json!({}));
                    // name = fn.name || tc.name || ""
                    let fn_name = cc_read(&fn_v, "name")?;
                    let tc_name = cc_read(tc, "name")?;
                    let name = cc_or(cc_or(fn_name, tc_name), val_of_str(""));
                    // input = safeParseJson(fn.arguments ?? tc.input)
                    let fn_args = cc_read(&fn_v, "arguments")?;
                    let tc_input = cc_read(tc, "input")?;
                    let arg = cc_q(&fn_args, tc_input);
                    let input = cc_safe_parse_json(&arg)?;
                    let tcid = cc_read(tc, "id")?;
                    let tool_call_id = cc_or(tcid, val_of_str(""));
                    let mut b = Map::new();
                    js_set(&mut b, "type", val_of_str("tool-call"));
                    js_set(&mut b, "toolCallId", tool_call_id);
                    js_set(&mut b, "toolName", name);
                    js_set(&mut b, "input", input);
                    blocks.push(Value::Object(b));
                }
            }
            let content_val = if blocks.is_empty() {
                let mut m2 = Map::new();
                js_set(&mut m2, "type", val_of_str("text"));
                js_set(&mut m2, "text", val_of_str(""));
                Value::Array(vec![Value::Object(m2)])
            } else {
                Value::Array(blocks)
            };
            let mut msg = Map::new();
            js_set(&mut msg, "role", val_of_str("assistant"));
            js_set(&mut msg, "content", content_val);
            out.push(Value::Object(msg));
            continue;
        }

        // default -> user
        let content = cc_to_content_blocks(&cc_read(&m, "content")?)?;
        let mut msg = Map::new();
        js_set(&mut msg, "role", val_of_str("user"));
        js_set(&mut msg, "content", content);
        out.push(Value::Object(msg));
    }

    // system = systemTexts.join("\n\n")
    let sys_joined = cc_join(&system_texts, "\n\n")?;
    let mut res = Map::new();
    js_set(&mut res, "messages", Value::Array(out));
    js_set(&mut res, "system", val_of(&sys_joined));
    Ok(Value::Object(res))
}

// convertTools(tools) -> array or undefined
fn cc_convert_tools(tools: &Value) -> Result<Value, String> {
    let empty = || js_values::js::undefined();
    let Value::Array(tarr) = tools else {
        return Ok(empty());
    };
    if tarr.is_empty() {
        return Ok(empty());
    }
    let mut result: Vec<Value> = Vec::new();
    for t in tarr {
        if !js_truthy(t) {
            continue;
        }
        let ttype = cc_read(t, "type")?;
        let tfunc = cc_read(t, "function")?;
        if cc_str(&ttype)? == "function" && js_truthy(&tfunc) {
            // { name: t.function.name, description, input_schema: parameters || {type:"object"} }
            let fname = cc_read(&tfunc, "name")?;
            let fdesc = cc_read(&tfunc, "description")?;
            let fparams = cc_read(&tfunc, "parameters")?;
            let schema = cc_or(fparams, json!({"type": "object"}));
            let mut r = Map::new();
            js_set(&mut r, "name", fname);
            js_set(&mut r, "description", fdesc);
            js_set(&mut r, "input_schema", schema);
            result.push(Value::Object(r));
        } else {
            let tname = cc_read(t, "name")?;
            let tdesc = cc_read(t, "description")?;
            let tis = cc_read(t, "input_schema")?;
            let tparams = cc_read(t, "parameters")?;
            // t.name && (t.input_schema || t.parameters)
            let schema = cc_or(tis, tparams);
            if js_truthy(&tname) && js_truthy(&schema) {
                let mut r = Map::new();
                js_set(&mut r, "name", tname);
                js_set(&mut r, "description", tdesc);
                js_set(&mut r, "input_schema", schema);
                result.push(Value::Object(r));
            }
        }
    }
    if result.is_empty() {
        return Ok(empty());
    }
    Ok(Value::Array(result))
}

// toCommandCodeSessionUuid(sessionId) — sha256 path or entropy.uuid.
fn cc_session_uuid(session: &Value, uuid: &Value) -> Result<Value, String> {
    if !js_truthy(session) {
        return Ok(uuid.clone());
    }
    let s = js_to_string(session)?;
    let text = String::from_utf16_lossy(&s);
    use sha2::Digest;
    let digest = sha2::Sha256::digest(text.as_bytes());
    let h: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    // variant = ((parseInt(h[16],16) & 3) | 8).toString(16)
    let hv = u32::from_str_radix(&h[16..17], 16).unwrap_or(0);
    let variant = format!("{:x}", (hv & 3) | 8);
    let uuid_str = format!(
        "{}-{}-4{}-{}{}-{}",
        &h[0..8],
        &h[8..12],
        &h[13..16],
        variant,
        &h[17..20],
        &h[20..32]
    );
    Ok(val_of_str(&uuid_str))
}

// `new Date(v)` argument coercion -> epoch ms (or error).
// number -> ms; boolean/null -> ToNumber; undefined/object(non-Date) -> NaN;
// string -> Date.parse (approximation: treated as NaN — the staged contract
// supplies ms numbers; non-date strings also yield NaN -> RangeError anyway);
// bigint -> TypeError (ToNumber throws); $date -> its ms.
fn cc_date_ctor_ms(v: &Value) -> Result<f64, String> {
    match js_typeof(v) {
        "number" => Ok(js_to_number(v)),
        "bigint" => Err("TypeError: Cannot convert a BigInt value to a number".to_string()),
        "string" => Ok(f64::NAN), // Date.parse approximation — see header note
        "boolean" => Ok(if v == &Value::Bool(true) { 1.0 } else { 0.0 }),
        "undefined" => Ok(f64::NAN),
        "object" => {
            if v == &Value::Null {
                Ok(0.0)
            } else if let Some(ms) = date_ms(v) {
                Ok(ms)
            } else {
                Ok(f64::NAN) // ToPrimitive -> string -> Date.parse ~ NaN
            }
        }
        _ => Ok(f64::NAN),
    }
}

// new Date(now).toISOString().slice(0,10) — now is ms epoch (number).
fn cc_iso_date_slice(now: &Value) -> Result<String, String> {
    let ms = cc_date_ctor_ms(now)?;
    if !ms.is_finite() || ms.abs() > 8.64e15 {
        return Err("RangeError: Invalid time value".to_string());
    }
    let days = (ms / 86_400_000.0).floor() as i64;
    let rem = ms - (days as f64) * 86_400_000.0;
    // civil_from_days (Howard Hinnant)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let secs = (rem / 1000.0).floor() as i64;
    let _millis = (rem - secs as f64 * 1000.0).round() as i64;
    let hour = secs / 3600;
    let minute = (secs % 3600) / 60;
    let sec = secs % 60;
    // toISOString year format: 0..=9999 -> %04d; else sign + 6 digits
    let ystr = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else if year < 0 {
        format!("-{:06}", -year)
    } else {
        format!("+{year:06}")
    };
    // slice(0,10) of "YYYY-MM-DDTHH:MM:SS.sssZ" — first 10 chars
    let iso = format!("{ystr}-{m:02}-{d:02}T{hour:02}:{minute:02}:{sec:02}.000Z");
    Ok(iso.chars().take(10).collect())
}

pub fn openai_to_command_code_request_value(
    model: Value,
    body: Value,
    stream: Value,
    credentials: Value,
    entropy: Value,
) -> Result<Value, String> {
    // convertMessages(body.messages) — body null throws on .messages read
    let bmessages = cc_read(&body, "messages")?;
    let conv = cc_convert_messages(&bmessages)?;
    let messages = cc_read(&conv, "messages")?;
    let system = cc_read(&conv, "system")?;

    // params literal — key order: model, messages, stream, max_tokens, temperature
    let mut params = Map::new();
    js_set(&mut params, "model", model);
    js_set(&mut params, "messages", messages);
    // stream !== false — only literal false maps to false
    if let Value::Bool(false) = stream {
        params.insert("stream".to_string(), Value::Bool(false));
    } else {
        params.insert("stream".to_string(), Value::Bool(true));
    }
    let mt1 = cc_read(&body, "max_tokens")?;
    let mt2 = cc_read(&body, "max_output_tokens")?;
    let max_tokens = cc_q(&cc_q(&mt1, mt2), json!(64000));
    js_set(&mut params, "max_tokens", max_tokens);
    let temp = cc_read(&body, "temperature")?;
    js_set(&mut params, "temperature", cc_q(&temp, json!(0.3)));

    if js_truthy(&system) {
        js_set(&mut params, "system", system);
    }

    let tools = cc_read(&body, "tools")?;
    let tools_conv = cc_convert_tools(&tools)?;
    if !js_values::js::is_undefined(&tools_conv) {
        js_set(&mut params, "tools", tools_conv);
    }
    let top_p = cc_read(&body, "top_p")?;
    // body.top_p != null — loose: only null/undefined excluded
    if !cc_nullish(&top_p) {
        js_set(&mut params, "top_p", top_p);
    }

    // effort = reasoning_effort ?? output_config?.effort ??
    //          (typeof reasoning === "object" ? reasoning?.effort : null)
    let re = cc_read(&body, "reasoning_effort")?;
    let oc = cc_read(&body, "output_config")?;
    let oc_effort = match opt_chain_read(&oc, "effort")? {
        Some(v) => v.clone(),
        None => js_values::js::undefined(),
    };
    let reasoning = cc_read(&body, "reasoning")?;
    let reasoning_effort = if js_typeof(&reasoning) == "object" {
        match opt_chain_read(&reasoning, "effort")? {
            Some(v) => v.clone(),
            None => js_values::js::undefined(),
        }
    } else {
        Value::Null
    };
    let effort = cc_q(&cc_q(&re, oc_effort), reasoning_effort);
    if js_truthy(&effort) && js_typeof(&effort) == "string" {
        js_set(&mut params, "reasoning_effort", effort);
    }

    // entropy = {now, uuid}
    let enow = cc_read(&entropy, "now")?;
    let today = cc_iso_date_slice(&enow)?;
    let euuid = cc_read(&entropy, "uuid")?;
    let csid = match opt_chain_read(&credentials, "_clientSessionId")? {
        Some(v) => v.clone(),
        None => js_values::js::undefined(),
    };
    let thread_id = cc_session_uuid(&csid, &euuid)?;

    // config literal
    let mut config = Map::new();
    let ecwd = cc_read(&entropy, "cwd")?;
    let eplatform = cc_read(&entropy, "platform")?;
    js_set(&mut config, "workingDir", ecwd);
    js_set(&mut config, "date", val_of_str(&today));
    js_set(&mut config, "environment", eplatform);
    js_set(&mut config, "structure", Value::Array(vec![]));
    js_set(&mut config, "isGitRepo", Value::Bool(false));
    js_set(&mut config, "currentBranch", val_of_str(""));
    js_set(&mut config, "mainBranch", val_of_str(""));
    js_set(&mut config, "gitStatus", val_of_str(""));
    js_set(&mut config, "recentCommits", Value::Array(vec![]));

    let mut out = Map::new();
    js_set(&mut out, "threadId", thread_id);
    js_set(&mut out, "memory", Value::Null);
    js_set(&mut out, "taste", Value::Null);
    js_set(&mut out, "skills", Value::Null);
    js_set(&mut out, "permissionMode", val_of_str("standard"));
    js_set(&mut out, "config", Value::Object(config));
    js_set(&mut out, "params", Value::Object(params));
    Ok(Value::Object(out))
}

/// Typed wrapper over the `openai_to_command_code_request_value` engine (former micro-crate lib API).
pub fn openai_to_command_code_request(
    model: &Value,
    body: &Value,
    stream: &Value,
    credentials: &Value,
    entropy: &Value,
) -> Result<Value, String> {
    openai_to_command_code_request_value(
        model.clone(),
        body.clone(),
        stream.clone(),
        credentials.clone(),
        entropy.clone(),
    )
}
