#![forbid(unsafe_code)]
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

// ── openai-responses request domain ─────────────────────────────────────────
//
// Contract: (model, body, stream, credentials, entropy) -> result.
// entropy = {now} replaces Date.now() inside clampResponsesCallId.

const ORR_MAX_TOOL_NAME_LEN: usize = 128;

/// JS `wireSafe` from formats/responsesApi.js evaluated on marker-encoded
/// values: bigint/Date/Map/Set/bytes/buffer markers are the wire shapes of
/// values the binary wire cannot carry -> orig fallback. $undefined/$num/
/// $utf16 are plain JS primitives -> safe.
fn orr_wire_safe(v: &Value) -> bool {
    if let Some((k, _)) = marker(v) {
        return !matches!(
            k,
            "$bigint" | "$date" | "$map" | "$set" | "$bytes" | "$buffer"
        );
    }
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => true,
        Value::Array(a) => a.iter().all(orr_wire_safe),
        Value::Object(o) => o.values().all(orr_wire_safe),
    }
}

fn orr_ent_now(entropy: &Value) -> f64 {
    match cc_read(entropy, "now") {
        Ok(v) => js_values::js::as_number(&v).unwrap_or(f64::NAN),
        Err(_) => f64::NAN,
    }
}

// ── orig fallbacks (.responsesApi.orig.js) — reached only for args the
// binary wire cannot carry (BigInt/Date/Map/Set/bytes/buffer markers) ──

fn orr_orig_normalize(input: &Value) -> Result<Option<Value>, String> {
    if js_typeof(input) == "string" {
        let u = string_units_of(input);
        let text = if js_trim_units(&u).is_empty() {
            val_of_str("...")
        } else {
            input.clone()
        };
        let mut it = Map::new();
        js_set(&mut it, "type", val_of_str("input_text"));
        js_set(&mut it, "text", text);
        let mut msg = Map::new();
        js_set(&mut msg, "type", val_of_str("message"));
        js_set(&mut msg, "role", val_of_str("user"));
        js_set(&mut msg, "content", Value::Array(vec![Value::Object(it)]));
        return Ok(Some(Value::Array(vec![Value::Object(msg)])));
    }
    if let Value::Array(a) = input {
        if a.is_empty() {
            let mut it = Map::new();
            js_set(&mut it, "type", val_of_str("input_text"));
            js_set(&mut it, "text", val_of_str("..."));
            let mut msg = Map::new();
            js_set(&mut msg, "type", val_of_str("message"));
            js_set(&mut msg, "role", val_of_str("user"));
            js_set(&mut msg, "content", Value::Array(vec![Value::Object(it)]));
            return Ok(Some(Value::Array(vec![Value::Object(msg)])));
        }
        return Ok(Some(input.clone()));
    }
    Ok(None)
}

fn orr_orig_clamp(id: &Value, now: f64) -> Result<Value, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let is_str = js_typeof(id) == "string";
    let units = if is_str {
        string_units_of(id)
    } else {
        Vec::new()
    };
    if !is_str || units.is_empty() {
        let seq = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
        let s = format!("call_{}_{}", js_values::js::number_to_string(now), seq);
        return Ok(val_of_str(&s));
    }
    if units.len() > ORR_MAX_TOOL_NAME_LEN {
        // substring(0, 64->128?) — MAX_RESPONSES_CALL_ID_LEN = 64
        return Ok(val_of(&units[..64]));
    }
    Ok(val_of(&units))
}

fn orr_orig_coerce_args(value: &Value) -> Result<Value, String> {
    if js_values::js::is_undefined(value) || value.is_null() || value == &val_of_str("") {
        return Ok(val_of_str("{}"));
    }
    if js_typeof(value) != "string" {
        return Ok(match js_json_stringify(value)? {
            Some(u) => val_of(&u),
            None => val_of_str("{}"),
        });
    }
    let units = string_units_of(value);
    let s = units_str(&units);
    match js_json_parse(&s) {
        Ok(_) => Ok(val_of(&units)),
        Err(_) => Ok(val_of_str("{}")),
    }
}

fn orr_orig_coerce_output(value: &Value) -> Result<Value, String> {
    if js_typeof(value) == "string" {
        return Ok(value.clone());
    }
    if js_values::js::is_undefined(value) || value.is_null() {
        return Ok(val_of_str(""));
    }
    if let Value::Array(items) = value {
        let mut parts: Vec<u16> = Vec::new();
        for c in items {
            // c?.text ?? JSON.stringify(c) inside try; catch -> String(c)
            let t = match opt_chain_read(c, "text")? {
                Some(t) if !js_values::js::is_undefined(t) && !t.is_null() => t.clone(),
                _ => match js_json_stringify(c)? {
                    Some(u) => val_of(&u),
                    None => js_values::js::undefined(),
                },
            };
            let u = js_to_string(&t)?;
            parts.extend(u);
        }
        return Ok(val_of(&parts));
    }
    match js_json_stringify(value)? {
        Some(u) => Ok(val_of(&u)),
        None => cc_str(value).map(|s| val_of_str(&s)),
    }
}

// viaRust wrappers — wireSafe gate then core port or orig fallback.
// ponytail: core's responses fns are plain-JSON (no $-markers); $utf16/$num
// inputs are normalized to plain JSON here so they agree with the orig
// fallback. Undefined is unrepresentable in core — handled locally.
fn orr_plain(id: &Value) -> Value {
    match id {
        Value::String(_) | Value::Null | Value::Bool(_) | Value::Number(_) => id.clone(),
        _ if js_typeof(id) == "string" => val_of_str(&units_str(&string_units_of(id))),
        _ if js_typeof(id) == "number" => {
            js_values::js::number(js_values::js::as_number(id).unwrap_or(f64::NAN))
        }
        _ => id.clone(),
    }
}

fn orr_norm_input(input: &Value) -> Result<Option<Value>, String> {
    if orr_wire_safe(input) {
        if js_values::js::is_undefined(input) {
            return Ok(None);
        }
        Ok(openproxy_core::responses::normalize_responses_input(
            &orr_plain(input),
        ))
    } else {
        orr_orig_normalize(input)
    }
}

fn orr_clamp(id: &Value, entropy: &Value) -> Result<Value, String> {
    if orr_wire_safe(id) {
        let now = match cc_read(entropy, "now") {
            Ok(v) if !js_values::js::is_undefined(&v) => {
                js_values::js::as_number(&v).filter(|n| n.is_finite())
            }
            _ => None,
        }
        .unwrap_or_else(|| orr_ent_now(entropy));
        // ponytail: core takes explicit now_ms; NaN/inf (invalid entropy) keeps
        // orr_orig_clamp's number_to_string(now) spelling — core would differ.
        if !now.is_finite() {
            return orr_orig_clamp(id, now);
        }
        let s = openproxy_core::responses::clamp_responses_call_id(&orr_plain(id), now);
        Ok(val_of_str(&s))
    } else {
        orr_orig_clamp(id, orr_ent_now(entropy))
    }
}

fn orr_coerce_args(value: &Value) -> Result<Value, String> {
    if orr_wire_safe(value) {
        if loose_nullish(value)
            || (js_typeof(value) == "string" && string_units_of(value).is_empty())
        {
            return Ok(val_of_str("{}"));
        }
        if js_typeof(value) != "string" {
            return Ok(match js_json_stringify(value)? {
                Some(u) => val_of(&u),
                None => js_values::js::undefined(),
            });
        }
        Ok(openproxy_core::responses::coerce_responses_arguments(
            &orr_plain(value),
        ))
    } else {
        orr_orig_coerce_args(value)
    }
}

fn orr_coerce_output(value: &Value) -> Result<Value, String> {
    if orr_wire_safe(value) {
        if js_typeof(value) == "string" {
            return Ok(value.clone());
        }
        if loose_nullish(value) {
            return Ok(val_of_str(""));
        }
        if let Value::Array(items) = value {
            let mut parts: Vec<u16> = Vec::new();
            for c in items {
                let t = match opt_chain_read(c, "text")? {
                    Some(t) if !js_values::js::is_undefined(t) && !t.is_null() => t.clone(),
                    _ => match js_json_stringify(c)? {
                        Some(u) => val_of(&u),
                        None => js_values::js::undefined(),
                    },
                };
                parts.extend(js_to_string(&t)?);
            }
            return Ok(val_of(&parts));
        }
        return Ok(match js_json_stringify(value)? {
            Some(u) => val_of(&u),
            None => js_values::js::undefined(),
        });
    }
    orr_orig_coerce_output(value)
}

// ── small JS-semantics helpers ──

/// `{...obj}` — own enumerable string-keyed props in JS order.
fn orr_spread(obj: &Value) -> Result<Value, String> {
    let mut out = Map::new();
    match js_typeof(obj) {
        "object" => {
            if obj.is_null() {
                return Ok(Value::Object(out));
            }
            if let Some((k, p)) = marker(obj) {
                // markers are plain single-key objects on the JS side too —
                // spread copies the marker key verbatim.
                let _ = (k, p);
                if let Value::Object(m) = obj {
                    for (k, v) in m {
                        out.insert(k.clone(), v.clone());
                    }
                }
                return Ok(Value::Object(out));
            }
            match obj {
                Value::Object(m) => {
                    for (k, v) in m {
                        out.insert(k.clone(), v.clone());
                    }
                }
                Value::Array(a) => {
                    for (i, v) in a.iter().enumerate() {
                        out.insert(i.to_string(), v.clone());
                    }
                }
                _ => {}
            }
        }
        "string" => {
            let u = string_units_of(obj);
            for (i, c) in u.iter().enumerate() {
                out.insert(i.to_string(), val_of(&[*c]));
            }
        }
        _ => {}
    }
    Ok(Value::Object(out))
}

/// Read `obj.key` yielding undefined for missing — same as cc_read but
/// callers that need the raw Option use opt_chain_read.
fn orr_read(v: &Value, key: &str) -> Result<Value, String> {
    cc_read(v, key)
}

/// `s.trim()` -> trimmed UTF-16 units.
fn orr_trim_units(v: &Value) -> Result<Vec<u16>, String> {
    Ok(js_trim_units(&string_units_of(v)))
}

/// `str.slice(0, n)` on UTF-16 units.
fn orr_slice0(v: &Value, n: usize) -> Result<Value, String> {
    let u = string_units_of(v);
    Ok(val_of(&u[..u.len().min(n)]))
}

/// `JSON.stringify(v)` -> string Value, or undefined Value when JS returns
/// undefined (undefined/function/symbol input). Throws propagate.
fn orr_json_stringify(v: &Value) -> Result<Value, String> {
    Ok(match js_json_stringify(v)? {
        Some(u) => val_of(&u),
        None => js_values::js::undefined(),
    })
}

/// `String(v || "")` style: js ToString of (v || "").
fn orr_string_or_empty(v: &Value) -> Result<Value, String> {
    let s = cc_or(v.clone(), val_of_str(""));
    cc_str(&s).map(|x| val_of_str(&x))
}

fn orr_obj(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        js_set(&mut m, k, v);
    }
    Value::Object(m)
}

fn orr_get<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    opt_chain_read(v, key)
}

/// Set add with JS Set semantics (SameValueZero on strings here — names are
/// always strings by the time add() is reached).
fn orr_set_add(set: &mut Vec<String>, v: &Value) -> Result<(), String> {
    if js_typeof(v) == "string" {
        let s = units_str(&string_units_of(v));
        if !set.contains(&s) {
            set.push(s);
        }
    }
    Ok(())
}

/// extractReasoningText(item) — summary[].text then content[].text.
fn orr_extract_reasoning_text(item: &Value) -> Result<String, String> {
    for key in ["summary", "content"] {
        let arr = cc_read(item, key)?;
        if let Value::Array(items) = &arr {
            let mut parts: Vec<Vec<u16>> = Vec::new();
            for s in items {
                let t = match opt_chain_read(s, "text")? {
                    Some(t) => t.clone(),
                    None => js_values::js::undefined(),
                };
                let u = js_to_string(&cc_or(t, val_of_str("")))?;
                // filter(Boolean): drop empty/whitespace? JS filter(Boolean)
                // keeps any truthy — "" dropped, " " KEPT.
                if js_truthy(&val_of(&u)) {
                    parts.push(u);
                }
            }
            if !parts.is_empty() {
                let mut all: Vec<u16> = Vec::new();
                for (i, p) in parts.iter().enumerate() {
                    if i > 0 {
                        all.extend_from_slice(&[0x0A]);
                    }
                    all.extend_from_slice(p);
                }
                return Ok(units_str(&all));
            }
        }
    }
    Ok(String::new())
}

/// normalizeToolParameters(params)
fn orr_normalize_tool_parameters(params: &Value) -> Result<Value, String> {
    if !js_truthy(params) {
        let mut m = Map::new();
        js_set(&mut m, "type", val_of_str("object"));
        js_set(&mut m, "properties", Value::Object(Map::new()));
        return Ok(Value::Object(m));
    }
    let t = cc_read(params, "type")?;
    if t == val_of_str("object") {
        let p = cc_read(params, "properties")?;
        if !js_truthy(&p) {
            // {...params, properties: {}}
            let mut out = match orr_spread(params)? {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            js_set(&mut out, "properties", Value::Object(Map::new()));
            return Ok(Value::Object(out));
        }
    }
    Ok(params.clone())
}

/// Direction A: openaiResponsesToOpenAIRequest(model, body, stream, credentials)
fn orr_a_impl(
    model: &Value,
    body: &Value,
    stream: &Value,
    credentials: &Value,
    _entropy: &Value,
) -> Result<Value, String> {
    let _ = (model, stream, credentials);
    // if (!body.input) return body — read throws on null/undefined body
    let body_input = cc_read(body, "input")?;
    if !js_truthy(&body_input) {
        return Ok(body.clone());
    }
    // const result = { ...body }; result.messages = []
    let mut result = match orr_spread(body)? {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    js_set(&mut result, "messages", Value::Array(vec![]));
    let mut messages_vec: Vec<Value> = Vec::new();
    let body_instructions = cc_read(body, "instructions")?;
    if js_truthy(&body_instructions) {
        messages_vec.push(orr_obj(vec![
            ("role", val_of_str("system")),
            ("content", body_instructions.clone()),
        ]));
    }

    // state
    let mut current_assistant: Option<Value> = None;
    let mut pending_reasoning = String::new();
    let mut pending_reasoning_enc = String::new();
    let mut additional_tools: Vec<Value> = Vec::new();
    let mut custom_tool_names: Vec<String> = Vec::new();

    let input_items = orr_norm_input(&body_input)?;
    let input_items = match input_items {
        Some(v) => v,
        None => return Ok(body.clone()),
    };
    let items: Vec<Value> = match &input_items {
        Value::Array(a) => a.clone(),
        _ => Vec::new(), // normalizeResponsesInput only returns array|null; defensive
    };

    for item in &items {
        // const itemType = item.type || (item.role ? "message" : null)
        let it_type = cc_read(item, "type")?;
        let item_type = if js_truthy(&it_type) {
            it_type
        } else {
            let ir = cc_read(item, "role")?;
            if js_truthy(&ir) {
                val_of_str("message")
            } else {
                js_values::js::undefined()
            }
        };
        // itemType === null comparisons: JS `===` against string consts —
        // undefined/null/other never match.
        let is_msg = item_type == val_of_str("message");
        let is_fc = item_type == val_of_str("function_call");
        let is_cfc = item_type == val_of_str("custom_tool_call");
        let is_fco = item_type == val_of_str("function_call_output");
        let is_cfco = item_type == val_of_str("custom_tool_call_output");
        let is_at = item_type == val_of_str("additional_tools");
        let is_rs = item_type == val_of_str("reasoning");

        if is_msg {
            // flush currentAssistantMsg
            if let Some(ca) = current_assistant.take() {
                messages_vec.push(ca);
            }
            // content mapping
            let ic = cc_read(item, "content")?;
            let content = if let Value::Array(parts) = &ic {
                let mut mapped = Vec::new();
                for c in parts {
                    let ct = cc_read(c, "type")?;
                    if ct == val_of_str("input_text") || ct == val_of_str("output_text") {
                        let t = cc_read(c, "text")?;
                        mapped.push(orr_obj(vec![("type", val_of_str("text")), ("text", t)]));
                    } else if ct == val_of_str("input_image") {
                        let iu = cc_read(c, "image_url")?;
                        let fid = cc_read(c, "file_id")?;
                        let url = cc_or(iu, fid);
                        let url = cc_or(url, val_of_str(""));
                        let det = cc_read(c, "detail")?;
                        let detail = cc_or(det, val_of_str("auto"));
                        let mut iu_obj = Map::new();
                        js_set(&mut iu_obj, "url", url);
                        js_set(&mut iu_obj, "detail", detail);
                        mapped.push(orr_obj(vec![
                            ("type", val_of_str("image_url")),
                            ("image_url", Value::Object(iu_obj)),
                        ]));
                    } else {
                        mapped.push(c.clone());
                    }
                }
                Value::Array(mapped)
            } else {
                ic
            };
            let irole = cc_read(item, "role")?;
            let mut msg = orr_obj(vec![("role", irole.clone()), ("content", content)]);
            if irole == val_of_str("assistant") {
                // attachPendingReasoning(msg)
                if !pending_reasoning.is_empty() {
                    let mut m = match msg {
                        Value::Object(m) => m,
                        _ => Map::new(),
                    };
                    js_set(&mut m, "reasoning_content", val_of_str(&pending_reasoning));
                    msg = Value::Object(m);
                }
                if !pending_reasoning_enc.is_empty() {
                    let mut m = match msg {
                        Value::Object(m) => m,
                        _ => Map::new(),
                    };
                    js_set(
                        &mut m,
                        "encrypted_content",
                        val_of_str(&pending_reasoning_enc),
                    );
                    msg = Value::Object(m);
                }
                pending_reasoning.clear();
                pending_reasoning_enc.clear();
            } else {
                pending_reasoning.clear();
                pending_reasoning_enc.clear();
            }
            messages_vec.push(msg);
        } else if is_fc || is_cfc {
            if current_assistant.is_none() {
                // attachPendingReasoning(currentAssistantMsg) — msg is
                // {role:assistant, content:null, tool_calls:[]}
                let mut ca = orr_obj(vec![
                    ("role", val_of_str("assistant")),
                    ("content", Value::Null),
                    ("tool_calls", Value::Array(vec![])),
                ]);
                if !pending_reasoning.is_empty()
                    && let Value::Object(ref mut m) = ca
                {
                    js_set(m, "reasoning_content", val_of_str(&pending_reasoning));
                }
                if !pending_reasoning_enc.is_empty()
                    && let Value::Object(ref mut m) = ca
                {
                    js_set(m, "encrypted_content", val_of_str(&pending_reasoning_enc));
                }
                pending_reasoning.clear();
                pending_reasoning_enc.clear();
                current_assistant = Some(ca);
            }
            // name check: !item.name || typeof !== "string" || trim === ""
            let iname = cc_read(item, "name")?;
            let name_ok = js_typeof(&iname) == "string"
                && js_truthy(&iname)
                && !orr_trim_units(&iname)?.is_empty();
            if !name_ok {
                continue;
            }
            if is_cfc {
                orr_set_add(&mut custom_tool_names, &iname)?;
            }
            let tool_input = if is_cfc {
                let inp = cc_read(item, "input")?;
                let inner = if js_typeof(&inp) == "string" {
                    inp
                } else {
                    let q = cc_q(&inp, val_of_str(""));
                    orr_json_stringify(&q)?
                };
                orr_obj(vec![("input", inner)])
            } else {
                cc_read(item, "arguments")?
            };
            let args_str = if js_typeof(&tool_input) == "string" {
                tool_input
            } else {
                let q = cc_q(&tool_input, orr_obj(vec![]));
                orr_json_stringify(&q)?
            };
            let call_id = cc_read(item, "call_id")?;
            let iname_s = cc_read(item, "name")?;
            let tc = orr_obj(vec![
                ("id", call_id),
                ("type", val_of_str("function")),
                (
                    "function",
                    orr_obj(vec![("name", iname_s), ("arguments", args_str)]),
                ),
            ]);
            if let Some(Value::Object(ref mut ca)) = current_assistant
                && let Some(Value::Array(tcs)) = ca.get_mut("tool_calls")
            {
                tcs.push(tc);
            }
        } else if is_fco || is_cfco {
            if let Some(ca) = current_assistant.take() {
                messages_vec.push(ca);
            }
            let call_id = cc_read(item, "call_id")?;
            let iout = cc_read(item, "output")?;
            let content = if js_typeof(&iout) == "string" {
                iout
            } else {
                orr_json_stringify(&iout)?
            };
            messages_vec.push(orr_obj(vec![
                ("role", val_of_str("tool")),
                ("tool_call_id", call_id),
                ("content", content),
            ]));
        } else if is_at {
            let tl = cc_read(item, "tools")?;
            if let Value::Array(ts) = &tl {
                additional_tools.extend(ts.iter().cloned());
            }
        } else if is_rs {
            let txt = orr_extract_reasoning_text(item)?;
            if !txt.is_empty() {
                pending_reasoning = if pending_reasoning.is_empty() {
                    txt
                } else {
                    format!("{}\n{}", pending_reasoning, txt)
                };
            }
            let enc = cc_read(item, "encrypted_content")?;
            if js_typeof(&enc) == "string" && js_truthy(&enc) {
                pending_reasoning_enc = units_str(&string_units_of(&enc));
            }
        }
    }

    // Flush remaining
    if let Some(ca) = current_assistant.take() {
        messages_vec.push(ca);
    }
    js_set(&mut result, "messages", Value::Array(messages_vec));

    // Convert tools format
    let body_tools = cc_read(body, "tools")?;
    let mut response_tools: Vec<Value> = Vec::new();
    if let Value::Array(ts) = &body_tools {
        response_tools.extend(ts.iter().cloned());
    }
    response_tools.extend(additional_tools);
    if !response_tools.is_empty() {
        let mut mapped: Vec<Value> = Vec::new();
        for tool in &response_tools {
            // if (tool.function) return tool — truthy read; null tool throws
            let tf = cc_read(tool, "function")?;
            if js_truthy(&tf) {
                mapped.push(tool.clone());
                continue;
            }
            let tname = cc_read(tool, "name")?;
            let name_ok = js_typeof(&tname) == "string"
                && js_truthy(&tname)
                && !orr_trim_units(&tname)?.is_empty();
            if !name_ok {
                mapped.push(js_values::js::undefined()); // -> filtered by .filter(Boolean)
                continue;
            }
            let ttype = cc_read(tool, "type")?;
            if ttype == val_of_str("custom") {
                orr_set_add(&mut custom_tool_names, &tname)?;
                // formatHint = [tool.format?.syntax, tool.format?.definition]
                //              .filter(Boolean).join("\n")
                let fmt = cc_opt_read(tool, "format")?;
                let fsyn = opt_chain_read(&fmt, "syntax")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let fdef = opt_chain_read(&fmt, "definition")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let hint = {
                    let mut parts: Vec<Vec<u16>> = Vec::new();
                    for p in [fsyn, fdef] {
                        if js_truthy(&p) {
                            parts.push(js_to_string(&p)?);
                        }
                    }
                    let mut all: Vec<u16> = Vec::new();
                    for (i, p) in parts.iter().enumerate() {
                        if i > 0 {
                            all.push(0x0A);
                        }
                        all.extend_from_slice(p);
                    }
                    val_of(&all)
                };
                // description = [String(tool.description || ""), formatHint]
                //              .filter(Boolean).join("\n\n")
                let tdesc = cc_read(tool, "description")?;
                let sd = orr_string_or_empty(&cc_or(tdesc, val_of_str("")))?;
                let desc = {
                    let mut parts: Vec<Vec<u16>> = Vec::new();
                    if js_truthy(&sd) {
                        parts.push(string_units_of(&sd));
                    }
                    if js_truthy(&hint) {
                        parts.push(string_units_of(&hint));
                    }
                    let mut all: Vec<u16> = Vec::new();
                    for (i, p) in parts.iter().enumerate() {
                        if i > 0 {
                            all.extend_from_slice(&[0x0A, 0x0A]);
                        }
                        all.extend_from_slice(p);
                    }
                    val_of(&all)
                };
                let mut input_prop = Map::new();
                js_set(&mut input_prop, "type", val_of_str("string"));
                js_set(
                    &mut input_prop,
                    "description",
                    val_of_str("Raw freeform input for this custom tool"),
                );
                let mut pm = Map::new();
                js_set(&mut pm, "input", Value::Object(input_prop));
                let mut pobj = Map::new();
                js_set(&mut pobj, "type", val_of_str("object"));
                js_set(&mut pobj, "properties", Value::Object(pm));
                js_set(
                    &mut pobj,
                    "required",
                    Value::Array(vec![val_of_str("input")]),
                );
                js_set(&mut pobj, "additionalProperties", Value::Bool(false));
                let func = orr_obj(vec![
                    ("name", tname.clone()),
                    ("description", desc),
                    ("parameters", Value::Object(pobj)),
                ]);
                mapped.push(orr_obj(vec![
                    ("type", val_of_str("function")),
                    ("function", func),
                ]));
            } else {
                // Responses API function tool
                let tdesc = cc_read(tool, "description")?;
                let sd = orr_string_or_empty(&cc_or(tdesc, val_of_str("")))?;
                let tparams = cc_read(tool, "parameters")?;
                let params = orr_normalize_tool_parameters(&tparams)?;
                let tstrict = cc_read(tool, "strict")?;
                let func = orr_obj(vec![
                    ("name", tname),
                    ("description", sd),
                    ("parameters", params),
                    ("strict", tstrict),
                ]);
                mapped.push(orr_obj(vec![
                    ("type", val_of_str("function")),
                    ("function", func),
                ]));
            }
        }
        // .filter(Boolean) — drop falsy (undefined markers)
        let filtered: Vec<Value> = mapped.into_iter().filter(js_truthy).collect();
        js_set(&mut result, "tools", Value::Array(filtered));
    }
    if !custom_tool_names.is_empty() {
        let arr: Vec<Value> = custom_tool_names.iter().map(|s| val_of_str(s)).collect();
        js_set(&mut result, "_customToolNames", Value::Array(arr));
    }
    // Cleanup Responses API specific fields
    // Map Responses-only max_output_tokens to Chat max_tokens (avoid leaking
    // unknown field upstream). `!== undefined` is a VALUE check.
    let mot_v = result
        .get("max_output_tokens")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if !js_values::js::is_undefined(&mot_v) {
        let mt_v = result
            .get("max_tokens")
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if js_values::js::is_undefined(&mt_v) {
            js_set(&mut result, "max_tokens", mot_v);
        }
        result.shift_remove("max_output_tokens");
    }
    result.shift_remove("input");
    result.shift_remove("instructions");
    result.shift_remove("include");
    result.shift_remove("prompt_cache_key");
    result.shift_remove("store");
    // if (typeof result.reasoning?.effort === "string")
    let reasoning_v = result
        .get("reasoning")
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let effort_v = opt_chain_read(&reasoning_v, "effort")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if js_typeof(&effort_v) == "string" {
        js_set(&mut result, "reasoning_effort", effort_v);
    }
    result.shift_remove("reasoning");
    result.shift_remove("client_metadata");

    Ok(Value::Object(result))
}
/// extractInstructionsText(content)
fn orr_extract_instructions_text(content: &Value) -> Result<Value, String> {
    if js_typeof(content) == "string" {
        return Ok(content.clone());
    }
    if let Value::Array(items) = content {
        let mut parts: Vec<Vec<u16>> = Vec::new();
        for c in items {
            // typeof c?.text === "string" -> c.text;
            // typeof c?.content === "string" -> c.content; else ""
            let ct = opt_chain_read(c, "text")?
                .filter(|v| js_typeof(v) == "string")
                .cloned();
            let cc = opt_chain_read(c, "content")?
                .filter(|v| js_typeof(v) == "string")
                .cloned();
            let chosen = match (ct, cc) {
                (Some(t), _) => t,
                (None, Some(cc)) => cc,
                (None, None) => val_of_str(""),
            };
            // .filter(Boolean) then join("\n")
            if js_truthy(&chosen) {
                parts.push(js_to_string(&chosen)?);
            }
        }
        let mut all: Vec<u16> = Vec::new();
        for (i, p) in parts.iter().enumerate() {
            if i > 0 {
                all.push(0x0A);
            }
            all.extend_from_slice(p);
        }
        return Ok(val_of(&all));
    }
    Ok(val_of_str(""))
}

/// buildReasoningInputItem(msg) -> item or null
fn orr_build_reasoning_item(msg: &Value) -> Result<Option<Value>, String> {
    if !(js_typeof(msg) == "object" && !msg.is_null()) {
        return Ok(None);
    }
    // encrypted = (typeof msg.encrypted_content === "string" && msg.encrypted_content)
    //          || (typeof msg.reasoning_encrypted_content === "string" && ...)
    //          || (typeof msg.reasoning?.encrypted_content === "string" && ...)
    //          || ""
    let mut encrypted = String::new();
    for key in ["encrypted_content", "reasoning_encrypted_content"] {
        let v = cc_read(msg, key)?;
        if js_typeof(&v) == "string" && js_truthy(&v) {
            encrypted = units_str(&string_units_of(&v));
            break;
        }
    }
    if encrypted.is_empty() {
        let reasoning = cc_read(msg, "reasoning")?;
        let re = opt_chain_read(&reasoning, "encrypted_content")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if js_typeof(&re) == "string" && js_truthy(&re) {
            encrypted = units_str(&string_units_of(&re));
        }
    }
    // summaryText
    let mut summary_text = String::new();
    let rc = cc_read(msg, "reasoning_content")?;
    if js_typeof(&rc) == "string" && !orr_trim_units(&rc)?.is_empty() {
        summary_text = units_str(&string_units_of(&rc));
    } else {
        let r = cc_read(msg, "reasoning")?;
        if js_typeof(&r) == "string" && !orr_trim_units(&r)?.is_empty() {
            summary_text = units_str(&string_units_of(&r));
        } else {
            let rd = cc_read(msg, "reasoning_details")?;
            if let Value::Array(details) = &rd {
                let mut parts: Vec<Vec<u16>> = Vec::new();
                for d in details {
                    let dt = opt_chain_read(d, "text")?
                        .filter(|v| js_typeof(v) == "string")
                        .cloned();
                    let dc = opt_chain_read(d, "content")?
                        .filter(|v| js_typeof(v) == "string")
                        .cloned();
                    let chosen = match (dt, dc) {
                        (Some(t), _) => t,
                        (None, Some(cc)) => cc,
                        (None, None) => continue,
                    };
                    parts.push(js_to_string(&chosen)?);
                }
                // .filter(Boolean).join("\n")
                let mut all: Vec<u16> = Vec::new();
                let mut first = true;
                for p in parts {
                    // filter(Boolean) drops "" strings — a "" part has empty units
                    if p.is_empty() {
                        continue;
                    }
                    if !first {
                        all.push(0x0A);
                    }
                    first = false;
                    all.extend_from_slice(&p);
                }
                summary_text = units_str(&all);
            }
        }
    }
    if encrypted.is_empty() && summary_text.is_empty() {
        return Ok(None);
    }
    let mut item = Map::new();
    js_set(&mut item, "type", val_of_str("reasoning"));
    if !summary_text.is_empty() {
        let mut s = Map::new();
        js_set(&mut s, "type", val_of_str("summary_text"));
        js_set(&mut s, "text", val_of_str(&summary_text));
        js_set(&mut item, "summary", Value::Array(vec![Value::Object(s)]));
    }
    if !encrypted.is_empty() {
        js_set(&mut item, "encrypted_content", val_of_str(&encrypted));
    }
    Ok(Some(Value::Object(item)))
}

/// Direction B: openaiToOpenAIResponsesRequest(model, body, stream, credentials)
fn orr_b_impl(
    model: &Value,
    body: &Value,
    stream: &Value,
    credentials: &Value,
    entropy: &Value,
) -> Result<Value, String> {
    let _ = (stream, credentials);
    // if (body.input) { passthrough branch }
    let body_input = cc_read(body, "input")?;
    if js_truthy(&body_input) {
        // const out = { ...body, model, stream: true }
        let mut out = match orr_spread(body)? {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        js_set(&mut out, "model", model.clone());
        js_set(&mut out, "stream", Value::Bool(true));
        let mot = out
            .get("max_output_tokens")
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if js_values::js::is_undefined(&mot) {
            let mct = out
                .get("max_completion_tokens")
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let mt = out
                .get("max_tokens")
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let fill = if !js_values::js::is_undefined(&mct) {
                mct
            } else if !js_values::js::is_undefined(&mt) {
                mt
            } else {
                js_values::js::undefined()
            };
            if !js_values::js::is_undefined(&fill) {
                js_set(&mut out, "max_output_tokens", fill);
            }
        }
        out.shift_remove("max_tokens");
        out.shift_remove("max_completion_tokens");
        return Ok(Value::Object(out));
    }

    // result = { model, input: [], stream: true, store: false }
    let mut result = Map::new();
    js_set(&mut result, "model", model.clone());
    js_set(&mut result, "input", Value::Array(vec![]));
    js_set(&mut result, "stream", Value::Bool(true));
    js_set(&mut result, "store", Value::Bool(false));

    let body_messages = cc_read(body, "messages")?;
    let messages = cc_or(body_messages, Value::Array(vec![]));
    let msgs_iter = cc_iterate(&messages, "messages")?;
    let mut has_system = false;

    for msg in &msgs_iter {
        let mrole = cc_read(msg, "role")?;
        if mrole == val_of_str("system") || mrole == val_of_str("developer") {
            if !has_system {
                let mcontent = cc_read(msg, "content")?;
                let instr = orr_extract_instructions_text(&mcontent)?;
                js_set(&mut result, "instructions", instr);
                has_system = true;
            }
            continue;
        }
        if mrole == val_of_str("user") || mrole == val_of_str("assistant") {
            if mrole == val_of_str("assistant")
                && let Some(ri) = orr_build_reasoning_item(msg)?
                && let Some(Value::Array(input)) = result.get_mut("input")
            {
                input.push(ri);
            }
            let content_type = if mrole == val_of_str("user") {
                val_of_str("input_text")
            } else {
                val_of_str("output_text")
            };
            let mcontent = cc_read(msg, "content")?;
            let content = if js_typeof(&mcontent) == "string" {
                Value::Array(vec![orr_obj(vec![
                    ("type", content_type.clone()),
                    ("text", mcontent.clone()),
                ])])
            } else if let Value::Array(parts) = &mcontent {
                let mut mapped = Vec::new();
                for c in parts {
                    let ct = cc_read(c, "type")?;
                    if ct == val_of_str("text") {
                        let t = cc_read(c, "text")?;
                        mapped.push(orr_obj(vec![("type", content_type.clone()), ("text", t)]));
                    } else if ct == val_of_str("image_url") {
                        let iu = cc_read(c, "image_url")?;
                        let url = if js_typeof(&iu) == "string" {
                            iu.clone()
                        } else {
                            opt_chain_read(&iu, "url")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined)
                        };
                        let det = opt_chain_read(&iu, "detail")?
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined);
                        let detail = cc_or(det, val_of_str("auto"));
                        mapped.push(orr_obj(vec![
                            ("type", val_of_str("input_image")),
                            ("image_url", url),
                            ("detail", detail),
                        ]));
                    } else if ct == val_of_str("input_image") {
                        mapped.push(c.clone());
                    } else {
                        // text = c.text || c.content || JSON.stringify(c)
                        let ctext = cc_read(c, "text")?;
                        let ccont = cc_read(c, "content")?;
                        let mut text = cc_or(ctext, ccont);
                        if !js_truthy(&text) {
                            text = orr_json_stringify(c)?;
                        }
                        let text_out = if js_typeof(&text) == "string" {
                            text
                        } else {
                            orr_json_stringify(&text)?
                        };
                        mapped.push(orr_obj(vec![
                            ("type", content_type.clone()),
                            ("text", text_out),
                        ]));
                    }
                }
                Value::Array(mapped)
            } else {
                Value::Array(vec![])
            };
            let clen = match &content {
                Value::Array(a) => a.len(),
                _ => 0,
            };
            if clen > 0
                && let Some(Value::Array(input)) = result.get_mut("input")
            {
                input.push(orr_obj(vec![
                    ("type", val_of_str("message")),
                    ("role", mrole.clone()),
                    ("content", content),
                ]));
            }
            // tool_calls
            if mrole == val_of_str("assistant") {
                let tcs = cc_read(msg, "tool_calls")?;
                if js_truthy(&tcs) {
                    let tc_items = cc_iterate(&tcs, "msg.tool_calls")?;
                    for tc in &tc_items {
                        // name = typeof tc.function?.name === "string" ? trim : ""
                        // tc.function?.name — the ?. guards .name only;
                        // tc.function itself throws on null/undefined tc.
                        let tcf = cc_read(tc, "function")?;
                        let tname_raw = opt_chain_read(&tcf, "name")?
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined);
                        let name = if js_typeof(&tname_raw) == "string" {
                            let u = js_trim_units(&string_units_of(&tname_raw));
                            val_of(&u)
                        } else {
                            val_of_str("")
                        };
                        if !js_truthy(&name) {
                            continue;
                        }
                        let tc_id = cc_read(tc, "id")?;
                        let call_id = orr_clamp(&tc_id, entropy)?;
                        let name_sliced = orr_slice0(&name, ORR_MAX_TOOL_NAME_LEN)?;
                        let targs = opt_chain_read(&tcf, "arguments")?
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined);
                        let args = orr_coerce_args(&targs)?;
                        if let Some(Value::Array(input)) = result.get_mut("input") {
                            input.push(orr_obj(vec![
                                ("type", val_of_str("function_call")),
                                ("call_id", call_id),
                                ("name", name_sliced),
                                ("arguments", args),
                            ]));
                        }
                    }
                }
            }
            // tool role handled below (separate branch in JS: msg.role === tool)
        } else if mrole == val_of_str("tool") {
            let tcid = cc_read(msg, "tool_call_id")?;
            let call_id = orr_clamp(&tcid, entropy)?;
            let mcontent = cc_read(msg, "content")?;
            let output = orr_coerce_output(&mcontent)?;
            if let Some(Value::Array(input)) = result.get_mut("input") {
                input.push(orr_obj(vec![
                    ("type", val_of_str("function_call_output")),
                    ("call_id", call_id),
                    ("output", output),
                ]));
            }
        }
    }

    if !has_system {
        js_set(&mut result, "instructions", val_of_str(""));
    }
    // Convert tools format — body.tools && Array.isArray(body.tools)
    let body_tools = cc_read(body, "tools")?;
    if js_truthy(&body_tools)
        && let Value::Array(tools) = &body_tools
    {
        let mut mapped: Vec<Value> = Vec::new();
        for tool in tools {
            let ttype = cc_read(tool, "type")?;
            if ttype == val_of_str("function") {
                // Strict upstreams reject nameless/overlong tool declarations
                let tf = opt_chain_read(tool, "function")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let tname_raw = opt_chain_read(&tf, "name")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let name = if js_typeof(&tname_raw) == "string" {
                    let u = js_trim_units(&string_units_of(&tname_raw));
                    val_of(&u)
                } else {
                    val_of_str("")
                };
                if !js_truthy(&name) {
                    mapped.push(js_values::js::undefined());
                    continue;
                }
                let name_sliced = orr_slice0(&name, ORR_MAX_TOOL_NAME_LEN)?;
                let tdesc = opt_chain_read(&tf, "description")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let sd = orr_string_or_empty(&cc_or(tdesc, val_of_str("")))?;
                let tparams = opt_chain_read(&tf, "parameters")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let params = orr_normalize_tool_parameters(&tparams)?;
                let tstrict = opt_chain_read(&tf, "strict")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                mapped.push(orr_obj(vec![
                    ("type", val_of_str("function")),
                    ("name", name_sliced),
                    ("description", sd),
                    ("parameters", params),
                    ("strict", tstrict),
                ]));
            } else {
                mapped.push(tool.clone());
            }
        }
        let filtered: Vec<Value> = mapped.into_iter().filter(js_truthy).collect();
        js_set(&mut result, "tools", Value::Array(filtered));
    }

    // Pass through other relevant fields — JS assignment order matters for
    // key order in the emitted object.
    let temp = cc_read(body, "temperature")?;
    if !js_values::js::is_undefined(&temp) {
        js_set(&mut result, "temperature", temp);
    }
    let mot = cc_read(body, "max_output_tokens")?;
    let mct = cc_read(body, "max_completion_tokens")?;
    let mt = cc_read(body, "max_tokens")?;
    if !js_values::js::is_undefined(&mot) {
        js_set(&mut result, "max_output_tokens", mot);
    } else if !js_values::js::is_undefined(&mct) {
        js_set(&mut result, "max_output_tokens", mct);
    } else if !js_values::js::is_undefined(&mt) {
        js_set(&mut result, "max_output_tokens", mt);
    }
    let top_p = cc_read(body, "top_p")?;
    if !js_values::js::is_undefined(&top_p) {
        js_set(&mut result, "top_p", top_p);
    }
    let reasoning = cc_read(body, "reasoning")?;
    if !js_values::js::is_undefined(&reasoning) {
        js_set(&mut result, "reasoning", reasoning);
    }
    let reff = cc_read(body, "reasoning_effort")?;
    if !js_values::js::is_undefined(&reff) {
        // overwrites result.reasoning when both present (same key position)
        js_set(
            &mut result,
            "reasoning",
            orr_obj(vec![("effort", reff), ("summary", val_of_str("auto"))]),
        );
    }
    let st = cc_read(body, "service_tier")?;
    if !js_values::js::is_undefined(&st) {
        js_set(&mut result, "service_tier", st);
    }
    let pck = cc_read(body, "prompt_cache_key")?;
    if !js_values::js::is_undefined(&pck) {
        js_set(&mut result, "prompt_cache_key", pck);
    }

    Ok(Value::Object(result))
}

// ── public contract ─────────────────────────────────────────────────────────

pub fn openai_responses_to_open_ai_request_value(
    model: Value,
    body: Value,
    stream: Value,
    credentials: Value,
    entropy: Value,
) -> Result<Value, String> {
    orr_a_impl(&model, &body, &stream, &credentials, &entropy)
}

pub fn openai_to_open_ai_responses_request_value(
    model: Value,
    body: Value,
    stream: Value,
    credentials: Value,
    entropy: Value,
) -> Result<Value, String> {
    orr_b_impl(&model, &body, &stream, &credentials, &entropy)
}

/// Typed wrapper over the `openai_responses_to_open_ai_request_value` engine (former micro-crate lib API).
pub fn openai_responses_to_open_ai_request(
    model: &Value,
    body: &Value,
    stream: &Value,
    credentials: &Value,
    entropy: &Value,
) -> Result<Value, String> {
    openai_responses_to_open_ai_request_value(
        model.clone(),
        body.clone(),
        stream.clone(),
        credentials.clone(),
        entropy.clone(),
    )
}

/// Typed wrapper over the `openai_to_open_ai_responses_request_value` engine (former micro-crate lib API).
pub fn openai_to_open_ai_responses_request(
    model: &Value,
    body: &Value,
    stream: &Value,
    credentials: &Value,
    entropy: &Value,
) -> Result<Value, String> {
    openai_to_open_ai_responses_request_value(
        model.clone(),
        body.clone(),
        stream.clone(),
        credentials.clone(),
        entropy.clone(),
    )
}
