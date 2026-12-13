#![forbid(unsafe_code)]

//! OpenAI → Claude request translation (incl. the Antigravity variant). `max-tokens` stays a path dep.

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

// ── openai-to-claude request domain ──────────────────────────────────────────
// request/openai-to-claude.js — openaiToClaudeRequest(model, body, stream)
// plus openaiToClaudeRequestForAntigravity (same result, Claude-Code system
// prompt stripped + "" prefix slice — a validate-only transform that still
// throws on non-string truthy names).
// Pure 3-arg contract, no entropy.

const OTC_CLAUDE_SYSTEM_PROMPT: &str = "You are Claude Code, Anthropic's official CLI for Claude.";
const OTC_DEFAULT_MAX_TOKENS: f64 = 64000.0;
const OTC_DEFAULT_MIN_TOKENS: f64 = 32000.0;

fn otc_read(v: &Value, key: &str) -> Result<Value, String> {
    Ok(js_prop_read(v, key)?
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

/// Strict `===` against a string literal (covers $utf16 markers).
fn otc_is(v: &Value, s: &str) -> bool {
    js_typeof(v) == "string" && string_units_of(v) == u16s(s)
}

fn otc_obj(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

// `x.startsWith("")` / `x.includes(...)` — identity results with ""/fixed
// needles, but the method call still throws on non-string receivers.
// `full_ref` is the V8 reference text (e.g. "url.startsWith"); `prop` is the
// property name for the nullish-receiver error (e.g. "startsWith").
fn otc_require_string_method(v: &Value, full_ref: &str, prop: &str) -> Result<Vec<u16>, String> {
    if js_typeof(v) != "string" {
        if loose_nullish(v) {
            let recv = if v == &Value::Null {
                "null"
            } else {
                "undefined"
            };
            return Err(format!(
                "TypeError: Cannot read properties of {recv} (reading '{prop}')"
            ));
        }
        return Err(format!("TypeError: {full_ref} is not a function"));
    }
    Ok(string_units_of(v))
}

/// substring search on UTF-16 units (ASCII needle).
fn otc_units_contains(hay: &[u16], needle: &str) -> bool {
    let n = u16s(needle);
    if n.is_empty() {
        return true;
    }
    hay.windows(n.len()).any(|w| w == n.as_slice())
}

// ── wireSafe (formats/maxTokens.js) on marker values ────────────────────────
// $undefined/$num/$utf16 are JS primitives -> safe; $bigint/$date/$map/$set/
// $bytes/$buffer are the wire shapes of values wireSafe rejects -> unsafe.
fn otc_wire_safe(v: &Value) -> bool {
    match js_typeof(v) {
        "undefined" | "boolean" | "number" | "string" => true,
        "object" => {
            if v == &Value::Null {
                return true;
            }
            if let Some((k, _)) = marker(v) {
                return !matches!(
                    k,
                    "$date" | "$map" | "$set" | "$bytes" | "$buffer" | "$bigint"
                );
            }
            match v {
                Value::Array(a) => a.iter().all(otc_wire_safe),
                Value::Object(m) => m.values().all(otc_wire_safe),
                _ => false,
            }
        }
        _ => false,
    }
}

// ── adjustMaxTokens: wireSafe gate -> max-tokens port fn, else orig ─────────

fn otc_adjust_max_tokens(body: &Value, ceiling: &Value) -> Result<Value, String> {
    // formats/maxTokens.js: wireSafe gate -> max-tokens-rs port, else the
    // preserved orig. Non-wire-safe values cannot cross the real wire anyway;
    // the inlined orig port keeps the staged contract faithful.
    if !otc_wire_safe(body) || (!js_values::js::is_undefined(ceiling) && !otc_wire_safe(ceiling)) {
        return otc_orig_adjust_max_tokens(body, ceiling);
    }
    // Core's typed adjust covers numeric bodies only (it drops non-numeric
    // echoes like " " / true / {} that JS returns verbatim). Route those —
    // and any $num-string ceilings core cannot represent — to the orig port,
    // which preserves the old port's JS-relational echo behaviour exactly.
    let num = |v: &Value| js_values::js::as_number(v);
    let mt = otc_read(body, "max_tokens")?;
    let thinking = otc_read(body, "thinking")?;
    let budget = if loose_nullish(&thinking) {
        js_values::js::undefined()
    } else {
        otc_read(&thinking, "budget_tokens")?
    };
    let ceiling_bad = !js_values::js::is_undefined(ceiling)
        && num(ceiling).is_none()
        && !matches!(ceiling, Value::Null);
    if ceiling_bad
        || (js_truthy(&mt) && num(&mt).is_none())
        || (js_truthy(&budget) && num(&budget).is_none())
    {
        return otc_orig_adjust_max_tokens(body, ceiling);
    }
    let ceiling_f = if js_values::js::is_undefined(ceiling) {
        None
    } else {
        num(ceiling)
    };
    let inp = openproxy_core::models_max_tokens::MaxTokensInput::from_body(body);
    let f = openproxy_core::models_max_tokens::adjust_max_tokens(&inp, ceiling_f);
    Ok(js_values::js::number(f))
}

/// Port of formats/.maxTokens.orig.js `adjustMaxTokens(body, ceiling=64000)`.
fn otc_orig_adjust_max_tokens(body: &Value, ceiling: &Value) -> Result<Value, String> {
    // let maxTokens = body.max_tokens || DEFAULT_MAX_TOKENS
    let mut max_tokens = cc_or(
        otc_read(body, "max_tokens")?,
        js_values::js::number(OTC_DEFAULT_MAX_TOKENS),
    );

    // if (body.tools && Array.isArray(body.tools) && body.tools.length > 0)
    let tools = otc_read(body, "tools")?;
    if js_truthy(&tools)
        && let Value::Array(items) = &tools
        && !items.is_empty()
        && cc_rel(
            &max_tokens,
            &js_values::js::number(OTC_DEFAULT_MIN_TOKENS),
            b'<',
        )?
    {
        max_tokens = js_values::js::number(OTC_DEFAULT_MIN_TOKENS);
    }

    // body.thinking?.budget_tokens && maxTokens <= budget -> budget + 1024
    let thinking = otc_read(body, "thinking")?;
    let budget = if loose_nullish(&thinking) {
        js_values::js::undefined()
    } else {
        otc_read(&thinking, "budget_tokens")?
    };
    if js_truthy(&budget) && cc_rel(&max_tokens, &budget, b'l')? {
        max_tokens = js_add(&budget, &js_values::js::number(1024.0))?;
    }

    // ceiling default applies only for undefined
    let ceiling_eff = if js_values::js::is_undefined(ceiling) {
        js_values::js::number(OTC_DEFAULT_MAX_TOKENS)
    } else {
        ceiling.clone()
    };
    if cc_rel(&max_tokens, &ceiling_eff, b'>')? {
        max_tokens = ceiling_eff;
    }
    Ok(max_tokens)
}

// ── env.maxOutput -> modelCeiling ────────────────────────────────────────────
// `env?.maxOutput || undefined` — the JS adapter injects
// `getCapabilitiesForModel(null, model).maxOutput` here (calling the
// capabilities crate from Rust would collide on the shared

fn otc_env_max_output(env: &Value) -> Result<Value, String> {
    let mo = if loose_nullish(env) {
        js_values::js::undefined()
    } else {
        otc_read(env, "maxOutput")?
    };
    Ok(if js_truthy(&mo) {
        mo
    } else {
        js_values::js::undefined()
    })
}

// ── extractTextContent (formats/gemini.js) ───────────────────────────────────

fn otc_extract_text_content(content: &Value, separator: &str) -> Result<Vec<u16>, String> {
    if js_typeof(content) == "string" {
        return Ok(string_units_of(content));
    }
    if let Value::Array(a) = content {
        let mut kept: Vec<Value> = Vec::new();
        for c in a {
            // c.type === "text" — c null/undefined throws on .type read
            let t = otc_read(c, "type")?;
            if otc_is(&t, "text") {
                kept.push(otc_read(c, "text")?);
            }
        }
        return cc_join(&kept, separator);
    }
    Ok(Vec::new())
}

// ── safeParseJSON / parseDataUri via concerns-rs (matches the JS wrappers) ───

/// Port of concerns `parseDataUri` — /^data:([^;]+);base64,(.+)$/s on UTF-16
/// units; non-strings -> null.
fn otc_parse_data_uri(url: &Value) -> Result<Value, String> {
    if js_typeof(url) != "string" {
        return Ok(Value::Null);
    }
    let u = string_units_of(url);
    const DATA: &[u16] = &[
        b'd' as u16,
        b'a' as u16,
        b't' as u16,
        b'a' as u16,
        b':' as u16,
    ];
    const BASE64: &[u16] = &[
        b';' as u16,
        b'b' as u16,
        b'a' as u16,
        b's' as u16,
        b'e' as u16,
        b'6' as u16,
        b'4' as u16,
        b',' as u16,
    ];
    if u.len() < DATA.len() + 2 || u[..DATA.len()] != *DATA {
        return Ok(Value::Null);
    }
    // mime = [^;]+ — scan to first ';'
    let mut i = DATA.len();
    while i < u.len() && u[i] != b';' as u16 {
        i += 1;
    }
    if i == DATA.len() || i + BASE64.len() > u.len() || u[i..i + BASE64.len()] != *BASE64 {
        return Ok(Value::Null);
    }
    let data_start = i + BASE64.len();
    if data_start >= u.len() {
        return Ok(Value::Null); // (.+) requires >= 1 unit
    }
    Ok(otc_obj(vec![
        ("mimeType", val_of(&u[DATA.len()..i])),
        ("base64", val_of(&u[data_start..])),
    ]))
}

/// JSON number literal check (the only input serde_json rejects that
/// JSON.parse accepts — f64 overflow like "1e999").
fn otc_is_json_number_literal(s: &[u16]) -> bool {
    let b: Vec<u8> = s.iter().map(|&u| u as u8).collect();
    let mut i = 0usize;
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

/// Port of concerns `safeParseJSON(str, fallback)`: non-string passthrough;
/// parse error -> fallback, except f64-overflow literals -> the number.
fn otc_safe_parse_json(str_v: &Value, fallback: &Value) -> Result<Value, String> {
    if js_typeof(str_v) != "string" {
        return Ok(str_v.clone());
    }
    let units = string_units_of(str_v);
    let text = units_str(&units);
    if openproxy_core::json_depth::check_json_depth(text.as_bytes()).is_err() {
        return Ok(fallback.clone());
    }
    if let Ok(v) = serde_json::from_str::<Value>(&text) {
        return Ok(v);
    }
    let trimmed = js_trim_units(&units);
    if otc_is_json_number_literal(&trimmed)
        && let Ok(n) = units_str(&trimmed).parse::<f64>()
    {
        return Ok(js_values::js::number(n));
    }
    Ok(fallback.clone())
}

// ── tool_result helpers ──────────────────────────────────────────────────────

fn otc_tool_result_is_error(source: &Value) -> Result<bool, String> {
    if js_typeof(source) != "object" || source == &Value::Null {
        return Ok(false);
    }
    let is_error = otc_read(source, "is_error")?;
    if is_error == Value::Bool(true) {
        return Ok(true);
    }
    let status = otc_read(source, "status")?;
    Ok(otc_is(&status, "error"))
}

fn otc_build_tool_result_block(
    tool_use_id: Value,
    content: Value,
    source: &Value,
) -> Result<Value, String> {
    let is_error = otc_tool_result_is_error(source)?;
    Ok(otc_obj(vec![
        ("type", val_of_str("tool_result")),
        ("tool_use_id", tool_use_id),
        ("content", content),
        ("is_error", Value::Bool(is_error)),
    ]))
}

/// `url.startsWith("http://") || url.startsWith("https://")` — throws
/// "url.startsWith is not a function" on non-strings.
fn otc_is_http_url(url: &Value) -> Result<bool, String> {
    let units = otc_require_string_method(url, "url.startsWith", "startsWith")?;
    let s = units_str(&units);
    Ok(s.starts_with("http://") || s.starts_with("https://"))
}

/// Shared tail of the image_url branches: parseDataUri -> base64 image, else
/// http(s) -> url image, else nothing.
fn otc_image_block_from_url(url: &Value) -> Result<Option<Value>, String> {
    let parsed = otc_parse_data_uri(url)?;
    if js_truthy(&parsed) {
        let mime = otc_read(&parsed, "mimeType")?;
        let data = otc_read(&parsed, "base64")?;
        return Ok(Some(otc_obj(vec![
            ("type", val_of_str("image")),
            (
                "source",
                otc_obj(vec![
                    ("type", val_of_str("base64")),
                    ("media_type", mime),
                    ("data", data),
                ]),
            ),
        ])));
    }
    if otc_is_http_url(url)? {
        return Ok(Some(otc_obj(vec![
            ("type", val_of_str("image")),
            (
                "source",
                otc_obj(vec![("type", val_of_str("url")), ("url", url.clone())]),
            ),
        ])));
    }
    Ok(None)
}

fn otc_convert_tool_result_content(content: &Value) -> Result<Value, String> {
    let Value::Array(items) = content else {
        return Ok(content.clone());
    };
    let mut parts: Vec<Value> = Vec::new();
    for part in items {
        let ptype = otc_read(part, "type")?;
        if otc_is(&ptype, "text") {
            let text = otc_read(part, "text")?;
            if js_truthy(&text) {
                parts.push(otc_obj(vec![("type", val_of_str("text")), ("text", text)]));
            }
        } else if otc_is(&ptype, "image_url") {
            // Guard is `part.image_url && part.image_url.url` — url must be
            // truthy before parseDataUri/startsWith.
            let image_url = otc_read(part, "image_url")?;
            if js_truthy(&image_url) {
                let url = otc_read(&image_url, "url")?;
                if js_truthy(&url)
                    && let Some(b) = otc_image_block_from_url(&url)?
                {
                    parts.push(b);
                }
            }
        } else if otc_is(&ptype, "image") {
            let source = otc_read(part, "source")?;
            if js_truthy(&source) {
                parts.push(otc_obj(vec![
                    ("type", val_of_str("image")),
                    ("source", source),
                ]));
            }
        }
    }
    if parts.is_empty() {
        Ok(content.clone())
    } else {
        Ok(Value::Array(parts))
    }
}

// ── getContentBlocksFromMessage ──────────────────────────────────────────────

fn otc_content_blocks(msg: &Value) -> Result<Vec<Value>, String> {
    let mut blocks: Vec<Value> = Vec::new();
    let role = otc_read(msg, "role")?;

    if otc_is(&role, "tool") {
        let tool_use_id = otc_read(msg, "tool_call_id")?;
        let content = otc_read(msg, "content")?;
        let content = otc_convert_tool_result_content(&content)?;
        blocks.push(otc_build_tool_result_block(tool_use_id, content, msg)?);
        return Ok(blocks);
    }

    if otc_is(&role, "user") {
        let content = otc_read(msg, "content")?;
        if js_typeof(&content) == "string" {
            if js_truthy(&content) {
                blocks.push(otc_obj(vec![
                    ("type", val_of_str("text")),
                    ("text", content),
                ]));
            }
        } else if let Value::Array(items) = &content {
            for part in items {
                let ptype = otc_read(part, "type")?;
                if otc_is(&ptype, "text") {
                    let text = otc_read(part, "text")?;
                    if js_truthy(&text) {
                        blocks.push(otc_obj(vec![("type", val_of_str("text")), ("text", text)]));
                    }
                } else if otc_is(&ptype, "tool_result") {
                    let tuid = otc_read(part, "tool_use_id")?;
                    let pcontent = otc_read(part, "content")?;
                    blocks.push(otc_build_tool_result_block(tuid, pcontent, part)?);
                } else if otc_is(&ptype, "image_url") {
                    // Unguarded part.image_url.url — null image_url throws.
                    let image_url = otc_read(part, "image_url")?;
                    let url = otc_read(&image_url, "url")?;
                    if let Some(b) = otc_image_block_from_url(&url)? {
                        blocks.push(b);
                    }
                } else if otc_is(&ptype, "image") {
                    let source = otc_read(part, "source")?;
                    if js_truthy(&source) {
                        blocks.push(otc_obj(vec![
                            ("type", val_of_str("image")),
                            ("source", source),
                        ]));
                    }
                } else if otc_is(&ptype, "file") {
                    let file = otc_read(part, "file")?;
                    if js_truthy(&file) {
                        let file_data = otc_read(&file, "file_data")?;
                        let parsed = otc_parse_data_uri(&file_data)?;
                        if js_truthy(&parsed) {
                            let mime = otc_read(&parsed, "mimeType")?;
                            if otc_is(&mime, "application/pdf") {
                                let data = otc_read(&parsed, "base64")?;
                                blocks.push(otc_obj(vec![
                                    ("type", val_of_str("document")),
                                    (
                                        "source",
                                        otc_obj(vec![
                                            ("type", val_of_str("base64")),
                                            ("media_type", mime),
                                            ("data", data),
                                        ]),
                                    ),
                                ]));
                            }
                        }
                    }
                }
            }
        }
    } else if otc_is(&role, "assistant") {
        let content = otc_read(msg, "content")?;
        if let Value::Array(items) = &content {
            for part in items {
                let ptype = otc_read(part, "type")?;
                if otc_is(&ptype, "text") {
                    let text = otc_read(part, "text")?;
                    if js_truthy(&text) {
                        blocks.push(otc_obj(vec![("type", val_of_str("text")), ("text", text)]));
                    }
                } else if otc_is(&ptype, "tool_use") {
                    // passthrough: id, name, input — key order type,id,name,input
                    let id = otc_read(part, "id")?;
                    let name = otc_read(part, "name")?;
                    let input = otc_read(part, "input")?;
                    blocks.push(otc_obj(vec![
                        ("type", val_of_str("tool_use")),
                        ("id", id),
                        ("name", name),
                        ("input", input),
                    ]));
                } else if otc_is(&ptype, "thinking") {
                    // rest destructure minus cache_control — only plain
                    // objects can carry type:"thinking" over the wire.
                    if let Value::Object(m) = part {
                        let mut tm = m.clone();
                        tm.shift_remove("cache_control");
                        blocks.push(Value::Object(tm));
                    }
                }
            }
        } else if js_truthy(&content) {
            let text_units = if js_typeof(&content) == "string" {
                string_units_of(&content)
            } else {
                otc_extract_text_content(&content, "\n")?
            };
            if !text_units.is_empty() {
                blocks.push(otc_obj(vec![
                    ("type", val_of_str("text")),
                    ("text", val_of(&text_units)),
                ]));
            }
        }

        let tool_calls = otc_read(msg, "tool_calls")?;
        if js_truthy(&tool_calls)
            && let Value::Array(tcs) = &tool_calls
        {
            for tc in tcs {
                let tc_type = otc_read(tc, "type")?;
                if otc_is(&tc_type, "function") {
                    // tc.function.name — UNGUARDED: throws on null/undefined
                    let func = otc_read(tc, "function")?;
                    let fname = otc_read(&func, "name")?;
                    // "" + name -> ToString
                    let tool_name = val_of(&js_to_string(&fname)?);
                    let id = otc_read(tc, "id")?;
                    let args = otc_read(&func, "arguments")?;
                    let input = otc_safe_parse_json(&args, &args)?;
                    blocks.push(otc_obj(vec![
                        ("type", val_of_str("tool_use")),
                        ("id", id),
                        ("name", tool_name),
                        ("input", input),
                    ]));
                }
            }
        }
    }

    Ok(blocks)
}

// ── tool_choice ──────────────────────────────────────────────────────────────

fn otc_tool_choice(choice: &Value) -> Result<Value, String> {
    if !js_truthy(choice) {
        return Ok(otc_obj(vec![("type", val_of_str("auto"))]));
    }
    if js_typeof(choice) == "string" {
        if otc_is(choice, "required") {
            return Ok(otc_obj(vec![("type", val_of_str("any"))]));
        }
        return Ok(otc_obj(vec![("type", val_of_str("auto"))]));
    }
    if js_typeof(choice) == "object" {
        // choice.function?.name — truthy -> {type:"tool", name}
        let func = otc_read(choice, "function")?;
        let fname = if loose_nullish(&func) {
            js_values::js::undefined()
        } else {
            otc_read(&func, "name")?
        };
        if js_truthy(&fname) {
            return Ok(otc_obj(vec![("type", val_of_str("tool")), ("name", fname)]));
        }
        let ctype = otc_read(choice, "type")?;
        if otc_is(&ctype, "auto")
            || otc_is(&ctype, "any")
            || otc_is(&ctype, "tool")
            || otc_is(&ctype, "none")
        {
            return Ok(choice.clone());
        }
    }
    Ok(otc_obj(vec![("type", val_of_str("auto"))]))
}

// ── JSON.stringify(v, null, 2) — pretty variant of js_json_stringify ─────────

fn otc_str_pretty(v: &Value, level: usize) -> Result<Option<Vec<u16>>, String> {
    let pad_u = |l: usize| u16s(&"  ".repeat(l));
    match js_typeof(v) {
        "undefined" => Ok(None),
        "object" => {
            if v == &Value::Null {
                return Ok(Some(u16s("null")));
            }
            match marker(v) {
                Some(("$date", d)) => {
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
                            // {"type":"Buffer","data":[...]} pretty
                            let data = otc_str_array_pretty(items, level + 1)?;
                            let mut inner = Vec::new();
                            inner.extend(u16s("{\n"));
                            inner.extend(pad_u(level + 1));
                            inner.extend(json_quote_str(&u16s("type")));
                            inner.extend(u16s(": "));
                            inner.extend(json_quote_str(&u16s("Buffer")));
                            inner.extend(u16s(",\n"));
                            inner.extend(pad_u(level + 1));
                            inner.extend(json_quote_str(&u16s("data")));
                            inner.extend(u16s(": "));
                            inner.extend(data);
                            inner.extend(u16s("\n"));
                            inner.extend(pad_u(level));
                            inner.push(b'}' as u16);
                            Ok(Some(inner))
                        } else {
                            // Uint8Array -> {"0":b,...} pretty, index keys
                            if items.is_empty() {
                                return Ok(Some(u16s("{}")));
                            }
                            let mut inner = Vec::new();
                            inner.extend(u16s("{\n"));
                            for (i, it) in items.iter().enumerate() {
                                if i > 0 {
                                    inner.extend(u16s(",\n"));
                                }
                                inner.extend(pad_u(level + 1));
                                inner.extend(json_quote_str(&u16s(&i.to_string())));
                                inner.extend(u16s(": "));
                                match otc_str_pretty(it, level + 1)? {
                                    Some(s) => inner.extend(s),
                                    None => inner.extend(u16s("null")),
                                }
                            }
                            inner.extend(u16s("\n"));
                            inner.extend(pad_u(level));
                            inner.push(b'}' as u16);
                            Ok(Some(inner))
                        }
                    } else {
                        Ok(Some(u16s("{}")))
                    }
                }
                _ => {
                    if let Value::Array(a) = v {
                        return otc_str_array_pretty(a, level).map(Some);
                    }
                    if let Value::Object(m) = v {
                        // collect serializable entries first (skip undefined)
                        let mut entries: Vec<(Vec<u16>, Vec<u16>)> = Vec::new();
                        for (k, val) in m {
                            if js_typeof(val) == "undefined" {
                                continue;
                            }
                            let Some(sv) = otc_str_pretty(val, level + 1)? else {
                                continue;
                            };
                            entries.push((json_quote_str(&u16s(k)), sv));
                        }
                        if entries.is_empty() {
                            return Ok(Some(u16s("{}")));
                        }
                        let mut inner = Vec::new();
                        inner.extend(u16s("{\n"));
                        for (i, (kq, sv)) in entries.iter().enumerate() {
                            if i > 0 {
                                inner.extend(u16s(",\n"));
                            }
                            inner.extend(pad_u(level + 1));
                            inner.extend(kq.iter().copied());
                            inner.extend(u16s(": "));
                            inner.extend(sv.iter().copied());
                        }
                        inner.extend(u16s("\n"));
                        inner.extend(pad_u(level));
                        inner.push(b'}' as u16);
                        return Ok(Some(inner));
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

fn otc_str_array_pretty(a: &[Value], level: usize) -> Result<Vec<u16>, String> {
    if a.is_empty() {
        return Ok(u16s("[]"));
    }
    let mut inner = Vec::new();
    inner.extend(u16s("[\n"));
    for (i, it) in a.iter().enumerate() {
        if i > 0 {
            inner.extend(u16s(",\n"));
        }
        inner.extend(u16s(&"  ".repeat(level + 1)));
        match otc_str_pretty(it, level + 1)? {
            Some(s) => inner.extend(s),
            None => inner.extend(u16s("null")),
        }
    }
    inner.extend(u16s("\n"));
    inner.extend(u16s(&"  ".repeat(level)));
    inner.push(b']' as u16);
    Ok(inner)
}

// ── toolNameMap: JS Map with string keys ("" + name -> ToString) ─────────────

struct OtcToolNameMap {
    entries: Vec<(Value, Value)>, // (key string Value, original name Value)
}

impl OtcToolNameMap {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
    fn set(&mut self, key: Value, val: Value) {
        let ku = string_units_of(&key);
        for (k, v) in self.entries.iter_mut() {
            if string_units_of(k) == ku {
                *v = val;
                return;
            }
        }
        self.entries.push((key, val));
    }
    fn size(&self) -> usize {
        self.entries.len()
    }
    fn to_wire(&self) -> Value {
        let pairs: Vec<Value> = self
            .entries
            .iter()
            .map(|(k, v)| json!([k.clone(), v.clone()]))
            .collect();
        json!({ "$map": pairs })
    }
}

// ── main: openaiToClaudeRequest ──────────────────────────────────────────────

fn otc_inner(model: &Value, body: &Value, stream: &Value, env: &Value) -> Result<Value, String> {
    let mut tool_name_map = OtcToolNameMap::new();

    // const modelCeiling = getCapabilitiesForModel(null, model).maxOutput || undefined
    let ceiling = otc_env_max_output(env)?;

    // const result = { model, max_tokens: adjustMaxTokens(body, modelCeiling), stream }
    // result is a plain object throughout — keep it as a Map for ordered keys.
    let max_tokens = otc_adjust_max_tokens(body, &ceiling)?;
    let mut result = Map::new();
    js_set(&mut result, "model", model.clone());
    js_set(&mut result, "max_tokens", max_tokens);
    js_set(&mut result, "stream", stream.clone());

    // if (body.temperature !== undefined) result.temperature = body.temperature
    let temperature = otc_read(body, "temperature")?;
    if !js_values::js::is_undefined(&temperature) {
        js_set(&mut result, "temperature", temperature);
    }

    // result.messages = [] — insert now for key order; the built array is
    // written back (same position) before tools are processed.
    js_set(&mut result, "messages", Value::Array(Vec::new()));
    let mut messages: Vec<Value> = Vec::new();
    let mut system_parts: Vec<Value> = Vec::new();

    let body_messages = otc_read(body, "messages")?;
    if js_truthy(&body_messages)
        && let Value::Array(msgs) = &body_messages
    {
        // extract system messages
        for msg in msgs {
            let mrole = otc_read(msg, "role")?;
            if otc_is(&mrole, "system") {
                let mcontent = otc_read(msg, "content")?;
                let part = if js_typeof(&mcontent) == "string" {
                    mcontent
                } else {
                    let units = otc_extract_text_content(&mcontent, "\n")?;
                    val_of(&units)
                };
                system_parts.push(part);
            }
        }

        // nonSystemMessages = body.messages.filter(m => m.role !== "system")
        let mut non_system: Vec<&Value> = Vec::new();
        for msg in msgs {
            let mrole = otc_read(msg, "role")?;
            if !otc_is(&mrole, "system") {
                non_system.push(msg);
            }
        }

        // JS: currentRole persists across flushes; currentParts resets only
        // when a message is actually pushed.
        let mut current_role: Option<Value> = None;
        let mut current_parts: Vec<Value> = Vec::new();

        macro_rules! flush {
            () => {
                if current_role.is_some() && !current_parts.is_empty() {
                    let r = current_role.clone().unwrap_or(Value::Null);
                    messages.push(otc_obj(vec![
                        ("role", r),
                        ("content", Value::Array(std::mem::take(&mut current_parts))),
                    ]));
                }
            };
        }

        for msg in non_system {
            let mrole = otc_read(msg, "role")?;
            let new_role = if otc_is(&mrole, "user") || otc_is(&mrole, "tool") {
                val_of_str("user")
            } else {
                val_of_str("assistant")
            };
            let blocks = otc_content_blocks(msg)?;
            let has_tool_use = blocks.iter().any(|b| {
                otc_read(b, "type")
                    .map(|t| otc_is(&t, "tool_use"))
                    .unwrap_or(false)
            });
            let has_tool_result = blocks.iter().any(|b| {
                otc_read(b, "type")
                    .map(|t| otc_is(&t, "tool_result"))
                    .unwrap_or(false)
            });

            if has_tool_result {
                let tool_result_blocks: Vec<Value> = blocks
                    .iter()
                    .filter(|b| {
                        otc_read(b, "type")
                            .map(|t| otc_is(&t, "tool_result"))
                            .unwrap_or(false)
                    })
                    .cloned()
                    .collect();
                let other_blocks: Vec<Value> = blocks
                    .iter()
                    .filter(|b| {
                        !otc_read(b, "type")
                            .map(|t| otc_is(&t, "tool_result"))
                            .unwrap_or(false)
                    })
                    .cloned()
                    .collect();

                flush!();

                if !tool_result_blocks.is_empty() {
                    messages.push(otc_obj(vec![
                        ("role", val_of_str("user")),
                        ("content", Value::Array(tool_result_blocks)),
                    ]));
                }
                if !other_blocks.is_empty() {
                    current_role = Some(new_role);
                    current_parts.extend(other_blocks);
                }
                continue;
            }

            // currentRole !== newRole — strict inequality on strings
            let differs = match &current_role {
                None => true,
                Some(r) => !js_val_strict_eq(r, &new_role),
            };
            if differs {
                flush!();
                current_role = Some(new_role);
            }
            current_parts.extend(blocks);
            if has_tool_use {
                flush!();
            }
        }
        flush!();

        // cache_control on last assistant message's last valid block
        for i in (0..messages.len()).rev() {
            let mrole = otc_read(&messages[i], "role")?;
            if otc_is(&mrole, "assistant") {
                let mcontent = otc_read(&messages[i], "content")?;
                if let Value::Array(cblocks) = &mcontent
                    && !cblocks.is_empty()
                {
                    const VALID: [&str; 4] = ["text", "tool_use", "tool_result", "image"];
                    let mut hit: Option<usize> = None;
                    for j in (0..cblocks.len()).rev() {
                        let bt = otc_read(&cblocks[j], "type")?;
                        if VALID.iter().any(|s| otc_is(&bt, s)) {
                            hit = Some(j);
                            break;
                        }
                    }
                    if let Some(j) = hit
                        && let Some(Value::Object(bm)) = messages[i]
                            .as_object_mut()
                            .and_then(|m| m.get_mut("content"))
                            .and_then(|c| c.as_array_mut())
                            .and_then(|a| a.get_mut(j))
                    {
                        bm.insert(
                            "cache_control".to_string(),
                            otc_obj(vec![("type", val_of_str("ephemeral"))]),
                        );
                    }
                    break;
                }
            }
        }
    }

    // response_format
    let response_format = otc_read(body, "response_format")?;
    if js_truthy(&response_format) {
        let rf_type = otc_read(&response_format, "type")?;
        if otc_is(&rf_type, "json_schema") {
            let json_schema = otc_read(&response_format, "json_schema")?;
            let schema = if loose_nullish(&json_schema) {
                js_values::js::undefined()
            } else {
                otc_read(&json_schema, "schema")?
            };
            if js_truthy(&schema) {
                // JSON.stringify(schema, null, 2) — pretty; undefined -> "undefined"
                let schema_json = match otc_str_pretty(&schema, 0)? {
                    Some(u) => val_of(&u),
                    None => val_of_str("undefined"),
                };
                let schema_text = units_str(&string_units_of(&schema_json));
                system_parts.push(val_of_str(&format!(
                    "You must respond with valid JSON that strictly follows this JSON schema:\n```json\n{schema_text}\n```\nRespond ONLY with the JSON object, no other text."
                )));
            }
        } else if otc_is(&rf_type, "json_object") {
            system_parts.push(val_of_str(
                "You must respond with valid JSON. Respond ONLY with a JSON object, no other text.",
            ));
        }
    }

    // system
    let claude_code_prompt = otc_obj(vec![
        ("type", val_of_str("text")),
        ("text", val_of_str(OTC_CLAUDE_SYSTEM_PROMPT)),
    ]);
    let system_value = if !system_parts.is_empty() {
        let system_text_units = cc_join(&system_parts, "\n")?;
        Value::Array(vec![
            claude_code_prompt,
            otc_obj(vec![
                ("type", val_of_str("text")),
                ("text", val_of(&system_text_units)),
                (
                    "cache_control",
                    otc_obj(vec![
                        ("type", val_of_str("ephemeral")),
                        ("ttl", val_of_str("1h")),
                    ]),
                ),
            ]),
        ])
    } else {
        Value::Array(vec![claude_code_prompt])
    };
    js_set(&mut result, "system", system_value);

    // write back messages (key already present -> position preserved)
    js_set(&mut result, "messages", Value::Array(messages));

    // tools
    let body_tools = otc_read(body, "tools")?;
    if js_truthy(&body_tools)
        && let Value::Array(tools) = &body_tools
    {
        let mut out_tools: Vec<Value> = Vec::new();
        for tool in tools {
            let tool_type = otc_read(tool, "type")?;
            if js_truthy(&tool_type) && !otc_is(&tool_type, "function") {
                out_tools.push(tool.clone());
                continue;
            }
            let func = otc_read(tool, "function")?;
            let tool_data = if loose_nullish(&func) { tool } else { &func };
            let original_name = otc_read(tool_data, "name")?;
            // CLAUDE_OAUTH_TOOL_PREFIX("") + originalName -> ToString
            let tool_name = val_of(&js_to_string(&original_name)?);
            tool_name_map.set(tool_name.clone(), original_name);
            let description = cc_or(otc_read(tool_data, "description")?, val_of_str(""));
            let parameters = otc_read(tool_data, "parameters")?;
            let input_schema = if js_truthy(&parameters) {
                parameters
            } else {
                let input_schema2 = otc_read(tool_data, "input_schema")?;
                if js_truthy(&input_schema2) {
                    input_schema2
                } else {
                    otc_obj(vec![
                        ("type", val_of_str("object")),
                        ("properties", otc_obj(vec![])),
                        ("required", Value::Array(vec![])),
                    ])
                }
            };
            out_tools.push(otc_obj(vec![
                ("name", tool_name),
                ("description", description),
                ("input_schema", input_schema),
            ]));
        }
        if let Some(last) = out_tools.last_mut()
            && let Value::Object(m) = last
        {
            m.insert(
                "cache_control".to_string(),
                otc_obj(vec![
                    ("type", val_of_str("ephemeral")),
                    ("ttl", val_of_str("1h")),
                ]),
            );
        }
        js_set(&mut result, "tools", Value::Array(out_tools));
    }

    // tool_choice
    let body_tool_choice = otc_read(body, "tool_choice")?;
    if js_truthy(&body_tool_choice) {
        let tc = otc_tool_choice(&body_tool_choice)?;
        js_set(&mut result, "tool_choice", tc);
    }

    // _toolNameMap
    if tool_name_map.size() > 0 {
        js_set(&mut result, "_toolNameMap", tool_name_map.to_wire());
    }

    Ok(Value::Object(result))
}

// Strict `!==` for the role-merge check — currentRole is always a
// "user"/"assistant" string once set.
fn js_val_strict_eq(a: &Value, b: &Value) -> bool {
    if js_typeof(a) != js_typeof(b) {
        return false;
    }
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        _ => {
            if js_typeof(a) == "string" {
                string_units_of(a) == string_units_of(b)
            } else if js_typeof(a) == "number" {
                js_values::js::as_number(a) == js_values::js::as_number(b)
            } else {
                a == b
            }
        }
    }
}

// ── openaiToClaudeRequestForAntigravity ──────────────────────────────────────
// result = openaiToClaudeRequest(...); strip Claude-Code system blocks; the
// "" prefix makes startsWith("")/slice(0) identity — the maps reduce to
// validation (non-string truthy names still throw).

fn otc_inner_antigravity(
    model: &Value,
    body: &Value,
    stream: &Value,
    env: &Value,
) -> Result<Value, String> {
    let mut result = otc_inner(model, body, stream, env)?;

    // system filter
    let sys = otc_read(&result, "system")?;
    if js_truthy(&sys)
        && let Value::Array(blocks) = &sys
    {
        let mut kept: Vec<Value> = Vec::new();
        for block in blocks {
            let btext = otc_read(block, "text")?;
            // !block.text || !block.text.includes("You are Claude Code")
            let keep = if !js_truthy(&btext) {
                true
            } else {
                let units = otc_require_string_method(&btext, "block.text.includes", "includes")?;
                !otc_units_contains(&units, "You are Claude Code")
            };
            if keep {
                kept.push(block.clone());
            }
        }
        if kept.is_empty() {
            if let Value::Object(m) = &mut result {
                m.shift_remove("system");
            }
        } else {
            js_set(
                match &mut result {
                    Value::Object(m) => m,
                    _ => return Err("TypeError: result is not an object".into()),
                },
                "system",
                Value::Array(kept),
            );
        }
    }

    // tools map — validate-only (spread+slice(0) is identity)
    let rtools = otc_read(&result, "tools")?;
    if js_truthy(&rtools)
        && let Value::Array(tools) = &rtools
    {
        for tool in tools {
            let tname = otc_read(tool, "name")?;
            if js_truthy(&tname) {
                // tool.name.startsWith("") — throws on non-strings
                let _ = otc_require_string_method(&tname, "tool.name.startsWith", "startsWith")?;
            }
        }
    }

    // messages map — validate-only
    let rmessages = otc_read(&result, "messages")?;
    if js_truthy(&rmessages)
        && let Value::Array(msgs) = &rmessages
    {
        for msg in msgs {
            let mcontent = otc_read(msg, "content")?;
            if !js_truthy(&mcontent) {
                continue;
            }
            let Value::Array(cblocks) = &mcontent else {
                continue;
            };
            for block in cblocks {
                let btype = otc_read(block, "type")?;
                if !otc_is(&btype, "tool_use") {
                    continue;
                }
                let bname = otc_read(block, "name")?;
                if js_truthy(&bname) {
                    let _ =
                        otc_require_string_method(&bname, "block.name.startsWith", "startsWith")?;
                }
            }
        }
    }

    Ok(result)
}

// ── public exports ───────────────────────────────────────────────────────────

pub fn openai_to_claude_request_value(
    model: serde_json::Value,
    body: serde_json::Value,
    stream: serde_json::Value,
    env: serde_json::Value,
) -> Result<serde_json::Value, String> {
    otc_inner(&model, &body, &stream, &env)
}

pub fn openai_to_claude_request_for_antigravity_value(
    model: serde_json::Value,
    body: serde_json::Value,
    stream: serde_json::Value,
    env: serde_json::Value,
) -> Result<serde_json::Value, String> {
    otc_inner_antigravity(&model, &body, &stream, &env)
}

/// Typed wrapper over the `openai_to_claude_request_value` engine (former micro-crate lib API).
pub fn openai_to_claude_request(
    model: &Value,
    body: &Value,
    stream: &Value,
    env: &Value,
) -> Result<Value, String> {
    openai_to_claude_request_value(model.clone(), body.clone(), stream.clone(), env.clone())
}

/// Typed wrapper over the `openai_to_claude_request_for_antigravity_value` engine (former micro-crate lib API).
pub fn openai_to_claude_request_for_antigravity(
    model: &Value,
    body: &Value,
    stream: &Value,
    env: &Value,
) -> Result<Value, String> {
    openai_to_claude_request_for_antigravity_value(
        model.clone(),
        body.clone(),
        stream.clone(),
        env.clone(),
    )
}
