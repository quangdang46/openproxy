#![forbid(unsafe_code)]

//! OpenAI ↔ OpenAI Responses response translation. Concerns calls rewired to `crate::shared::concerns_engine`.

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
} // ── openai-responses-response domain ────────────────────────────────────────

fn ors_undef() -> Value {
    js_values::js::undefined()
}

/// `v` read as `state.key` — undefined when absent; throws on nullish state.
fn ors_state_read(state: &Value, key: &str) -> Result<Value, String> {
    Ok(js_prop_read(state, key)?.cloned().unwrap_or_else(ors_undef))
}

fn ors_state_write(state: &mut Value, key: &str, val: Value) -> Result<(), String> {
    state_assign(state, key, val)
}

/// `state.key` truthiness.
fn ors_state_truthy(state: &Value, key: &str) -> Result<bool, String> {
    Ok(js_truthy(&ors_state_read(state, key)?))
}

/// Generic `obj[key]` read where key is already a JS property-key string.
fn ors_idx_read(v: &Value, key: &str) -> Result<Value, String> {
    Ok(index_read(v, key)?.unwrap_or_else(ors_undef))
}

fn ors_idx_write(v: &mut Value, key: &str, val: Value) -> Result<(), String> {
    index_write(v, key, val)
}

/// Read `state.<container>` then `[key]` — two-level access used everywhere.
fn ors_nested_read(state: &Value, container: &str, key: &str) -> Result<Value, String> {
    let c = ors_state_read(state, container)?;
    ors_idx_read(&c, key)
}

fn ors_nested_write(
    state: &mut Value,
    container: &str,
    key: &str,
    val: Value,
) -> Result<(), String> {
    let mut c = ors_state_read(state, container)?;
    index_write(&mut c, key, val.clone())?;
    ors_state_write(state, container, c)
}

/// `state.<container>[key] = val` where the container itself may be absent —
/// JS throws `Cannot set properties of undefined` on the inner write.
fn ors_nested_write_strict(
    state: &mut Value,
    container: &str,
    key: &str,
    val: Value,
) -> Result<(), String> {
    let mut c = ors_state_read(state, container)?;
    index_write(&mut c, key, val)?;
    ors_state_write(state, container, c)
}

/// ToPropertyKey for computed indexes (tc.index ?? 0 etc).
fn ors_pkey(v: &Value) -> Result<String, String> {
    Ok(units_str(&js_to_string(v)?))
}

/// `for (const k in v)` keys — nullish/primitives iterate nothing; $map/$set
/// markers stand in for real Map/Set which have no enumerable string keys.
fn ors_for_in_keys(v: &Value) -> Result<Vec<String>, String> {
    if loose_nullish(v) {
        return Ok(Vec::new());
    }
    if marker(v).is_some() {
        return Ok(Vec::new());
    }
    js_object_keys(v)
}

/// JS `parseInt(s)` (string arg, radix 10 auto-detect for 0x).
fn ors_parse_int(s: &str) -> f64 {
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    let mut neg = false;
    if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
        neg = chars[i] == '-';
        i += 1;
    }
    // 0x / 0X hex
    if i + 1 < chars.len() && chars[i] == '0' && (chars[i + 1] == 'x' || chars[i + 1] == 'X') {
        let mut j = i + 2;
        let mut val: u64 = 0;
        let mut any = false;
        while j < chars.len() {
            let d = chars[j].to_digit(16);
            match d {
                Some(d) => {
                    val = val.saturating_mul(16).saturating_add(d as u64);
                    any = true;
                    j += 1;
                }
                None => break,
            }
        }
        if !any {
            return f64::NAN;
        }
        let r = val as f64;
        return if neg { -r } else { r };
    }
    let mut j = i;
    let mut val: f64 = 0.0;
    let mut any = false;
    while j < chars.len() && chars[j].is_ascii_digit() {
        val = val * 10.0 + (chars[j] as u64 - '0' as u64) as f64;
        any = true;
        j += 1;
    }
    if !any {
        return f64::NAN;
    }
    if neg { -val } else { val }
}

/// `Number.isInteger(v)` — true only for real JS numbers with integer value.
fn ors_is_integer(v: &Value) -> bool {
    match js_typeof(v) {
        "number" => {
            let n = js_values::js::as_number(v).unwrap_or(f64::NAN);
            n.is_finite() && n.fract() == 0.0
        }
        _ => false,
    }
}

/// `[a, b].find(Number.isInteger)` — first passing element or undefined.
fn ors_find_integer(items: &[Value]) -> Value {
    for it in items {
        if ors_is_integer(it) {
            return it.clone();
        }
    }
    ors_undef()
}

/// `state.seq` prefix-`++`: ToNumber + 1, written back (NaN stays NaN).
fn ors_next_seq(state: &mut Value) -> Result<Value, String> {
    let cur = ors_state_read(state, "seq")?;
    let n = js_to_number(&cur) + 1.0;
    let nv = js_values::js::number(n);
    ors_state_write(state, "seq", nv.clone())?;
    Ok(nv)
}

/// `emit(eventType, data)` — appends sequence_number then pushes the event.
fn ors_emit(
    state: &mut Value,
    events: &mut Vec<Value>,
    event_type: &str,
    mut data: Value,
) -> Result<(), String> {
    let seq = ors_next_seq(state)?;
    index_write(&mut data, "sequence_number", seq)?;
    let mut ev = Map::new();
    js_set(&mut ev, "event", val_of_str(event_type));
    js_set(&mut ev, "data", data);
    events.push(Value::Object(ev));
    Ok(())
}

// ── Map / Set marker ops (SameValueZero) ─────────────────────────────────────

fn ors_svz(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
        ("number", "number") => {
            let (x, y) = (js_values::js::as_number(a), js_values::js::as_number(b));
            match (x, y) {
                (Some(x), Some(y)) => x == y || (x.is_nan() && y.is_nan()),
                _ => false,
            }
        }
        ("string", "string") => string_units_of(a) == string_units_of(b),
        ("boolean", "boolean") => a == b,
        ("undefined", "undefined") => true,
        ("object", "object") => a == b, // null===null; objects by identity (wire: structural approx)
        ("bigint", "bigint") => a == b,
        _ => false,
    }
}

fn ors_map_pairs(map: &Value) -> Result<&Vec<Value>, String> {
    let Some((_, pairs)) = marker(map).filter(|(k, _)| *k == "$map") else {
        return Err("TypeError: map operation on non-Map".to_string());
    };
    pairs
        .as_array()
        .ok_or_else(|| "TypeError: corrupt $map marker".to_string())
}

fn ors_map_get(map: &Value, key: &Value) -> Result<Option<Value>, String> {
    for pair in ors_map_pairs(map)? {
        if let Value::Array(kv) = pair
            && kv.len() == 2
            && ors_svz(&kv[0], key)
        {
            return Ok(Some(kv[1].clone()));
        }
    }
    Ok(None)
}

fn ors_map_has(map: &Value, key: &Value) -> Result<bool, String> {
    Ok(ors_map_get(map, key)?.is_some())
}

/// `map.set(k, v)` — replaces in place (position kept) or appends.
fn ors_map_set(map: &mut Value, key: Value, val: Value) -> Result<(), String> {
    let Value::Object(m) = map else {
        return Err("TypeError: map operation on non-Map".to_string());
    };
    let Some(pairs_v) = m.get_mut("$map") else {
        return Err("TypeError: map operation on non-Map".to_string());
    };
    let Some(pairs) = pairs_v.as_array_mut() else {
        return Err("TypeError: corrupt $map marker".to_string());
    };
    for pair in pairs.iter_mut() {
        if let Value::Array(kv) = pair
            && kv.len() == 2
            && ors_svz(&kv[0], &key)
        {
            kv[1] = val;
            return Ok(());
        }
    }
    pairs.push(Value::Array(vec![key, val]));
    Ok(())
}

fn ors_map_size(map: &Value) -> Result<f64, String> {
    Ok(ors_map_pairs(map)?.len() as f64)
}

fn ors_set_items(set: &Value) -> Result<&Vec<Value>, String> {
    let Some((_, items)) = marker(set).filter(|(k, _)| *k == "$set") else {
        return Err("TypeError: set operation on non-Set".to_string());
    };
    items
        .as_array()
        .ok_or_else(|| "TypeError: corrupt $set marker".to_string())
}

fn ors_set_has(set: &Value, key: &Value) -> Result<bool, String> {
    Ok(ors_set_items(set)?.iter().any(|x| ors_svz(x, key)))
}

fn ors_set_add(set: &mut Value, key: Value) -> Result<(), String> {
    let Value::Object(m) = set else {
        return Err("TypeError: set operation on non-Set".to_string());
    };
    let Some(items_v) = m.get_mut("$set") else {
        return Err("TypeError: set operation on non-Set".to_string());
    };
    let Some(items) = items_v.as_array_mut() else {
        return Err("TypeError: corrupt $set marker".to_string());
    };
    if !items.iter().any(|x| ors_svz(x, &key)) {
        items.push(key);
    }
    Ok(())
}

/// `x instanceof Map` over the wire.
fn ors_is_map(v: &Value) -> bool {
    marker(v).map(|(k, _)| k) == Some("$map")
}

fn ors_is_set(v: &Value) -> bool {
    marker(v).map(|(k, _)| k) == Some("$set")
}

/// `state.<container> ??= new Map()` / `new Set()`.
fn ors_ensure_col(state: &mut Value, key: &str, is_set: bool) -> Result<(), String> {
    let cur = ors_state_read(state, key)?;
    if loose_nullish(&cur) {
        let fresh = if is_set {
            json!({ "$set": [] })
        } else {
            json!({ "$map": [] })
        };
        ors_state_write(state, key, fresh)?;
    }
    Ok(())
}

// ── direction A: openaiToOpenAIResponsesResponse ─────────────────────────────

/// `toResponsesUsage(usage)` — null unless both token counts are integers
/// and sum > 0.
fn ors_to_responses_usage(usage: &Value) -> Result<Value, String> {
    // `!usage || typeof usage !== "object"` → null
    if !js_truthy(usage) || js_typeof(usage) != "object" {
        return Ok(Value::Null);
    }
    // `[usage.input_tokens, usage.prompt_tokens].find(Number.isInteger)`
    let input_tokens = ors_find_integer(&[
        ors_read_or_undef(usage, "input_tokens")?,
        ors_read_or_undef(usage, "prompt_tokens")?,
    ]);
    let output_tokens = ors_find_integer(&[
        ors_read_or_undef(usage, "output_tokens")?,
        ors_read_or_undef(usage, "completion_tokens")?,
    ]);
    if js_values::js::is_undefined(&input_tokens) || js_values::js::is_undefined(&output_tokens) {
        return Ok(Value::Null);
    }
    let in_n = js_values::js::as_number(&input_tokens).unwrap_or(f64::NAN);
    let out_n = js_values::js::as_number(&output_tokens).unwrap_or(f64::NAN);
    if in_n + out_n <= 0.0 {
        return Ok(Value::Null);
    }
    let mut ru = Map::new();
    js_set(&mut ru, "input_tokens", input_tokens);
    js_set(&mut ru, "output_tokens", output_tokens);
    js_set(&mut ru, "total_tokens", js_values::js::number(in_n + out_n));
    // cached / reasoning details — `?.` chains on the details objects
    let cached_tokens = ors_find_integer(&[
        ors_opt_chain(usage, "input_tokens_details", "cached_tokens")?,
        ors_opt_chain(usage, "prompt_tokens_details", "cached_tokens")?,
    ]);
    let reasoning_tokens = ors_find_integer(&[
        ors_opt_chain(usage, "output_tokens_details", "reasoning_tokens")?,
        ors_opt_chain(usage, "completion_tokens_details", "reasoning_tokens")?,
    ]);
    if ors_is_integer(&cached_tokens) {
        let mut d = Map::new();
        js_set(&mut d, "cached_tokens", cached_tokens);
        js_set(&mut ru, "input_tokens_details", Value::Object(d));
    }
    if ors_is_integer(&reasoning_tokens) {
        let mut d = Map::new();
        js_set(&mut d, "reasoning_tokens", reasoning_tokens);
        js_set(&mut ru, "output_tokens_details", Value::Object(d));
    }
    Ok(Value::Object(ru))
}

/// `v.key` read → undefined when absent (never throws on primitives).
fn ors_read_or_undef(v: &Value, key: &str) -> Result<Value, String> {
    Ok(js_prop_read(v, key)?.cloned().unwrap_or_else(ors_undef))
}

/// `v?.a?.b`-ish: `outer` nullish → undefined; else `outer.inner` read
/// (nullish inner → undefined; primitives → undefined; throws on null inner
/// only via js_prop_read — matching `?.` which does NOT throw on null inner).
fn ors_opt_chain(v: &Value, outer: &str, inner: &str) -> Result<Value, String> {
    let o = opt_read(v, outer)?;
    match o {
        None => Ok(ors_undef()),
        Some(ov) => {
            if loose_nullish(&ov) {
                return Ok(ors_undef());
            }
            // `outer?.inner` — inner read throws only if outer is null/undef,
            // already excluded; primitives box → undefined.
            Ok(js_prop_read(&ov, inner)?.cloned().unwrap_or_else(ors_undef))
        }
    }
}

/// `state.reasoningBuf += text` then nothing else — shared tail.
fn ors_reasoning_buf_add(state: &mut Value, text: &Value) -> Result<(), String> {
    let buf = ors_state_read(state, "reasoningBuf")?;
    let sum = js_add(&buf, text)?;
    ors_state_write(state, "reasoningBuf", sum)
}

fn ors_start_reasoning(
    state: &mut Value,
    events: &mut Vec<Value>,
    idx: &Value,
) -> Result<(), String> {
    let rid = ors_state_read(state, "reasoningId")?;
    if js_truthy(&rid) {
        return Ok(());
    }
    // state.reasoningId = `rs_${state.responseId}_${idx}`
    let resp_id = ors_state_read(state, "responseId")?;
    let rid_str = format!(
        "rs_{}_{}",
        units_str(&js_to_string(&resp_id)?),
        units_str(&js_to_string(idx)?)
    );
    ors_state_write(state, "reasoningId", val_of_str(&rid_str))?;
    ors_state_write(state, "reasoningIndex", idx.clone())?;

    let mut item = Map::new();
    js_set(&mut item, "id", val_of_str(&rid_str));
    js_set(&mut item, "type", val_of_str("reasoning"));
    js_set(&mut item, "summary", Value::Array(vec![]));

    let mut d1 = Map::new();
    js_set(&mut d1, "type", val_of_str("response.output_item.added"));
    js_set(&mut d1, "output_index", idx.clone());
    js_set(&mut d1, "item", Value::Object(item));
    ors_emit(
        state,
        events,
        "response.output_item.added",
        Value::Object(d1),
    )?;

    let mut part = Map::new();
    js_set(&mut part, "type", val_of_str("summary_text"));
    js_set(&mut part, "text", val_of_str(""));
    let mut d2 = Map::new();
    js_set(
        &mut d2,
        "type",
        val_of_str("response.reasoning_summary_part.added"),
    );
    js_set(&mut d2, "item_id", val_of_str(&rid_str));
    js_set(&mut d2, "output_index", idx.clone());
    js_set(&mut d2, "summary_index", js_values::js::number(0.0));
    js_set(&mut d2, "part", Value::Object(part));
    ors_emit(
        state,
        events,
        "response.reasoning_summary_part.added",
        Value::Object(d2),
    )?;
    ors_state_write(state, "reasoningPartAdded", Value::Bool(true))?;
    Ok(())
}

fn ors_emit_reasoning_delta(
    state: &mut Value,
    events: &mut Vec<Value>,
    text: &Value,
) -> Result<(), String> {
    if !js_truthy(text) {
        return Ok(());
    }
    ors_reasoning_buf_add(state, text)?;
    let rid = ors_state_read(state, "reasoningId")?;
    let ridx = ors_state_read(state, "reasoningIndex")?;
    let mut d = Map::new();
    js_set(
        &mut d,
        "type",
        val_of_str("response.reasoning_summary_text.delta"),
    );
    js_set(&mut d, "item_id", rid);
    js_set(&mut d, "output_index", ridx);
    js_set(&mut d, "summary_index", js_values::js::number(0.0));
    js_set(&mut d, "delta", text.clone());
    ors_emit(
        state,
        events,
        "response.reasoning_summary_text.delta",
        Value::Object(d),
    )
}

/// `recordCompletedOutputItem(state, outputIndex, item)`.
fn ors_record_completed_item(
    state: &mut Value,
    output_index: &Value,
    item: Value,
) -> Result<(), String> {
    ors_ensure_col(state, "completedOutputItems", false)?;
    // Number.isInteger(outputIndex) ? outputIndex : Number.parseInt(outputIndex,10) || 0
    let index = if ors_is_integer(output_index) {
        output_index.clone()
    } else {
        // Number.parseInt coerces arg to string, radix 10 (no hex).
        let s = units_str(&js_to_string(output_index)?);
        let p = ors_parse_int_radix(&s, 10);
        if js_truthy(&js_values::js::number(p)) {
            js_values::js::number(p)
        } else {
            js_values::js::number(0.0)
        }
    };
    let mut coll = ors_state_read(state, "completedOutputItems")?;
    if !ors_is_map(&coll) {
        // `state.completedOutputItems.set is not a function`
        return Err("TypeError: state.completedOutputItems.set is not a function".to_string());
    }
    ors_map_set(&mut coll, index, item)?;
    ors_state_write(state, "completedOutputItems", coll)
}

/// `parseInt(s, radix)` — radix forced; no 0x detection.
fn ors_parse_int_radix(s: &str, radix: u32) -> f64 {
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    let mut neg = false;
    if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
        neg = chars[i] == '-';
        i += 1;
    }
    let mut val: f64 = 0.0;
    let mut any = false;
    while i < chars.len() {
        match chars[i].to_digit(radix) {
            Some(d) => {
                val = val * radix as f64 + d as f64;
                any = true;
                i += 1;
            }
            None => break,
        }
    }
    if !any {
        return f64::NAN;
    }
    if neg { -val } else { val }
}

fn ors_close_reasoning(state: &mut Value, events: &mut Vec<Value>) -> Result<(), String> {
    let rid = ors_state_read(state, "reasoningId")?;
    let done = ors_state_read(state, "reasoningDone")?;
    if !js_truthy(&rid) || js_truthy(&done) {
        return Ok(());
    }
    ors_state_write(state, "reasoningDone", Value::Bool(true))?;
    let ridx = ors_state_read(state, "reasoningIndex")?;
    let rbuf = ors_state_read(state, "reasoningBuf")?;

    let mut d1 = Map::new();
    js_set(
        &mut d1,
        "type",
        val_of_str("response.reasoning_summary_text.done"),
    );
    js_set(&mut d1, "item_id", rid.clone());
    js_set(&mut d1, "output_index", ridx.clone());
    js_set(&mut d1, "summary_index", js_values::js::number(0.0));
    js_set(&mut d1, "text", rbuf.clone());
    ors_emit(
        state,
        events,
        "response.reasoning_summary_text.done",
        Value::Object(d1),
    )?;

    let mut part = Map::new();
    js_set(&mut part, "type", val_of_str("summary_text"));
    js_set(&mut part, "text", rbuf.clone());
    let mut d2 = Map::new();
    js_set(
        &mut d2,
        "type",
        val_of_str("response.reasoning_summary_part.done"),
    );
    js_set(&mut d2, "item_id", rid.clone());
    js_set(&mut d2, "output_index", ridx.clone());
    js_set(&mut d2, "summary_index", js_values::js::number(0.0));
    js_set(&mut d2, "part", Value::Object(part));
    ors_emit(
        state,
        events,
        "response.reasoning_summary_part.done",
        Value::Object(d2),
    )?;

    let mut summary = Map::new();
    js_set(&mut summary, "type", val_of_str("summary_text"));
    js_set(&mut summary, "text", rbuf.clone());
    let mut item = Map::new();
    js_set(&mut item, "id", rid);
    js_set(&mut item, "type", val_of_str("reasoning"));
    js_set(
        &mut item,
        "summary",
        Value::Array(vec![Value::Object(summary)]),
    );

    let mut d3 = Map::new();
    js_set(&mut d3, "type", val_of_str("response.output_item.done"));
    js_set(&mut d3, "output_index", ridx.clone());
    js_set(&mut d3, "item", Value::Object(item.clone()));
    ors_emit(
        state,
        events,
        "response.output_item.done",
        Value::Object(d3),
    )?;

    ors_record_completed_item(state, &ridx, Value::Object(item))
}

fn ors_emit_text_content(
    state: &mut Value,
    events: &mut Vec<Value>,
    idx: &Value,
    content: &Value,
) -> Result<(), String> {
    let key = ors_pkey(idx)?;
    let added = ors_nested_read(state, "msgItemAdded", &key)?;
    let resp_id = ors_state_read(state, "responseId")?;
    let resp_str = units_str(&js_to_string(&resp_id)?);
    let idx_str = units_str(&js_to_string(idx)?);
    let msg_id = format!("msg_{resp_str}_{idx_str}");

    if !js_truthy(&added) {
        ors_nested_write(state, "msgItemAdded", &key, Value::Bool(true))?;
        let mut item = Map::new();
        js_set(&mut item, "id", val_of_str(&msg_id));
        js_set(&mut item, "type", val_of_str("message"));
        js_set(&mut item, "content", Value::Array(vec![]));
        js_set(&mut item, "role", val_of_str("assistant"));
        let mut d = Map::new();
        js_set(&mut d, "type", val_of_str("response.output_item.added"));
        js_set(&mut d, "output_index", idx.clone());
        js_set(&mut d, "item", Value::Object(item));
        ors_emit(
            state,
            events,
            "response.output_item.added",
            Value::Object(d),
        )?;
    }

    let cadded = ors_nested_read(state, "msgContentAdded", &key)?;
    if !js_truthy(&cadded) {
        ors_nested_write(state, "msgContentAdded", &key, Value::Bool(true))?;
        let mut part = Map::new();
        js_set(&mut part, "type", val_of_str("output_text"));
        js_set(&mut part, "annotations", Value::Array(vec![]));
        js_set(&mut part, "logprobs", Value::Array(vec![]));
        js_set(&mut part, "text", val_of_str(""));
        let mut d = Map::new();
        js_set(&mut d, "type", val_of_str("response.content_part.added"));
        js_set(&mut d, "item_id", val_of_str(&msg_id));
        js_set(&mut d, "output_index", idx.clone());
        js_set(&mut d, "content_index", js_values::js::number(0.0));
        js_set(&mut d, "part", Value::Object(part));
        ors_emit(
            state,
            events,
            "response.content_part.added",
            Value::Object(d),
        )?;
    }

    let mut d = Map::new();
    js_set(&mut d, "type", val_of_str("response.output_text.delta"));
    js_set(&mut d, "item_id", val_of_str(&msg_id));
    js_set(&mut d, "output_index", idx.clone());
    js_set(&mut d, "content_index", js_values::js::number(0.0));
    js_set(&mut d, "delta", content.clone());
    js_set(&mut d, "logprobs", Value::Array(vec![]));
    ors_emit(
        state,
        events,
        "response.output_text.delta",
        Value::Object(d),
    )?;

    // `if (!state.msgTextBuf[idx]) state.msgTextBuf[idx] = ""; buf += content`
    let buf = ors_nested_read(state, "msgTextBuf", &key)?;
    if !js_truthy(&buf) {
        ors_nested_write(state, "msgTextBuf", &key, val_of_str(""))?;
    }
    let buf = ors_nested_read(state, "msgTextBuf", &key)?;
    let sum = js_add(&buf, content)?;
    ors_nested_write(state, "msgTextBuf", &key, sum)
}

fn ors_close_message(
    state: &mut Value,
    events: &mut Vec<Value>,
    idx: &Value,
) -> Result<(), String> {
    let key = ors_pkey(idx)?;
    let added = ors_nested_read(state, "msgItemAdded", &key)?;
    let done = ors_nested_read(state, "msgItemDone", &key)?;
    if !js_truthy(&added) || js_truthy(&done) {
        return Ok(());
    }
    ors_nested_write(state, "msgItemDone", &key, Value::Bool(true))?;
    let full_text = ors_nested_read(state, "msgTextBuf", &key)?;
    let full_text = if js_truthy(&full_text) {
        full_text
    } else {
        val_of_str("")
    };
    // output_index: parseInt(idx) — global parseInt (hex-aware), arg→string
    let idx_s = units_str(&js_to_string(idx)?);
    let pidx = js_values::js::number(ors_parse_int(&idx_s));
    let resp_id = ors_state_read(state, "responseId")?;
    let msg_id = format!("msg_{}_{}", units_str(&js_to_string(&resp_id)?), idx_s);

    let mut d1 = Map::new();
    js_set(&mut d1, "type", val_of_str("response.output_text.done"));
    js_set(&mut d1, "item_id", val_of_str(&msg_id));
    js_set(&mut d1, "output_index", pidx.clone());
    js_set(&mut d1, "content_index", js_values::js::number(0.0));
    js_set(&mut d1, "text", full_text.clone());
    js_set(&mut d1, "logprobs", Value::Array(vec![]));
    ors_emit(
        state,
        events,
        "response.output_text.done",
        Value::Object(d1),
    )?;

    let mut part = Map::new();
    js_set(&mut part, "type", val_of_str("output_text"));
    js_set(&mut part, "annotations", Value::Array(vec![]));
    js_set(&mut part, "logprobs", Value::Array(vec![]));
    js_set(&mut part, "text", full_text.clone());
    let mut d2 = Map::new();
    js_set(&mut d2, "type", val_of_str("response.content_part.done"));
    js_set(&mut d2, "item_id", val_of_str(&msg_id));
    js_set(&mut d2, "output_index", pidx.clone());
    js_set(&mut d2, "content_index", js_values::js::number(0.0));
    js_set(&mut d2, "part", Value::Object(part));
    ors_emit(
        state,
        events,
        "response.content_part.done",
        Value::Object(d2),
    )?;

    let mut cpart = Map::new();
    js_set(&mut cpart, "type", val_of_str("output_text"));
    js_set(&mut cpart, "annotations", Value::Array(vec![]));
    js_set(&mut cpart, "logprobs", Value::Array(vec![]));
    js_set(&mut cpart, "text", full_text);
    let mut item = Map::new();
    js_set(&mut item, "id", val_of_str(&msg_id));
    js_set(&mut item, "type", val_of_str("message"));
    js_set(
        &mut item,
        "content",
        Value::Array(vec![Value::Object(cpart)]),
    );
    js_set(&mut item, "role", val_of_str("assistant"));

    let mut d3 = Map::new();
    js_set(&mut d3, "type", val_of_str("response.output_item.done"));
    js_set(&mut d3, "output_index", pidx.clone());
    js_set(&mut d3, "item", Value::Object(item.clone()));
    ors_emit(
        state,
        events,
        "response.output_item.done",
        Value::Object(d3),
    )?;

    ors_record_completed_item(state, &pidx, Value::Object(item))
}

/// `isCustomTool(state, name)` — `!!name && state.customToolNames?.has(name)`.
fn ors_is_custom_tool(state: &Value, name: &Value) -> Result<Value, String> {
    if !js_truthy(name) {
        return Ok(Value::Bool(false));
    }
    let ctn = ors_state_read(state, "customToolNames")?;
    if loose_nullish(&ctn) {
        // `?.` short-circuit → undefined → falsy
        return Ok(Value::Bool(false));
    }
    if ors_is_set(&ctn) {
        return Ok(Value::Bool(ors_set_has(&ctn, name)?));
    }
    // `state.customToolNames?.has is not a function` (V8 keeps `?.`).
    Err("TypeError: state.customToolNames?.has is not a function".to_string())
}

/// `extractCustomToolInput(argumentsText)`.
fn ors_extract_custom_tool_input(args: &Value) -> Result<Value, String> {
    if js_typeof(args) != "string" {
        return Ok(val_of_str(""));
    }
    // JSON.parse(argumentsText) inside try — parse failure → raw text.
    let units = string_units_of(args);
    let text = String::from_utf16_lossy(&units);
    if let Ok(parsed) = js_json_parse(&text) {
        // `parsed && typeof parsed === "object" && typeof parsed.input === "string"`
        if js_truthy(&parsed) && js_typeof(&parsed) == "object" {
            let inp = js_prop_read(&parsed, "input")?;
            if let Some(iv) = inp
                && js_typeof(iv) == "string"
            {
                return Ok(iv.clone());
            }
        }
    }
    Ok(args.clone())
}

fn ors_emit_tool_call(
    state: &mut Value,
    events: &mut Vec<Value>,
    tc: &Value,
) -> Result<(), String> {
    // `const tcIdx = tc.index ?? 0` — `??` guards the RESULT, not the
    // receiver: `tc.index` on null/undefined tc throws.
    let tc_idx_raw = ors_read_or_undef(tc, "index")?;
    let tc_idx = if loose_nullish(&tc_idx_raw) {
        js_values::js::number(0.0)
    } else {
        tc_idx_raw
    };
    let idx_key = ors_pkey(&tc_idx)?;
    // `const newCallId = tc.id`
    let new_call_id = ors_read_or_undef(tc, "id")?;
    // `const funcName = tc.function?.name`
    let func = opt_read(tc, "function")?;
    let func_name = match &func {
        Some(fv) if !loose_nullish(fv) => ors_read_or_undef(fv, "name")?,
        _ => ors_undef(),
    };

    if js_truthy(&func_name) {
        ors_nested_write(state, "funcNames", &idx_key, func_name.clone())?;
    }
    if js_truthy(&new_call_id) {
        ors_nested_write(state, "funcCallIds", &idx_key, new_call_id.clone())?;
    }

    let call_id = ors_nested_read(state, "funcCallIds", &idx_key)?;
    let fn_name = ors_nested_read(state, "funcNames", &idx_key)?;
    let item_added = ors_nested_read(state, "funcItemAdded", &idx_key)?;
    if !js_truthy(&item_added) && js_truthy(&call_id) && js_truthy(&fn_name) {
        ors_nested_write(state, "funcItemAdded", &idx_key, Value::Bool(true))?;
        let custom = ors_is_custom_tool(state, &fn_name)?;
        let is_custom = js_truthy(&custom);
        // id: `${custom ? "ctc" : "fc"}_${callId}`
        let call_id_str = units_str(&js_to_string(&call_id)?);
        let item_id = format!("{}_{}", if is_custom { "ctc" } else { "fc" }, call_id_str);
        let mut item = Map::new();
        js_set(&mut item, "id", val_of_str(&item_id));
        js_set(
            &mut item,
            "type",
            val_of_str(if is_custom {
                "custom_tool_call"
            } else {
                "function_call"
            }),
        );
        if is_custom {
            js_set(&mut item, "input", val_of_str(""));
        } else {
            js_set(&mut item, "arguments", val_of_str(""));
        }
        js_set(&mut item, "call_id", call_id.clone());
        // `name: state.funcNames[tcIdx] || ""`
        let name_v = if js_truthy(&fn_name) {
            fn_name.clone()
        } else {
            val_of_str("")
        };
        js_set(&mut item, "name", name_v);
        let mut d = Map::new();
        js_set(&mut d, "type", val_of_str("response.output_item.added"));
        js_set(&mut d, "output_index", tc_idx.clone());
        js_set(&mut d, "item", Value::Object(item));
        ors_emit(
            state,
            events,
            "response.output_item.added",
            Value::Object(d),
        )?;
    }

    // `if (!state.funcArgsBuf[tcIdx]) state.funcArgsBuf[tcIdx] = ""`
    let buf = ors_nested_read(state, "funcArgsBuf", &idx_key)?;
    if !js_truthy(&buf) {
        ors_nested_write(state, "funcArgsBuf", &idx_key, val_of_str(""))?;
    }

    // `tc.function?.arguments` truthy → maybe emit delta + always append buf
    let func_args = match &func {
        Some(fv) if !loose_nullish(fv) => ors_read_or_undef(fv, "arguments")?,
        _ => ors_undef(),
    };
    if js_truthy(&func_args) {
        // `const refCallId = state.funcCallIds[tcIdx] || newCallId`
        let ref_call_id = {
            let cid = ors_nested_read(state, "funcCallIds", &idx_key)?;
            if js_truthy(&cid) {
                cid
            } else {
                new_call_id.clone()
            }
        };
        let item_added2 = ors_nested_read(state, "funcItemAdded", &idx_key)?;
        let fn_name2 = ors_nested_read(state, "funcNames", &idx_key)?;
        let custom2 = ors_is_custom_tool(state, &fn_name2)?;
        if js_truthy(&item_added2) && js_truthy(&ref_call_id) && !js_truthy(&custom2) {
            let ref_str = units_str(&js_to_string(&ref_call_id)?);
            let mut d = Map::new();
            js_set(
                &mut d,
                "type",
                val_of_str("response.function_call_arguments.delta"),
            );
            js_set(&mut d, "item_id", val_of_str(&format!("fc_{ref_str}")));
            js_set(&mut d, "output_index", tc_idx.clone());
            js_set(&mut d, "delta", func_args.clone());
            ors_emit(
                state,
                events,
                "response.function_call_arguments.delta",
                Value::Object(d),
            )?;
        }
        // `state.funcArgsBuf[tcIdx] += tc.function.arguments`
        let buf = ors_nested_read(state, "funcArgsBuf", &idx_key)?;
        let sum = js_add(&buf, &func_args)?;
        ors_nested_write(state, "funcArgsBuf", &idx_key, sum)?;
    }
    Ok(())
}

fn ors_close_tool_call(
    state: &mut Value,
    events: &mut Vec<Value>,
    idx: &Value,
) -> Result<(), String> {
    let key = ors_pkey(idx)?;
    let call_id = ors_nested_read(state, "funcCallIds", &key)?;
    let item_done = ors_nested_read(state, "funcItemDone", &key)?;
    if !js_truthy(&call_id) || js_truthy(&item_done) {
        return Ok(());
    }
    let args = ors_nested_read(state, "funcArgsBuf", &key)?;
    let args = if js_truthy(&args) {
        args
    } else {
        val_of_str("{}")
    };
    let fn_name = ors_nested_read(state, "funcNames", &key)?;
    let custom = ors_is_custom_tool(state, &fn_name)?;
    let is_custom = js_truthy(&custom);
    // output_index: parseInt(idx) — global parseInt on ToString(idx)
    let idx_s = units_str(&js_to_string(idx)?);
    let pidx = js_values::js::number(ors_parse_int(&idx_s));
    let call_id_str = units_str(&js_to_string(&call_id)?);
    let item_id = format!("{}_{}", if is_custom { "ctc" } else { "fc" }, call_id_str);

    if is_custom {
        let input = ors_extract_custom_tool_input(&args)?;
        let mut d1 = Map::new();
        js_set(
            &mut d1,
            "type",
            val_of_str("response.custom_tool_call_input.delta"),
        );
        js_set(&mut d1, "item_id", val_of_str(&item_id));
        js_set(&mut d1, "output_index", pidx.clone());
        js_set(&mut d1, "delta", input.clone());
        ors_emit(
            state,
            events,
            "response.custom_tool_call_input.delta",
            Value::Object(d1),
        )?;
        let mut d2 = Map::new();
        js_set(
            &mut d2,
            "type",
            val_of_str("response.custom_tool_call_input.done"),
        );
        js_set(&mut d2, "item_id", val_of_str(&item_id));
        js_set(&mut d2, "output_index", pidx.clone());
        js_set(&mut d2, "input", input.clone());
        ors_emit(
            state,
            events,
            "response.custom_tool_call_input.done",
            Value::Object(d2),
        )?;
    } else {
        let mut d = Map::new();
        js_set(
            &mut d,
            "type",
            val_of_str("response.function_call_arguments.done"),
        );
        js_set(&mut d, "item_id", val_of_str(&item_id));
        js_set(&mut d, "output_index", pidx.clone());
        js_set(&mut d, "arguments", args.clone());
        ors_emit(
            state,
            events,
            "response.function_call_arguments.done",
            Value::Object(d),
        )?;
    }

    let mut item = Map::new();
    js_set(&mut item, "id", val_of_str(&item_id));
    js_set(
        &mut item,
        "type",
        val_of_str(if is_custom {
            "custom_tool_call"
        } else {
            "function_call"
        }),
    );
    if is_custom {
        js_set(&mut item, "input", ors_extract_custom_tool_input(&args)?);
    } else {
        js_set(&mut item, "arguments", args);
    }
    js_set(&mut item, "call_id", call_id.clone());
    // `name: state.funcNames[idx] || ""`
    let name_v = if js_truthy(&fn_name) {
        fn_name.clone()
    } else {
        val_of_str("")
    };
    js_set(&mut item, "name", name_v);

    let mut d3 = Map::new();
    js_set(&mut d3, "type", val_of_str("response.output_item.done"));
    js_set(&mut d3, "output_index", pidx.clone());
    js_set(&mut d3, "item", Value::Object(item.clone()));
    ors_emit(
        state,
        events,
        "response.output_item.done",
        Value::Object(d3),
    )?;

    ors_record_completed_item(state, &pidx, Value::Object(item))?;
    ors_nested_write(state, "funcItemDone", &key, Value::Bool(true))?;
    ors_nested_write(state, "funcArgsDone", &key, Value::Bool(true))
}

/// `collectCompletedOutputItems(state)` — Map entries sorted by numeric key.
fn ors_collect_completed_items(state: &Value) -> Result<Value, String> {
    let recorded = ors_state_read(state, "completedOutputItems")?;
    if !ors_is_map(&recorded) {
        return Ok(Value::Array(vec![]));
    }
    let pairs = ors_map_pairs(&recorded)?;
    if pairs.is_empty() {
        return Ok(Value::Array(vec![]));
    }
    // [...entries()].sort((l,r)=>l[0]-r[0]) — stable sort by numeric key.
    let mut keyed: Vec<(f64, Value)> = Vec::new();
    for pair in pairs {
        if let Value::Array(kv) = pair
            && kv.len() == 2
        {
            keyed.push((js_to_number(&kv[0]), kv[1].clone()));
        }
    }
    keyed.sort_by(|a, b| {
        let d = a.0 - b.0;
        if d < 0.0 {
            std::cmp::Ordering::Less
        } else if d > 0.0 {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    Ok(Value::Array(
        keyed.into_iter().map(|(_, item)| item).collect(),
    ))
}

fn ors_send_completed(state: &mut Value, events: &mut Vec<Value>) -> Result<(), String> {
    let sent = ors_state_read(state, "completedSent")?;
    if js_truthy(&sent) {
        return Ok(());
    }
    ors_state_write(state, "completedSent", Value::Bool(true))?;
    let resp_id = ors_state_read(state, "responseId")?;
    let created = ors_state_read(state, "created")?;
    let output = ors_collect_completed_items(state)?;
    let usage = ors_state_read(state, "responsesUsage")?;

    let mut resp = Map::new();
    js_set(&mut resp, "id", resp_id);
    js_set(&mut resp, "object", val_of_str("response"));
    js_set(&mut resp, "created_at", created);
    js_set(&mut resp, "status", val_of_str("completed"));
    js_set(&mut resp, "background", Value::Bool(false));
    js_set(&mut resp, "error", Value::Null);
    js_set(&mut resp, "output", output);
    if js_truthy(&usage) {
        js_set(&mut resp, "usage", usage);
    }
    let mut d = Map::new();
    js_set(&mut d, "type", val_of_str("response.completed"));
    js_set(&mut d, "response", Value::Object(resp));
    ors_emit(state, events, "response.completed", Value::Object(d))
}

fn ors_flush_events(state: &mut Value) -> Result<Value, String> {
    let sent = ors_state_read(state, "completedSent")?;
    if js_truthy(&sent) {
        return Ok(Value::Array(vec![]));
    }
    let mut events: Vec<Value> = Vec::new();
    let keys = ors_for_in_keys(&ors_state_read(state, "msgItemAdded")?)?;
    for k in keys {
        let key_v = val_of_str(&k);
        ors_close_message(state, &mut events, &key_v)?;
    }
    ors_close_reasoning(state, &mut events)?;
    let keys = ors_for_in_keys(&ors_state_read(state, "funcCallIds")?)?;
    for k in keys {
        let key_v = val_of_str(&k);
        ors_close_tool_call(state, &mut events, &key_v)?;
    }
    ors_send_completed(state, &mut events)?;
    Ok(Value::Array(events))
}

// ── string content helpers (`content.includes/replace/split`) ────────────────

/// `content.includes("<think>")` — string substring or Array.prototype
/// includes (SameValueZero); anything else → "content.includes is not a
/// function" (V8 names the local `content`).
fn ors_content_includes(content: &Value, needle: &str) -> Result<bool, String> {
    match js_typeof(content) {
        "string" => {
            let hay = string_units_of(content);
            let ndl = u16s(needle);
            if ndl.is_empty() || ndl.len() > hay.len() {
                return Ok(ndl.is_empty());
            }
            Ok(hay.windows(ndl.len()).any(|w| w == ndl.as_slice()))
        }
        "object" => {
            if let Value::Array(items) = content {
                let nv = val_of_str(needle);
                return Ok(items.iter().any(|x| ors_svz(x, &nv)));
            }
            Err("TypeError: content.includes is not a function".to_string())
        }
        _ => Err("TypeError: content.includes is not a function".to_string()),
    }
}

/// `content.replace("<think>", "")` — first occurrence only; non-strings
/// throw (arrays reached here only when includes matched an element).
fn ors_content_replace_first(content: &Value, pat: &str, rep: &str) -> Result<Value, String> {
    if js_typeof(content) != "string" {
        return Err("TypeError: content.replace is not a function".to_string());
    }
    let hay = string_units_of(content);
    let p = u16s(pat);
    let r = u16s(rep);
    if p.is_empty() {
        // replace with empty pattern inserts at position 0
        let mut out = r.clone();
        out.extend_from_slice(&hay);
        return Ok(val_of(&out));
    }
    if let Some(pos) = hay.windows(p.len()).position(|w| w == p.as_slice()) {
        let mut out = Vec::with_capacity(hay.len() + r.len());
        out.extend_from_slice(&hay[..pos]);
        out.extend_from_slice(&r);
        out.extend_from_slice(&hay[pos + p.len()..]);
        Ok(val_of(&out))
    } else {
        Ok(content.clone())
    }
}

/// `content.split("</think>")` — string split on UTF-16 units.
fn ors_content_split(content: &Value, sep: &str) -> Result<Vec<Value>, String> {
    if js_typeof(content) != "string" {
        return Err("TypeError: content.split is not a function".to_string());
    }
    let hay = string_units_of(content);
    let s = u16s(sep);
    let mut parts: Vec<Vec<u16>> = Vec::new();
    if s.is_empty() {
        // split("") → per-code-unit strings
        for u in &hay {
            parts.push(vec![*u]);
        }
    } else {
        let mut cur: Vec<u16> = Vec::new();
        let mut i = 0;
        while i < hay.len() {
            if i + s.len() <= hay.len() && hay[i..i + s.len()] == s[..] {
                parts.push(std::mem::take(&mut cur));
                i += s.len();
            } else {
                cur.push(hay[i]);
                i += 1;
            }
        }
        parts.push(cur);
    }
    Ok(parts.iter().map(|p| val_of(p)).collect())
}

/// `v === "str"` strict equality.
fn ors_is(v: &Value, s: &str) -> bool {
    js_typeof(v) == "string" && string_units_of(v) == u16s(s)
}

/// `.length` read — arrays/strings give counts; objects read own prop;
/// nullish throws like a normal property read.
fn ors_length(v: &Value) -> Result<Value, String> {
    match js_typeof(v) {
        "undefined" => {
            Err("TypeError: Cannot read properties of undefined (reading 'length')".to_string())
        }
        "object" => {
            if v == &Value::Null {
                return Err(
                    "TypeError: Cannot read properties of null (reading 'length')".to_string(),
                );
            }
            if let Value::Array(a) = v {
                return Ok(js_values::js::number(a.len() as f64));
            }
            if let Value::String(_) = v {
                return Ok(js_values::js::number(string_units_of(v).len() as f64));
            }
            // $map/$set/etc: no own `length` prop → undefined
            if marker(v).is_some() {
                return Ok(ors_undef());
            }
            if let Value::Object(m) = v {
                return Ok(m.get("length").cloned().unwrap_or_else(ors_undef));
            }
            Ok(ors_undef())
        }
        "string" => Ok(js_values::js::number(string_units_of(v).len() as f64)),
        _ => Ok(ors_undef()), // numbers/booleans/bigint: no .length
    }
}

/// JS `Array.prototype.join(sep)` — null/undefined elements become "",
/// everything else ToString; sep itself ToString'd.
fn ors_arr_join(items: &[Value], sep: &str) -> Result<Value, String> {
    let sep_units = u16s(sep);
    let mut out: Vec<u16> = Vec::new();
    for (i, it) in items.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(&sep_units);
        }
        if !loose_nullish(it) {
            out.extend_from_slice(&js_to_string(it)?);
        }
    }
    Ok(val_of(&out))
}

/// `parts.slice(1).join("</think>")` — JS Array.join with ToString coercion.
fn ors_join_parts(parts: &[Value], sep: &str) -> Result<Value, String> {
    let slice = &parts[1.min(parts.len())..];
    ors_arr_join(slice, sep)
}

fn ors_inner_a(chunk: &Value, state: &mut Value) -> Result<Value, String> {
    // `if (!chunk) return flushEvents(state)`
    if !js_truthy(chunk) {
        return ors_flush_events(state);
    }

    // `const responseUsage = toResponsesUsage(chunk.usage)`
    let usage = ors_read_or_undef(chunk, "usage")?;
    let response_usage = ors_to_responses_usage(&usage)?;
    if js_truthy(&response_usage) {
        ors_state_write(state, "responsesUsage", response_usage)?;
    }

    // `if (!chunk.choices?.length)` — `?.` guards choices nullish only.
    let choices = opt_read(chunk, "choices")?;
    let clen = match &choices {
        None => ors_undef(),
        Some(c) if loose_nullish(c) => ors_undef(),
        Some(c) => ors_length(c)?,
    };
    if !js_truthy(&clen) {
        let pending = ors_state_read(state, "completionPending")?;
        let ru = ors_state_read(state, "responsesUsage")?;
        if js_truthy(&pending) && js_truthy(&ru) {
            return ors_flush_events(state);
        }
        return Ok(Value::Array(vec![]));
    }

    let mut events: Vec<Value> = Vec::new();
    // `const choice = chunk.choices[0]` — direct index, choices verified
    // non-empty by the truthy length check.
    let choice = match &choices {
        Some(c) => ors_idx_read(c, "0")?,
        None => ors_undef(), // unreachable: length was truthy
    };
    // `const idx = choice.index || 0`
    let idx = {
        let v = ors_read_or_undef(&choice, "index")?;
        if js_truthy(&v) {
            v
        } else {
            js_values::js::number(0.0)
        }
    };
    // `const delta = choice.delta || {}`
    let delta = {
        let v = ors_read_or_undef(&choice, "delta")?;
        if js_truthy(&v) { v } else { json!({}) }
    };

    // Emit initial events
    let started = ors_state_read(state, "started")?;
    if !js_truthy(&started) {
        ors_state_write(state, "started", Value::Bool(true))?;
        // `state.responseId = chunk.id ? `resp_${chunk.id}` : state.responseId`
        // — unconditional assignment: falsy id re-writes the current value
        // (creating an own `undefined` key when absent).
        let cid = ors_read_or_undef(chunk, "id")?;
        let new_rid = if js_truthy(&cid) {
            let cid_str = units_str(&js_to_string(&cid)?);
            val_of_str(&format!("resp_{cid_str}"))
        } else {
            ors_state_read(state, "responseId")?
        };
        ors_state_write(state, "responseId", new_rid)?;
        let resp_id = ors_state_read(state, "responseId")?;
        let created = ors_state_read(state, "created")?;

        let mut resp1 = Map::new();
        js_set(&mut resp1, "id", resp_id.clone());
        js_set(&mut resp1, "object", val_of_str("response"));
        js_set(&mut resp1, "created_at", created.clone());
        js_set(&mut resp1, "status", val_of_str("in_progress"));
        js_set(&mut resp1, "background", Value::Bool(false));
        js_set(&mut resp1, "error", Value::Null);
        js_set(&mut resp1, "output", Value::Array(vec![]));
        let mut d1 = Map::new();
        js_set(&mut d1, "type", val_of_str("response.created"));
        js_set(&mut d1, "response", Value::Object(resp1));
        ors_emit(state, &mut events, "response.created", Value::Object(d1))?;

        let mut resp2 = Map::new();
        js_set(&mut resp2, "id", resp_id);
        js_set(&mut resp2, "object", val_of_str("response"));
        js_set(&mut resp2, "created_at", created);
        js_set(&mut resp2, "status", val_of_str("in_progress"));
        let mut d2 = Map::new();
        js_set(&mut d2, "type", val_of_str("response.in_progress"));
        js_set(&mut d2, "response", Value::Object(resp2));
        ors_emit(
            state,
            &mut events,
            "response.in_progress",
            Value::Object(d2),
        )?;
    }

    // Handle reasoning across vendor shapes
    let reasoning_text = crate::shared::concerns_engine::extract_reasoning_text(delta.clone())?;
    if js_truthy(&reasoning_text) {
        ors_start_reasoning(state, &mut events, &idx)?;
        ors_emit_reasoning_delta(state, &mut events, &reasoning_text)?;
    }

    // Handle text content
    let dcontent = ors_read_or_undef(&delta, "content")?;
    if js_truthy(&dcontent) {
        let mut content = dcontent;

        if ors_content_includes(&content, "<think>")? {
            ors_state_write(state, "inThinking", Value::Bool(true))?;
            content = ors_content_replace_first(&content, "<think>", "")?;
            ors_start_reasoning(state, &mut events, &idx)?;
        }

        if ors_content_includes(&content, "</think>")? {
            let parts = ors_content_split(&content, "</think>")?;
            let think_part = parts.first().cloned().unwrap_or_else(ors_undef);
            let text_part = ors_join_parts(&parts, "</think>")?;
            if js_truthy(&think_part) {
                ors_emit_reasoning_delta(state, &mut events, &think_part)?;
            }
            ors_close_reasoning(state, &mut events)?;
            ors_state_write(state, "inThinking", Value::Bool(false))?;
            content = text_part;
        }

        let in_thinking = ors_state_read(state, "inThinking")?;
        if js_truthy(&in_thinking) && js_truthy(&content) {
            ors_emit_reasoning_delta(state, &mut events, &content)?;
            return Ok(Value::Array(events));
        }

        if js_truthy(&content) {
            ors_close_reasoning(state, &mut events)?;
            ors_emit_text_content(state, &mut events, &idx, &content)?;
        }
    }

    // Handle tool_calls (empty array is truthy; require a real call)
    let tcs = ors_read_or_undef(&delta, "tool_calls")?;
    if js_truthy(&tcs) {
        let tl = ors_length(&tcs)?;
        if js_truthy(&tl) {
            ors_close_reasoning(state, &mut events)?;
            ors_close_message(state, &mut events, &idx)?;
            // `for (const tc of delta.tool_calls)` — array/string iterate,
            // other iterables throw "delta.tool_calls is not iterable".
            let items = for_of_items(&tcs)?;
            for tc in &items {
                ors_emit_tool_call(state, &mut events, tc)?;
            }
        }
    }

    // Handle finish_reason
    let fr = ors_read_or_undef(&choice, "finish_reason")?;
    if js_truthy(&fr) {
        let keys = ors_for_in_keys(&ors_state_read(state, "msgItemAdded")?)?;
        for k in keys {
            let key_v = val_of_str(&k);
            ors_close_message(state, &mut events, &key_v)?;
        }
        ors_close_reasoning(state, &mut events)?;
        let keys = ors_for_in_keys(&ors_state_read(state, "funcCallIds")?)?;
        for k in keys {
            let key_v = val_of_str(&k);
            ors_close_tool_call(state, &mut events, &key_v)?;
        }
        let target = ors_state_read(state, "targetFormat")?;
        let flush_reaches = ors_is(&target, "openai");
        let ru = ors_state_read(state, "responsesUsage")?;
        if js_truthy(&ru) || !flush_reaches {
            ors_send_completed(state, &mut events)?;
        } else {
            ors_state_write(state, "completionPending", Value::Bool(true))?;
        }
    }

    Ok(Value::Array(events))
}
// ── direction B: openaiResponsesToOpenAIResponse ─────────────────────────────

/// `computeFinishReason(state)` — `state.toolCallIndex > 0 ||
/// state.currentToolCallId ? "tool_calls" : "stop"`.
fn ors_compute_finish_reason(state: &Value) -> Result<Value, String> {
    let tci = ors_state_read(state, "toolCallIndex")?;
    let ctci = ors_state_read(state, "currentToolCallId")?;
    // `state.toolCallIndex > 0` — Abstract Relational Compare vs number 0.
    let gt = js_to_number(&tci) > 0.0;
    if gt || js_truthy(&ctci) {
        Ok(val_of_str("tool_calls"))
    } else {
        Ok(val_of_str("stop"))
    }
}

/// Mid-stream header: `id: state.chatId`, `created: state.created` RAW
/// (undefined stays undefined — JSON.stringify drops the key), and
/// `model: state.model || "unknown"`.
fn ors_chunk_header_mid(state: &Value) -> Result<(Value, Value, Value), String> {
    let id = ors_state_read(state, "chatId")?;
    let created = ors_state_read(state, "created")?;
    let model = ors_state_read(state, "model")?;
    let model = if js_truthy(&model) {
        model
    } else {
        val_of_str("unknown")
    };
    Ok((id, created, model))
}

/// Flush/error header: `state.chatId || `chatcmpl-${now}``,
/// `state.created || floor(now/1000)`, `state.model || "unknown"`.
fn ors_chunk_header(state: &Value, now: &Value) -> Result<(Value, Value, Value), String> {
    let chat_id = ors_state_read(state, "chatId")?;
    let id = if js_truthy(&chat_id) {
        chat_id
    } else {
        val_of_str(&format!("chatcmpl-{}", now_string(now)?))
    };
    let created = ors_state_read(state, "created")?;
    let created = if js_truthy(&created) {
        created
    } else {
        created_seconds(now)
    };
    let model = ors_state_read(state, "model")?;
    let model = if js_truthy(&model) {
        model
    } else {
        val_of_str("unknown")
    };
    Ok((id, created, model))
}

/// `Math.max(0, (state.toolCallIndex || 1) - 1)`.
fn ors_tool_call_idx_fallback(state: &Value) -> Result<Value, String> {
    let tci = ors_state_read(state, "toolCallIndex")?;
    let base = if js_truthy(&tci) {
        tci
    } else {
        js_values::js::number(1.0)
    };
    let d = js_to_number(&base) - 1.0;
    // Math.max(0, d) — NaN propagates (JS Math.max returns NaN if any arg NaN).
    let m = if d.is_nan() { f64::NAN } else { d.max(0.0) };
    Ok(js_values::js::number(m))
}

fn ors_inner_b(chunk: &Value, state: &mut Value, now: &Value) -> Result<Value, String> {
    // `if (!chunk)` — flush path
    if !js_truthy(chunk) {
        let fr_sent = ors_state_read(state, "finishReasonSent")?;
        let started = ors_state_read(state, "started")?;
        if js_truthy(&fr_sent) || !js_truthy(&started) {
            return Ok(Value::Null);
        }
        let finish_reason = ors_compute_finish_reason(state)?;
        ors_state_write(state, "finishReasonSent", Value::Bool(true))?;
        ors_state_write(state, "finishReason", finish_reason.clone())?;
        let (id, created, model) = ors_chunk_header(state, now)?;
        let mut final_chunk = build_chunk(&id, &created, &model, json!({}), finish_reason);
        let usage = ors_state_read(state, "usage")?;
        if js_truthy(&usage) && js_typeof(&usage) == "object" {
            index_write(&mut final_chunk, "usage", usage)?;
        }
        return Ok(final_chunk);
    }

    // `const eventType = chunk.type || chunk.event`
    let event_type = {
        let t = ors_read_or_undef(chunk, "type")?;
        if js_truthy(&t) {
            t
        } else {
            ors_read_or_undef(chunk, "event")?
        }
    };
    // `const data = chunk.data || chunk`
    let data = {
        let d = ors_read_or_undef(chunk, "data")?;
        if js_truthy(&d) { d } else { chunk.clone() }
    };

    // Initialize state
    let started = ors_state_read(state, "started")?;
    if !js_truthy(&started) {
        ors_state_write(state, "started", Value::Bool(true))?;
        let cid = format!("chatcmpl-{}", now_string(now)?);
        ors_state_write(state, "chatId", val_of_str(&cid))?;
        ors_state_write(state, "created", created_seconds(now))?;
        ors_state_write(state, "toolCallIndex", js_values::js::number(0.0))?;
        ors_state_write(state, "currentToolCallId", Value::Null)?;
        ors_ensure_col(state, "respToolChatIndex", false)?;
        ors_ensure_col(state, "respToolArgsEmitted", true)?;
    }

    let et = if js_typeof(&event_type) == "string" {
        units_str(&string_units_of(&event_type))
    } else {
        String::new()
    };

    // Text content delta
    if et == "response.output_text.delta" {
        let delta = ors_read_or_undef(&data, "delta")?;
        let delta = if js_truthy(&delta) {
            delta
        } else {
            val_of_str("")
        };
        if !js_truthy(&delta) {
            return Ok(Value::Null);
        }
        let (id, created, model) = ors_chunk_header_mid(state)?;
        let mut d = Map::new();
        js_set(&mut d, "content", delta);
        return Ok(build_chunk(
            &id,
            &created,
            &model,
            Value::Object(d),
            Value::Null,
        ));
    }

    // Text content done (ignore)
    if et == "response.output_text.done" {
        return Ok(Value::Null);
    }

    // Function call started
    if et == "response.output_item.added" {
        // `data.item?.type === function_call || "custom_tool_call"`
        let item = opt_read(&data, "item")?;
        let itype = match &item {
            Some(iv) if !loose_nullish(iv) => ors_read_or_undef(iv, "type")?,
            _ => ors_undef(),
        };
        if ors_is(&itype, "function_call") || ors_is(&itype, "custom_tool_call") {
            let item_v = item.unwrap();
            // `state.currentToolCallId = item.call_id || `call_${now}``
            let call_id = ors_read_or_undef(&item_v, "call_id")?;
            let cid = if js_truthy(&call_id) {
                call_id
            } else {
                val_of_str(&format!("call_{}", now_string(now)?))
            };
            ors_state_write(state, "currentToolCallId", cid.clone())?;
            ors_ensure_col(state, "respToolChatIndex", false)?;
            // `const key = item.id || data.item_id || state.currentToolCallId`
            let key = {
                let iid = ors_read_or_undef(&item_v, "id")?;
                if js_truthy(&iid) {
                    iid
                } else {
                    let did = ors_read_or_undef(&data, "item_id")?;
                    if js_truthy(&did) { did } else { cid.clone() }
                }
            };
            // `state.respToolChatIndex.has(key)` / `.get(key)` / `.set(key, idx)`
            let coll = ors_state_read(state, "respToolChatIndex")?;
            if !ors_is_map(&coll) {
                return Err("TypeError: state.respToolChatIndex.has is not a function".to_string());
            }
            // `state.respToolChatIndex.has(key)` then `.get(key)` — a stored
            // undefined still counts as present (has-branch yields undefined).
            let idx = if ors_map_has(&coll, &key)? {
                ors_map_get(&coll, &key)?.unwrap_or_else(ors_undef)
            } else {
                // `idx = state.toolCallIndex++` — postfix: idx gets the
                // ToNumber'd OLD value; state gets old+1.
                let tci = ors_state_read(state, "toolCallIndex")?;
                let old = js_to_number(&tci);
                ors_state_write(state, "toolCallIndex", js_values::js::number(old + 1.0))?;
                let idx_val = js_values::js::number(old);
                let mut coll = coll;
                ors_map_set(&mut coll, key.clone(), idx_val.clone())?;
                ors_state_write(state, "respToolChatIndex", coll)?;
                idx_val
            };
            let iname = ors_read_or_undef(&item_v, "name")?;
            let name = if js_truthy(&iname) {
                iname
            } else {
                val_of_str("")
            };
            let mut tc = Map::new();
            js_set(&mut tc, "index", idx);
            js_set(&mut tc, "id", cid);
            js_set(&mut tc, "type", val_of_str("function"));
            let mut f = Map::new();
            js_set(&mut f, "name", name);
            js_set(&mut f, "arguments", val_of_str(""));
            js_set(&mut tc, "function", Value::Object(f));
            let mut d = Map::new();
            js_set(&mut d, "tool_calls", Value::Array(vec![Value::Object(tc)]));
            let (id, created, model) = ors_chunk_header_mid(state)?;
            return Ok(build_chunk(
                &id,
                &created,
                &model,
                Value::Object(d),
                Value::Null,
            ));
        }
    }

    // Function call arguments delta
    if et == "response.function_call_arguments.delta"
        || et == "response.custom_tool_call_input.delta"
    {
        let args_delta = ors_read_or_undef(&data, "delta")?;
        let args_delta = if js_truthy(&args_delta) {
            args_delta
        } else {
            val_of_str("")
        };
        if !js_truthy(&args_delta) {
            return Ok(Value::Null);
        }
        // `const known = data.item_id ? state.respToolChatIndex?.get(data.item_id) : undefined`
        let idx = {
            let iid = ors_read_or_undef(&data, "item_id")?;
            if js_truthy(&iid) {
                let coll = ors_state_read(state, "respToolChatIndex")?;
                if loose_nullish(&coll) {
                    ors_undef()
                } else if ors_is_map(&coll) {
                    ors_map_get(&coll, &iid)?.unwrap_or_else(ors_undef)
                } else {
                    return Err(
                        "TypeError: state.respToolChatIndex?.get is not a function".to_string()
                    );
                }
            } else {
                ors_undef()
            }
        };
        let idx = if !js_values::js::is_undefined(&idx) {
            idx
        } else {
            ors_tool_call_idx_fallback(state)?
        };
        ors_ensure_col(state, "respToolArgsEmitted", true)?;
        {
            let mut coll = ors_state_read(state, "respToolArgsEmitted")?;
            if !ors_is_set(&coll) {
                return Err(
                    "TypeError: state.respToolArgsEmitted.add is not a function".to_string()
                );
            }
            ors_set_add(&mut coll, idx.clone())?;
            ors_state_write(state, "respToolArgsEmitted", coll)?;
        }
        let mut tc = Map::new();
        js_set(&mut tc, "index", idx);
        let mut f = Map::new();
        js_set(&mut f, "arguments", args_delta);
        js_set(&mut tc, "function", Value::Object(f));
        let mut d = Map::new();
        js_set(&mut d, "tool_calls", Value::Array(vec![Value::Object(tc)]));
        let (id, created, model) = ors_chunk_header_mid(state)?;
        return Ok(build_chunk(
            &id,
            &created,
            &model,
            Value::Object(d),
            Value::Null,
        ));
    }

    // Function call done
    if et == "response.output_item.done" {
        let item = opt_read(&data, "item")?;
        let itype = match &item {
            Some(iv) if !loose_nullish(iv) => ors_read_or_undef(iv, "type")?,
            _ => ors_undef(),
        };
        if ors_is(&itype, "function_call") || ors_is(&itype, "custom_tool_call") {
            let item_v = item.unwrap();
            // `const key = data.item?.id || data.item_id`
            let key = {
                let iid = ors_read_or_undef(&item_v, "id")?;
                if js_truthy(&iid) {
                    iid
                } else {
                    ors_read_or_undef(&data, "item_id")?
                }
            };
            // `const idx = (key && state.respToolChatIndex?.get(key)) ?? Math.max(...)`
            let idx = {
                let known = if js_truthy(&key) {
                    let coll = ors_state_read(state, "respToolChatIndex")?;
                    if loose_nullish(&coll) {
                        ors_undef()
                    } else if ors_is_map(&coll) {
                        ors_map_get(&coll, &key)?.unwrap_or_else(ors_undef)
                    } else {
                        return Err(
                            "TypeError: state.respToolChatIndex?.get is not a function".to_string()
                        );
                    }
                } else {
                    ors_undef()
                };
                if js_values::js::is_undefined(&known) || known == Value::Null {
                    ors_tool_call_idx_fallback(state)?
                } else {
                    known
                }
            };
            // `const fullArgs = data.item?.arguments`
            let full_args = ors_read_or_undef(&item_v, "arguments")?;
            if js_typeof(&full_args) == "string" && js_truthy(&full_args) {
                ors_ensure_col(state, "respToolArgsEmitted", true)?;
                let coll = ors_state_read(state, "respToolArgsEmitted")?;
                if !ors_is_set(&coll) {
                    return Err(
                        "TypeError: state.respToolArgsEmitted.has is not a function".to_string()
                    );
                }
                if !ors_set_has(&coll, &idx)? {
                    let mut coll = coll;
                    ors_set_add(&mut coll, idx.clone())?;
                    ors_state_write(state, "respToolArgsEmitted", coll)?;
                    let mut tc = Map::new();
                    js_set(&mut tc, "index", idx);
                    let mut f = Map::new();
                    js_set(&mut f, "arguments", full_args);
                    js_set(&mut tc, "function", Value::Object(f));
                    let mut d = Map::new();
                    js_set(&mut d, "tool_calls", Value::Array(vec![Value::Object(tc)]));
                    let (id, created, model) = ors_chunk_header_mid(state)?;
                    return Ok(build_chunk(
                        &id,
                        &created,
                        &model,
                        Value::Object(d),
                        Value::Null,
                    ));
                }
            }
            return Ok(Value::Null);
        }
    }

    // Response completed
    if et == "response.completed" || et == "response.done" {
        // `const responseUsage = data.response?.usage`
        let resp_usage = ors_opt_chain2(&data, "response", "usage")?;
        if js_truthy(&resp_usage) && js_typeof(&resp_usage) == "object" {
            let input_tokens = {
                let a = ors_read_or_undef(&resp_usage, "input_tokens")?;
                if js_truthy(&a) {
                    a
                } else {
                    ors_read_or_undef(&resp_usage, "prompt_tokens")?
                }
            };
            let input_tokens = if js_truthy(&input_tokens) {
                input_tokens
            } else {
                js_values::js::number(0.0)
            };
            let output_tokens = {
                let a = ors_read_or_undef(&resp_usage, "output_tokens")?;
                if js_truthy(&a) {
                    a
                } else {
                    ors_read_or_undef(&resp_usage, "completion_tokens")?
                }
            };
            let output_tokens = if js_truthy(&output_tokens) {
                output_tokens
            } else {
                js_values::js::number(0.0)
            };
            let cache_read = {
                let a = ors_opt_chain(&resp_usage, "input_tokens_details", "cached_tokens")?;
                if js_truthy(&a) {
                    a
                } else {
                    let b = ors_read_or_undef(&resp_usage, "cache_read_input_tokens")?;
                    if js_truthy(&b) {
                        b
                    } else {
                        js_values::js::number(0.0)
                    }
                }
            };
            let total = js_add(&input_tokens, &output_tokens)?;
            let usage_obj = crate::shared::concerns_engine::build_usage(json!({
                "promptTokens": input_tokens,
                "completionTokens": output_tokens,
                "totalTokens": total,
                "cachedTokens": cache_read,
            }))?;
            ors_state_write(state, "usage", usage_obj)?;
        }

        let fr_sent = ors_state_read(state, "finishReasonSent")?;
        if !js_truthy(&fr_sent) {
            let finish_reason = ors_compute_finish_reason(state)?;
            ors_state_write(state, "finishReasonSent", Value::Bool(true))?;
            ors_state_write(state, "finishReason", finish_reason.clone())?;
            // response.completed uses the raw mid-stream header (no || fallbacks)
            let (id, created, model) = ors_chunk_header_mid(state)?;
            let mut final_chunk = build_chunk(&id, &created, &model, json!({}), finish_reason);
            let usage = ors_state_read(state, "usage")?;
            if js_truthy(&usage) && js_typeof(&usage) == "object" {
                index_write(&mut final_chunk, "usage", usage)?;
            }
            return Ok(final_chunk);
        }
        return Ok(Value::Null);
    }

    // Error events
    if et == "error" || et == "response.failed" {
        let fr_sent = ors_state_read(state, "finishReasonSent")?;
        if js_truthy(&fr_sent) {
            return Ok(Value::Null);
        }
        // `const error = data.error || data.response?.error`
        let error = {
            let e = ors_read_or_undef(&data, "error")?;
            if js_truthy(&e) {
                e
            } else {
                ors_opt_chain2(&data, "response", "error")?
            }
        };
        if js_truthy(&error) {
            ors_state_write(state, "error", error.clone())?;
            ors_state_write(state, "finishReasonSent", Value::Bool(true))?;
            // `[Error] ${error.message || JSON.stringify(error)}`
            let msg = {
                let m = ors_read_or_undef(&error, "message")?;
                if js_truthy(&m) {
                    m
                } else {
                    match js_json_stringify(&error)? {
                        Some(u) => val_of(&u),
                        None => ors_undef(), // JSON.stringify → undefined
                    }
                }
            };
            let msg_str = units_str(&js_to_string(&msg)?);
            let content = val_of_str(&format!("[Error] {msg_str}"));
            // `state.chatId || chatcmpl-${now}` header (error path uses
            // `||` fallbacks, not the ?? variants — same helper).
            let (id, created, model) = ors_chunk_header(state, now)?;
            let mut d = Map::new();
            js_set(&mut d, "content", content);
            return Ok(build_chunk(
                &id,
                &created,
                &model,
                Value::Object(d),
                val_of_str("stop"),
            ));
        }
        return Ok(Value::Null);
    }

    // Reasoning summary delta
    if et == "response.reasoning_summary_text.delta" {
        let delta = ors_read_or_undef(&data, "delta")?;
        let delta = if js_truthy(&delta) {
            delta
        } else {
            val_of_str("")
        };
        if !js_truthy(&delta) {
            return Ok(Value::Null);
        }
        let rd = crate::shared::concerns_engine::reasoning_delta(delta, None)?;
        let (id, created, model) = ors_chunk_header_mid(state)?;
        return Ok(build_chunk(&id, &created, &model, rd, Value::Null));
    }

    // Ignore other events
    Ok(Value::Null)
}

/// `data.response?.usage`-style two-level optional read: `a.b?.c` where the
/// middle may be nullish → undefined; else read c (undefined on primitives).
fn ors_opt_chain2(v: &Value, mid: &str, leaf: &str) -> Result<Value, String> {
    let m = opt_read(v, mid)?;
    match m {
        None => Ok(ors_undef()),
        Some(mv) => ors_opt_chain_value(&mv, leaf),
    }
}

fn ors_opt_chain_value(mv: &Value, leaf: &str) -> Result<Value, String> {
    if loose_nullish(mv) {
        return Ok(ors_undef());
    }
    Ok(js_prop_read(mv, leaf)?.cloned().unwrap_or_else(ors_undef))
}

// ── public ports ─────────────────────────────────────────────────────────────

/// `openaiToOpenAIResponsesResponse(chunk, state)` → `{response, state}`.
pub fn openai_to_open_ai_responses_response_value(
    chunk: Value,
    state: Value,
) -> Result<Value, String> {
    let was_array = matches!(state, Value::Array(_));
    let mut st = if was_array {
        array_state_to_object(state)
    } else {
        state
    };
    let response = ors_inner_a(&chunk, &mut st)?;
    let st_out = if was_array {
        object_state_to_array(std::mem::take(&mut st))
    } else {
        st
    };
    Ok(json!({ "response": response, "state": st_out }))
}

/// `openaiResponsesToOpenAIResponse(chunk, state, entropy)` → `{response, state}`.
pub fn openai_responses_to_open_ai_response_value(
    chunk: Value,
    state: Value,
    entropy: Value,
) -> Result<Value, String> {
    // `entropy?.now` — optional-chained: nullish entropy yields undefined now.
    let now = if loose_nullish(&entropy) {
        ors_undef()
    } else {
        js_prop_read(&entropy, "now")?
            .cloned()
            .unwrap_or_else(ors_undef)
    };
    let was_array = matches!(state, Value::Array(_));
    let mut st = if was_array {
        array_state_to_object(state)
    } else {
        state
    };
    let response = ors_inner_b(&chunk, &mut st, &now)?;
    let st_out = if was_array {
        object_state_to_array(std::mem::take(&mut st))
    } else {
        st
    };
    Ok(json!({ "response": response, "state": st_out }))
}

/// Typed wrapper over the `openai_to_open_ai_responses_response_value` engine (former micro-crate lib API).
pub fn openai_to_open_ai_responses_response(chunk: &Value, state: &Value) -> Result<Value, String> {
    openai_to_open_ai_responses_response_value(chunk.clone(), state.clone())
}

/// Typed wrapper over the `openai_responses_to_open_ai_response_value` engine (former micro-crate lib API).
pub fn openai_responses_to_open_ai_response(
    chunk: &Value,
    state: &Value,
    entropy: &Value,
) -> Result<Value, String> {
    openai_responses_to_open_ai_response_value(chunk.clone(), state.clone(), entropy.clone())
}
