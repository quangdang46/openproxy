#![forbid(unsafe_code)]

//! Claude → Kiro request translation. `translator-concerns` calls rewired to `crate::shared::concerns_engine`; session-manager / kiro-session-replay stay path deps.

#![allow(dead_code)] // shared JS-semantics toolkit: not every helper is used by every unit

use serde_json::{Map, Value, json};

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
// ── claude-to-kiro request domain ──────────────────────────────────────────
// request/claude-to-kiro.js — claudeToKiroRequest(model, body, stream,
// credentials, entropy). `entropy.now` (ms epoch) replaces the single
// `new Date().toISOString()`; `stream` is unused by the source.

use std::sync::LazyLock;

use regex::Regex;

const CKK_AGENTIC_SUFFIX: &str = "-agentic";
const CKK_THINKING_SUFFIX: &str = "-thinking";
const CKK_THINKING_BUDGET_DEFAULT: f64 = 16000.0;
const CKK_DEFAULT_IMAGE_MIME: &str = "image/png";
const CKK_PROFILE_ARN_BUILDER: &str =
    "arn:aws:codewhisperer:us-east-1:638616132270:profile/AAAACCCCXXXX";
const CKK_PROFILE_ARN_SOCIAL: &str =
    "arn:aws:codewhisperer:us-east-1:699475941385:profile/EHGA3GRVQMUK";

const CKK_AGENTIC_SYSTEM_PROMPT: &str = "\
# CRITICAL: CHUNKED WRITE PROTOCOL (MANDATORY)\n\
\n\
You MUST follow these rules for ALL file operations. Violation causes server timeouts and task failure.\n\
\n\
## ABSOLUTE LIMITS\n\
- **MAXIMUM 350 LINES** per single write/edit operation - NO EXCEPTIONS\n\
- **RECOMMENDED 300 LINES** or less for optimal performance\n\
- **NEVER** write entire files in one operation if >300 lines\n\
\n\
## MANDATORY CHUNKED WRITE STRATEGY\n\
\n\
### For NEW FILES (>300 lines total):\n\
1. FIRST: Write initial chunk (first 250-300 lines) using write_to_file/fsWrite\n\
2. THEN: Append remaining content in 250-300 line chunks using file append operations\n\
3. REPEAT: Continue appending until complete\n\
\n\
### For EDITING EXISTING FILES:\n\
1. Use surgical edits (apply_diff/targeted edits) - change ONLY what's needed\n\
2. NEVER rewrite entire files - use incremental modifications\n\
3. Split large refactors into multiple small, focused edits\n\
\n\
### For LARGE CODE GENERATION:\n\
1. Generate in logical sections (imports, types, functions separately)\n\
2. Write each section as a separate operation\n\
3. Use append operations for subsequent sections\n\
\n\
## EXAMPLES OF CORRECT BEHAVIOR\n\
\n\
CORRECT: Writing a 600-line file\n\
- Operation 1: Write lines 1-300 (initial file creation)\n\
- Operation 2: Append lines 301-600\n\
\n\
CORRECT: Editing multiple functions\n\
- Operation 1: Edit function A\n\
- Operation 2: Edit function B\n\
- Operation 3: Edit function C\n\
\n\
WRONG: Writing 500 lines in single operation -> TIMEOUT\n\
WRONG: Rewriting entire file to change 5 lines -> TIMEOUT\n\
WRONG: Generating massive code blocks without chunking -> TIMEOUT\n\
\n\
## WHY THIS MATTERS\n\
- Server has 2-3 minute timeout for operations\n\
- Large writes exceed timeout and FAIL completely\n\
- Chunked writes are FASTER and more RELIABLE\n\
- Failed writes waste time and require retry\n\
\n\
REMEMBER: When in doubt, write LESS per operation. Multiple small operations > one large operation.";

static CKK_RE_CLAUDE_VERSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[/.])claude(?:[/.][a-z]+)*[/.]([0-9]+)(?:[/.]([0-9]+))?(?:[/.]|$)").unwrap()
});
static CKK_RE_GPT56: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[/.])gpt[/.]5[/.]6(?:[/.]|$)").unwrap());

// ── small JS-semantics helpers ──────────────────────────────────────────────

/// `v[key]` -> owned value; absent -> undefined marker; nullish receiver throws.
fn ck_read(v: &Value, key: &str) -> Result<Value, String> {
    Ok(js_prop_read(v, key)?
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

/// `v?.key` -> Option (nullish receiver -> None, no throw).
fn ck_opt<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    opt_chain_read(v, key)
}

/// Strict `===` against a string literal (covers $utf16 markers).
fn ck_is(v: &Value, s: &str) -> bool {
    js_typeof(v) == "string" && string_units_of(v) == u16s(s)
}

fn ck_is_opt(v: Option<&Value>, s: &str) -> bool {
    v.is_some_and(|x| ck_is(x, s))
}

/// JS strict equality `===` over the wire domain. Objects/arrays compare by
/// identity — unrepresentable over the wire, so always unequal (matches JSON
/// round-trips, which can never share references).
fn ck_strict_eq(a: &Value, b: &Value) -> bool {
    let ta = js_typeof(a);
    let tb = js_typeof(b);
    if ta != tb {
        return false;
    }
    match ta {
        "undefined" => true,
        "object" => {
            if a == &Value::Null || b == &Value::Null {
                return a == b;
            }
            false // identity — never equal across the wire
        }
        "string" => string_units_of(a) == string_units_of(b),
        "number" => match (js_values::js::as_number(a), js_values::js::as_number(b)) {
            (Some(x), Some(y)) => x == y, // NaN !== NaN falls out of ==
            _ => false,
        },
        "boolean" => a == b,
        "bigint" => mark(a, "$bigint") == mark(b, "$bigint"),
        _ => false,
    }
}

/// `a || b` — JS truthiness pick.
fn ck_or(a: Value, b: Value) -> Value {
    if js_truthy(&a) { a } else { b }
}

/// String units of a JS string value ($utf16-aware).
fn ck_units(v: &Value) -> Option<Vec<u16>> {
    if js_typeof(v) == "string" {
        Some(string_units_of(v))
    } else {
        None
    }
}

/// JS `String.prototype.toLowerCase` over UTF-16 units (lossy for lone
/// surrogates — they cannot be produced by Rust strings anyway).
fn ck_lower_units(u: &[u16]) -> Vec<u16> {
    let s = String::from_utf16_lossy(u);
    s.to_lowercase().encode_utf16().collect()
}

/// ASCII substring search on UTF-16 units.
fn ck_units_contains(hay: &[u16], needle: &str) -> bool {
    let n = u16s(needle);
    if n.is_empty() {
        return true;
    }
    hay.windows(n.len()).any(|w| w == n.as_slice())
}

fn ck_units_ends(hay: &[u16], suffix: &str) -> bool {
    let s = u16s(suffix);
    hay.len() >= s.len() && hay[hay.len() - s.len()..] == s[..]
}

/// JS `Array.prototype.join(sep)` over arbitrary values: nullish elements ->
/// "", everything else -> ToString (js_to_string).
fn ck_array_join(parts: &[Value], sep: &str) -> Result<Vec<u16>, String> {
    let sep_units = u16s(sep);
    let mut out: Vec<u16> = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.extend(sep_units.iter().copied());
        }
        if loose_nullish(p) {
            continue;
        }
        out.extend(js_to_string(p)?);
    }
    Ok(out)
}

/// JS `String.prototype.trim` — WhiteSpace + LineTerminator code units.
fn ck_trim_units(u: &[u16]) -> Vec<u16> {
    const JS_WS: &[u16] = &[
        0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x20, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
        0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000,
        0xfeff,
    ];
    let is_ws = |c: u16| JS_WS.contains(&c);
    let mut s = 0usize;
    let mut e = u.len();
    while s < e && is_ws(u[s]) {
        s += 1;
    }
    while e > s && is_ws(u[e - 1]) {
        e -= 1;
    }
    u[s..e].to_vec()
}

fn ck_obj(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

/// `delete obj[key]` on a plain object value (no-op for absent/non-object).
fn ck_delete(v: &mut Value, key: &str) {
    if let Value::Object(m) = v {
        m.remove(key);
    }
}

/// `obj[key] = val` for the plain-object receivers this unit builds.
fn ck_set(v: &mut Value, key: &str, val: Value) -> Result<(), String> {
    index_write(v, key, val)
}

/// `{...v}` object spread over the wire domain.
fn ck_spread_obj(v: &Value) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    match js_typeof(v) {
        "object" => {
            if v == &Value::Null {
                return Ok(out);
            }
            match marker(v) {
                Some(("$map", _)) | Some(("$set", _)) | Some(("$date", _)) => return Ok(out),
                Some(("$bytes", b)) | Some(("$buffer", b)) => {
                    // Typed-array spread -> integer-indexed props.
                    if let Some(arr) = b.as_array() {
                        for (i, item) in arr.iter().enumerate() {
                            out.insert(i.to_string(), item.clone());
                        }
                    }
                    return Ok(out);
                }
                Some(("$num", _)) | Some(("$bigint", _)) => return Ok(out),
                _ => {}
            }
            match v {
                Value::Object(m) => {
                    for (k, val) in m {
                        out.insert(k.clone(), val.clone());
                    }
                }
                Value::Array(a) => {
                    for (i, item) in a.iter().enumerate() {
                        out.insert(i.to_string(), item.clone());
                    }
                }
                _ => {}
            }
        }
        "string" => {
            // {..."ab"} -> {"0":"a","1":"b"} — per UTF-16 code unit.
            for (i, u) in string_units_of(v).iter().enumerate() {
                out.insert(i.to_string(), val_of(&[*u]));
            }
        }
        _ => {}
    }
    Ok(out)
}

/// `x.length` numeric read for `> 0` comparisons: arrays/strings/typed arrays
/// have lengths; plain objects -> undefined -> comparison false.
fn ck_length_num(v: &Value) -> f64 {
    match js_typeof(v) {
        "object" => {
            if v == &Value::Null {
                return f64::NAN;
            }
            if let Value::Array(a) = v {
                return a.len() as f64;
            }
            if let Some((tag, _)) = marker(v)
                && (tag == "$bytes" || tag == "$buffer")
                && let Some(b) = mark(v, tag).and_then(|x| x.as_array())
            {
                return b.len() as f64;
            }
            f64::NAN
        }
        "string" => string_units_of(v).len() as f64,
        _ => f64::NAN,
    }
}

/// `a?.b?.length > 0` style: read prop then `.length`, compare > 0.
fn ck_prop_length_gt0(v: &Value, key: &str) -> Result<bool, String> {
    let inner = opt_chain_read(v, key)?;
    let n = inner.map(ck_length_num).unwrap_or(f64::NAN);
    Ok(n > 0.0 && !n.is_nan())
}

/// `mediaType.split("/")[1] || mediaType` — string split on '/', take index 1.
fn ck_media_format(media: &Value) -> Result<Value, String> {
    if js_typeof(media) != "string" {
        return Err("TypeError: mediaType.split is not a function".to_string());
    }
    let units = string_units_of(media);
    let mut parts: Vec<Vec<u16>> = vec![Vec::new()];
    for u in units {
        if u == b'/' as u16 {
            parts.push(Vec::new());
        } else {
            parts.last_mut().unwrap().push(u);
        }
    }
    let second = parts.get(1).cloned().unwrap_or_default();
    let chosen = if second.is_empty() {
        // `[1]` undefined or "" -> `|| mediaType` -> the whole string
        string_units_of(media)
    } else {
        second
    };
    Ok(val_of(&chosen))
}

/// `containsTagInText` — `<thinking_mode>` plus enabled/interleaved marker.
fn ck_tag_in_text(units: &[u16]) -> bool {
    if !ck_units_contains(units, "<thinking_mode>") {
        return false;
    }
    ck_units_contains(units, "<thinking_mode>enabled</thinking_mode>")
        || ck_units_contains(units, "<thinking_mode>interleaved</thinking_mode>")
}

/// `[...iterable]` spread items for the ctx-merge path: arrays clone, strings
/// yield code points, $set yields values, $map yields [k,v] pairs.
fn ck_spread_items(v: &Value) -> Result<Vec<Value>, String> {
    match js_typeof(v) {
        "object" => {
            if v == &Value::Null {
                return Err("TypeError: null is not iterable".to_string());
            }
            if let Value::Array(a) = v {
                return Ok(a.clone());
            }
            if let Some((tag, inner)) = marker(v) {
                match tag {
                    "$set" => {
                        if let Some(a) = inner.as_array() {
                            return Ok(a.clone());
                        }
                    }
                    "$map" => {
                        if let Some(a) = inner.as_array() {
                            return Ok(a.clone());
                        }
                    }
                    "$bytes" | "$buffer" => {
                        if let Some(a) = inner.as_array() {
                            return Ok(a
                                .iter()
                                .map(|n| n.as_u64().map(|u| json!(u)).unwrap_or(Value::Null))
                                .collect());
                        }
                    }
                    _ => {}
                }
            }
            Err(format!(
                "TypeError: {} is not iterable",
                js_to_string(v).map(|u| units_str(&u)).unwrap_or_default()
            ))
        }
        "string" => {
            let s = units_str(&string_units_of(v));
            Ok(s.chars().map(|c| json!(c.to_string())).collect())
        }
        _ => Err(format!(
            "TypeError: {} is not iterable",
            js_to_string(v).map(|u| units_str(&u)).unwrap_or_default()
        )),
    }
}

// ── kiroConstants.js subset ────────────────────────────────────────────────

fn ckk_is_agentic(v: &Value) -> bool {
    ck_units(v).is_some_and(|u| ck_units_ends(&u, CKK_AGENTIC_SUFFIX))
}

fn ckk_is_thinking(v: &Value) -> bool {
    ck_units(v).is_some_and(|u| ck_units_ends(&u, CKK_THINKING_SUFFIX))
}

/// `model.slice(0, -suffix.length)` — UTF-16 slice.
fn ckk_strip_suffix(v: &Value, suffix: &str) -> Value {
    let u = ck_units(v).unwrap_or_default();
    let n = u16s(suffix).len();
    let end = u.len().saturating_sub(n);
    val_of(&u[..end])
}

/// `normalizeKiroUpstreamModelId` — keyword ladder; unknown ids pass through.
fn ckk_normalize_upstream(model: &Value) -> Value {
    let Some(u) = ck_units(model) else {
        return model.clone();
    };
    if u.is_empty() {
        return model.clone();
    }
    let lowered = ck_lower_units(&u);
    // /-\d{8}$/ — hyphen + exactly 8 ASCII digits at end.
    let id_units: Vec<u16> = {
        let l = lowered.len();
        let is_snap = l >= 9
            && lowered[l - 9] == b'-' as u16
            && lowered[l - 8..]
                .iter()
                .all(|c| (b'0' as u16..=b'9' as u16).contains(c));
        if is_snap {
            lowered[..l - 9].to_vec()
        } else {
            lowered
        }
    };
    let id = units_str(&id_units);
    let lit = |s: &str| val_of_str(s);
    if id.contains("sonnet") {
        if id.contains("5.5") || id.contains("5-5") {
            return lit("claude-sonnet-5.5");
        }
        if id.contains("4.6") || id.contains("4-6") {
            return lit("claude-sonnet-4.6");
        }
        if id.contains("sonnet-5") || id.contains("sonnet.5") {
            return lit("claude-sonnet-5");
        }
        if id.contains("4.5") || id.contains("4-5") {
            return lit("claude-sonnet-4.5");
        }
        if id.contains("sonnet-4") || id.contains("sonnet.4") {
            return lit("claude-sonnet-4");
        }
        return lit("claude-sonnet-4.5");
    }
    if id.contains("fable") {
        return lit("claude-fable-5");
    }
    if id.contains("opus") {
        if id.contains("5.5") || id.contains("5-5") {
            return lit("claude-opus-5.5");
        }
        if id.contains("opus-5") || id.contains("opus.5") || id.contains("opus 5") {
            return lit("claude-opus-5");
        }
        if id.contains("4.8") || id.contains("4-8") {
            return lit("claude-opus-4.8");
        }
        if id.contains("4.7") || id.contains("4-7") {
            return lit("claude-opus-4.7");
        }
        if id.contains("4.5") || id.contains("4-5") {
            return lit("claude-opus-4.5");
        }
        return lit("claude-opus-4.6");
    }
    if id.contains("haiku") {
        return lit(if id.contains("5.5") || id.contains("5-5") {
            "claude-haiku-5.5"
        } else {
            "claude-haiku-4.5"
        });
    }
    if id == "auto" {
        return lit("auto");
    }
    if id.contains("deepseek") {
        return lit("deepseek-3.2");
    }
    if id.contains("glm") {
        return lit("glm-5");
    }
    if id.contains("minimax") {
        return lit(if id.contains("2.5") || id.contains("2-5") {
            "minimax-m2.5"
        } else {
            "minimax-m2.1"
        });
    }
    if id.contains("qwen") {
        return lit("qwen3-coder-next");
    }
    if id.contains("kimi") {
        return lit("kimi-k3");
    }
    if id.contains("gpt") {
        if id.contains("terra") {
            return lit("gpt-5.6-terra");
        }
        if id.contains("luna") {
            return lit("gpt-5.6-luna");
        }
        if id.contains("sol") || id.contains("5.6") || id.contains("5-6") {
            return lit("gpt-5.6-sol");
        }
        return model.clone();
    }
    model.clone()
}

/// `resolveKiroModel` -> (upstream, agentic, thinking).
fn ckk_resolve_model(model: &Value) -> (Value, bool, bool) {
    let mut upstream = model.clone();
    let mut agentic = false;
    let mut thinking = false;
    if ckk_is_agentic(&upstream) {
        agentic = true;
        upstream = ckk_strip_suffix(&upstream, CKK_AGENTIC_SUFFIX);
    }
    if ckk_is_thinking(&upstream) {
        thinking = true;
        upstream = ckk_strip_suffix(&upstream, CKK_THINKING_SUFFIX);
    }
    (ckk_normalize_upstream(&upstream), agentic, thinking)
}

struct CkkIntent {
    model: Value,
    upstream: Value,
    agentic: bool,
    thinking: bool,
    thinking_override: Value,
}

/// `resolveKiroModelIntent` — parseSuffix(model) + resolveKiroModel(cleanModel).
fn ckk_resolve_model_intent(model: &Value) -> Result<CkkIntent, String> {
    let ps = crate::shared::concerns_engine::parse_suffix(model.clone())?;
    let clean = js_prop_read(&ps, "cleanModel")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let over = js_prop_read(&ps, "override")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let (upstream, agentic, thinking) = ckk_resolve_model(&clean);
    Ok(CkkIntent {
        model: clean,
        upstream,
        agentic,
        thinking,
        thinking_override: over,
    })
}

/// `applyKiroThinkingOverride` — returns a NEW body (never mutates).
fn ckk_apply_thinking_override(body: &Value, over: &Value) -> Result<Value, String> {
    if !js_truthy(over) {
        return Ok(body.clone());
    }
    let mut next = Value::Object(ck_spread_obj(body)?);
    let mode = ck_read(over, "mode")?;
    if ck_is(&mode, "budget") {
        ck_delete(&mut next, "output_config");
        ck_delete(&mut next, "reasoning_effort");
        ck_delete(&mut next, "reasoning");
        let budget = ck_read(over, "budget")?;
        ck_set(
            &mut next,
            "thinking",
            ck_obj(vec![
                ("type", val_of_str("enabled")),
                ("budget_tokens", budget),
            ]),
        )?;
        return Ok(next);
    }
    // next.output_config = { ...(body.output_config || {}), effort }
    let oc = ck_read(body, "output_config")?;
    let src = ck_or(oc, json!({}));
    let mut inner = ck_spread_obj(&src)?;
    let effort = if ck_is(&mode, "level") {
        ck_read(over, "level")?
    } else {
        mode
    };
    inner.insert("effort".to_string(), effort);
    ck_set(&mut next, "output_config", Value::Object(inner))?;
    Ok(next)
}

/// `pickHeader(headers, "anthropic-beta")` — functions cannot cross the wire,
/// so the `headers.get` branch is unreachable; plain-object key scan only.
fn ckk_pick_header(headers: &Value, name: &str) -> Result<Option<Value>, String> {
    if !js_truthy(headers) {
        return Ok(None);
    }
    let lower = name.to_lowercase();
    for key in js_object_keys(headers)? {
        if key.to_lowercase() == lower {
            return Ok(js_prop_read(headers, &key)?.cloned());
        }
    }
    Ok(None)
}

/// `containsThinkingModeTag(body)`.
fn ckk_contains_thinking_tag(body: &Value) -> Result<bool, String> {
    let msgs = ck_opt(body, "messages")?;
    if let Some(Value::Array(items)) = msgs {
        for msg in items {
            if !js_truthy(msg) {
                continue;
            }
            let role = ck_read(msg, "role")?;
            if !(ck_is(&role, "system") || ck_is(&role, "user")) {
                continue;
            }
            let content = ck_read(msg, "content")?;
            if let Some(u) = ck_units(&content) {
                if ck_tag_in_text(&u) {
                    return Ok(true);
                }
            } else if let Value::Array(parts) = &content {
                for part in parts {
                    let text = ck_opt(part, "text")?;
                    if let Some(t) = text
                        && ck_is(t, "")
                    {
                        // unreachable placeholder
                    }
                    if let Some(t) = text
                        && js_typeof(t) == "string"
                        && ck_tag_in_text(&string_units_of(t))
                    {
                        return Ok(true);
                    }
                }
            }
        }
    }
    let sys = ck_opt(body, "system")?;
    if let Some(s) = sys
        && let Some(u) = ck_units(s)
        && ck_tag_in_text(&u)
    {
        return Ok(true);
    }
    Ok(false)
}

/// `resolveKiroThinkingBudget` -> Value (Null | number | undefined marker).
fn ckk_resolve_thinking_budget(
    body: &Value,
    headers: &Value,
    model: &Value,
) -> Result<Value, String> {
    let default = || js_values::js::number(CKK_THINKING_BUDGET_DEFAULT);
    let cfg = crate::shared::concerns_engine::extract_thinking(body.clone())?;
    if js_truthy(&cfg) {
        let mode = ck_read(&cfg, "mode")?;
        if ck_is(&mode, "none") {
            return Ok(Value::Null);
        }
        if ck_is(&mode, "level") {
            let lvl = ck_read(&cfg, "level")?;
            if ck_is(&lvl, "disabled") {
                return Ok(Value::Null);
            }
        }
        if ck_is(&mode, "budget") {
            return ck_read(&cfg, "budget");
        }
        if ck_is(&mode, "level") {
            let lvl = ck_read(&cfg, "level")?;
            let eb = crate::shared::concerns_engine::effort_to_budget(lvl)?;
            return Ok(if loose_nullish(&eb) { default() } else { eb });
        }
        return Ok(default());
    }

    if js_truthy(headers)
        && let Some(beta) = ckk_pick_header(headers, "anthropic-beta")?
        && js_typeof(&beta) == "string"
        && ck_units_contains(
            &ck_lower_units(&string_units_of(&beta)),
            "interleaved-thinking",
        )
    {
        return Ok(default());
    }

    if ckk_contains_thinking_tag(body)? {
        return Ok(default());
    }

    if js_typeof(model) == "string" && js_truthy(model) {
        let lowered = units_str(&ck_lower_units(&string_units_of(model)));
        if lowered.contains("thinking") || lowered.contains("-reason") {
            return Ok(default());
        }
    }
    Ok(Value::Null)
}

/// `buildThinkingSystemPrefix` — clamp Math.max(1, Math.min(32000, ...)).
fn ckk_build_thinking_prefix(budget: &Value) -> Result<Value, String> {
    let n = js_to_number(budget);
    let base = if n != 0.0 && !n.is_nan() {
        n
    } else {
        CKK_THINKING_BUDGET_DEFAULT
    };
    let safe = base.clamp(1.0, 32000.0);
    Ok(val_of_str(&format!(
        "<thinking_mode>enabled</thinking_mode>\n<max_thinking_length>{}</max_thinking_length>",
        js_values::js::number_to_string(safe)
    )))
}

/// `resolveDefaultProfileArn`.
fn ckk_default_profile_arn(auth_method: &Value) -> &'static str {
    if ck_is(auth_method, "google") || ck_is(auth_method, "github") {
        CKK_PROFILE_ARN_SOCIAL
    } else {
        CKK_PROFILE_ARN_BUILDER
    }
}

/// `parseClaudeVersion` -> Option<(major, minor)>.
fn ckk_parse_claude_version(model: &Value) -> Option<(f64, Option<f64>)> {
    let u = ck_units(model)?;
    if u.is_empty() {
        return None;
    }
    let s = units_str(&u).to_lowercase().replace('-', ".");
    let caps = CKK_RE_CLAUDE_VERSION.captures(&s)?;
    let major: f64 = caps[1].parse().ok()?;
    let minor = caps
        .get(2)
        .map(|m| m.as_str().parse::<f64>().unwrap_or(f64::NAN));
    Some((major, minor))
}

/// `kiroModelLacksXhigh`.
fn ckk_model_lacks_xhigh(model: &Value) -> bool {
    match ckk_parse_claude_version(model) {
        None => true,
        Some((major, minor)) => {
            !(major != 4.0 || minor.is_none() || minor.is_some_and(|m| m > 6.0))
        }
    }
}

/// Shared effort extraction: `body?.output_config?.effort ??
/// body?.reasoning_effort ?? (typeof body?.reasoning === "object" ?
/// body.reasoning?.effort : null)`.
fn ckk_effort_raw(body: &Value) -> Result<Value, String> {
    let a = ck_opt(body, "output_config")?
        .and_then(|o| opt_chain_read(o, "effort").ok().flatten())
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if !loose_nullish(&a) {
        return Ok(a);
    }
    let b = ck_opt(body, "reasoning_effort")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if !loose_nullish(&b) {
        return Ok(b);
    }
    // typeof body?.reasoning === "object" (includes null/arrays/$map)
    let reasoning = ck_opt(body, "reasoning")?;
    if reasoning.is_some_and(|r| js_typeof(r) == "object") {
        let e = reasoning
            .and_then(|r| opt_chain_read(r, "effort").ok().flatten())
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        return Ok(e);
    }
    Ok(Value::Null)
}

fn ckk_norm_effort(v: &Value) -> Option<String> {
    if js_typeof(v) != "string" {
        return None;
    }
    Some(units_str(&ck_lower_units(&string_units_of(v))))
}

/// `extractKiroEffortLevel` -> Option<String>.
fn ckk_extract_effort_level(body: &Value, model: &Value) -> Result<Option<String>, String> {
    let effort = ckk_effort_raw(body)?;
    let Some(norm) = ckk_norm_effort(&effort) else {
        return Ok(None);
    };
    if norm == "none" || norm == "off" || norm == "disabled" {
        return Ok(None);
    }
    if norm == "xhigh" {
        return Ok(Some(if ckk_model_lacks_xhigh(model) {
            "high".to_string()
        } else {
            "xhigh".to_string()
        }));
    }
    if norm == "max" {
        return Ok(Some("max".to_string()));
    }
    if ["low", "medium", "high"].contains(&norm.as_str()) {
        return Ok(Some(norm));
    }
    Ok(None)
}

/// `extractKiroGptEffortLevel` -> Option<String>.
fn ckk_extract_gpt_effort_level(body: &Value) -> Result<Option<String>, String> {
    let effort = ckk_effort_raw(body)?;
    let Some(norm) = ckk_norm_effort(&effort) else {
        return Ok(None);
    };
    if norm == "max" {
        return Ok(Some("xhigh".to_string()));
    }
    if ["low", "medium", "high", "xhigh"].contains(&norm.as_str()) {
        return Ok(Some(norm));
    }
    Ok(None)
}

/// `resolveKiroEffortPath` -> Value (Null | "reasoning" | "output_config").
fn ckk_resolve_effort_path(model: &Value) -> Result<Value, String> {
    if js_typeof(model) != "string" {
        return Ok(Value::Null);
    }
    let norm = units_str(&ck_lower_units(&string_units_of(model))).replace('-', ".");
    if CKK_RE_GPT56.is_match(&norm) {
        return Ok(val_of_str("reasoning"));
    }
    if !norm.contains("claude") {
        return Ok(Value::Null);
    }
    let Some((major, minor)) = ckk_parse_claude_version(model) else {
        return Ok(Value::Null);
    };
    let date_suffix_minor = minor.is_some_and(|m| m >= 1000.0);
    let unsupported = major < 4.0
        || (major == 4.0
            && (minor.is_none() || minor.is_some_and(|m| m <= 5.0) || date_suffix_minor));
    Ok(if unsupported {
        Value::Null
    } else {
        val_of_str("output_config")
    })
}

/// `buildKiroAdditionalModelRequestFields` -> Value (undefined | object).
fn ckk_build_amrf(body: &Value, effort_path: &Value, model: &Value) -> Result<Value, String> {
    let is_reasoning = ck_is(effort_path, "reasoning");
    let effort = if is_reasoning {
        ckk_extract_gpt_effort_level(body)?
    } else {
        ckk_extract_effort_level(body, model)?
    };
    let Some(effort) = effort else {
        return Ok(js_values::js::undefined());
    };
    let effort_v = val_of_str(&effort);
    if is_reasoning {
        return Ok(ck_obj(vec![(
            "reasoning",
            ck_obj(vec![("effort", effort_v)]),
        )]));
    }
    Ok(ck_obj(vec![
        (
            "thinking",
            ck_obj(vec![
                ("type", val_of_str("adaptive")),
                ("display", val_of_str("summarized")),
            ]),
        ),
        ("output_config", ck_obj(vec![("effort", effort_v)])),
    ]))
}

/// `buildKiroAdditionalModelRequestFieldsForModel`.
fn ckk_amrf_for_model(body: &Value, model: &Value) -> Result<Value, String> {
    let path = ckk_resolve_effort_path(model)?;
    if path == Value::Null {
        return Ok(js_values::js::undefined());
    }
    ckk_build_amrf(body, &path, model)
}

/// `usesKiroNativeGptEffort`.
fn ckk_uses_native_gpt_effort(body: &Value, model: &Value) -> Result<bool, String> {
    let path = ckk_resolve_effort_path(model)?;
    Ok(ck_is(&path, "reasoning") && ckk_extract_gpt_effort_level(body)?.is_some())
}

// ── message conversion ─────────────────────────────────────────────────────

struct CkkConv {
    history: Vec<Value>,
    current_message: Option<Value>,
    pending_user: Vec<Value>,
    pending_assistant: Vec<Value>,
    pending_tool_results: Vec<Value>,
    pending_images: Vec<Value>,
    current_role: Value,
}

/// `flushPending` — pushes the accumulated turn for the current role.
fn ckk_flush_pending(st: &mut CkkConv, model: &Value) -> Result<(), String> {
    if ck_is(&st.current_role, "user") {
        let joined = ck_array_join(&st.pending_user, "\n\n")?;
        let trimmed = ck_trim_units(&joined);
        let content = if trimmed.is_empty() {
            crate::shared::concerns_engine::kiro_empty_user_content(json!(
                !st.pending_tool_results.is_empty()
            ))?
        } else {
            val_of(&trimmed)
        };
        let mut uim = Map::new();
        uim.insert("content".to_string(), content);
        uim.insert("modelId".to_string(), model.clone());
        if !st.pending_images.is_empty() {
            uim.insert(
                "images".to_string(),
                Value::Array(st.pending_images.clone()),
            );
        }
        if !st.pending_tool_results.is_empty() {
            uim.insert(
                "userInputMessageContext".to_string(),
                json!({ "toolResults": st.pending_tool_results }),
            );
        }
        let um = ck_obj(vec![("userInputMessage", Value::Object(uim))]);
        st.history.push(um.clone());
        st.current_message = Some(um);
        st.pending_user.clear();
        st.pending_tool_results.clear();
        st.pending_images.clear();
    } else if ck_is(&st.current_role, "assistant") {
        let joined = ck_array_join(&st.pending_assistant, "\n\n")?;
        let trimmed = ck_trim_units(&joined);
        let content = if trimmed.is_empty() {
            val_of_str("...")
        } else {
            val_of(&trimmed)
        };
        st.history.push(ck_obj(vec![(
            "assistantResponseMessage",
            ck_obj(vec![("content", content)]),
        )]));
        st.pending_assistant.clear();
    }
    Ok(())
}

/// `block.source?.type === "base64"` read chain -> (source value) when it is.
fn ckk_base64_source(block: &Value) -> Result<Option<Value>, String> {
    let source = ck_opt(block, "source")?;
    let Some(src) = source else {
        return Ok(None);
    };
    if loose_nullish(src) {
        return Ok(None);
    }
    let st = opt_chain_read(src, "type")?;
    if ck_is_opt(st, "base64") {
        Ok(Some(src.clone()))
    } else {
        Ok(None)
    }
}

/// Shared image push for user messages and tool_result content arrays.
fn ckk_push_image(st: &mut CkkConv, source: &Value) -> Result<(), String> {
    let media = ck_read(source, "media_type")?;
    let media_type = ck_or(media, val_of_str(CKK_DEFAULT_IMAGE_MIME));
    let format = ck_media_format(&media_type)?;
    let data = ck_read(source, "data")?;
    st.pending_images.push(ck_obj(vec![
        ("format", format),
        ("source", ck_obj(vec![("bytes", data)])),
    ]));
    Ok(())
}

/// `convertClaudeMessagesToKiro`.
fn ckk_convert(messages: &[Value], model: &Value) -> Result<(Vec<Value>, Value), String> {
    let mut st = CkkConv {
        history: Vec::new(),
        current_message: None,
        pending_user: Vec::new(),
        pending_assistant: Vec::new(),
        pending_tool_results: Vec::new(),
        pending_images: Vec::new(),
        current_role: Value::Null,
    };

    for msg in messages {
        let role = ck_read(msg, "role")?;
        if !ck_strict_eq(&role, &st.current_role) && st.current_role != Value::Null {
            ckk_flush_pending(&mut st, model)?;
        }
        st.current_role = role.clone();

        if ck_is(&role, "user") {
            let content = ck_read(msg, "content")?;
            if js_typeof(&content) == "string" {
                st.pending_user.push(content);
            } else if let Value::Array(blocks) = &content {
                for block in blocks {
                    let btype = ck_read(block, "type")?;
                    if ck_is(&btype, "text") {
                        st.pending_user.push(ck_read(block, "text")?);
                    } else if ck_is(&btype, "image") {
                        if let Some(src) = ckk_base64_source(block)? {
                            ckk_push_image(&mut st, &src)?;
                        }
                    } else if ck_is(&btype, "tool_result") {
                        let tool_use_id = ck_read(block, "tool_use_id")?;
                        let is_error = ck_read(block, "is_error")?;
                        let bcontent = ck_read(block, "content")?;
                        let result_content: Value;
                        if js_typeof(&bcontent) == "string" {
                            result_content = bcontent;
                        } else if let Value::Array(items) = &bcontent {
                            let mut has_image = false;
                            for c in items {
                                // c?.type === "image" && c.source?.type === "base64"
                                let ctype = ck_opt(c, "type")?;
                                if ck_is_opt(ctype, "image")
                                    && let Some(src) = ckk_base64_source(c)?
                                {
                                    has_image = true;
                                    // imageType = c.source.media_type || DEFAULT
                                    let media = ck_read(&src, "media_type")?;
                                    let media_type =
                                        ck_or(media, val_of_str(CKK_DEFAULT_IMAGE_MIME));
                                    let format = ck_media_format(&media_type)?;
                                    let data = ck_read(&src, "data")?;
                                    st.pending_images.push(ck_obj(vec![
                                        ("format", format),
                                        ("source", ck_obj(vec![("bytes", data)])),
                                    ]));
                                }
                            }
                            // .filter(c => c.type === "text") — no ?. on c:
                            // a null element throws here.
                            let mut texts: Vec<Value> = Vec::new();
                            for c in items {
                                let t = ck_read(c, "type")?;
                                if ck_is(&t, "text") {
                                    texts.push(ck_read(c, "text")?);
                                }
                            }
                            let joined = ck_array_join(&texts, "\n")?;
                            result_content = if !joined.is_empty() {
                                val_of(&joined)
                            } else if has_image {
                                val_of_str("(image attached)")
                            } else {
                                match js_json_stringify(&bcontent)? {
                                    Some(u) => val_of(&u),
                                    None => js_values::js::undefined(),
                                }
                            };
                        } else if js_truthy(&bcontent) {
                            result_content = match js_json_stringify(&bcontent)? {
                                Some(u) => val_of(&u),
                                None => js_values::js::undefined(),
                            };
                        } else {
                            result_content = val_of_str("");
                        }
                        st.pending_tool_results.push(ck_obj(vec![
                            ("toolUseId", tool_use_id),
                            (
                                "status",
                                val_of_str(if js_truthy(&is_error) {
                                    "error"
                                } else {
                                    "success"
                                }),
                            ),
                            ("content", json!([{ "text": result_content }])),
                        ]));
                    }
                }
            }
        } else if ck_is(&role, "assistant") {
            let content = ck_read(msg, "content")?;
            let mut text_content: Vec<u16> = Vec::new();
            let mut tool_uses: Vec<Value> = Vec::new();
            if js_typeof(&content) == "string" {
                text_content = string_units_of(&content);
            } else if let Value::Array(blocks) = &content {
                for block in blocks {
                    let btype = ck_read(block, "type")?;
                    if ck_is(&btype, "text") {
                        // textContent += block.text — ToString concat; undefined
                        // becomes the literal "undefined" here (unlike join).
                        let bt = ck_read(block, "text")?;
                        text_content.extend(js_to_string(&bt)?);
                    } else if ck_is(&btype, "tool_use") {
                        let input = ck_or(ck_read(block, "input")?, json!({}));
                        tool_uses.push(ck_obj(vec![
                            ("toolUseId", ck_read(block, "id")?),
                            ("name", ck_read(block, "name")?),
                            ("input", input),
                        ]));
                    }
                }
            }
            if !text_content.is_empty() {
                st.pending_assistant.push(val_of(&text_content));
            }
            if !tool_uses.is_empty() {
                ckk_flush_pending(&mut st, model)?;
                // lastMsg?.assistantResponseMessage -> attach toolUses
                if let Some(last) = st.history.last_mut() {
                    let arm = ck_opt(last, "assistantResponseMessage")?;
                    if arm.is_some_and(js_truthy) {
                        let inner = ck_read(last, "assistantResponseMessage")?;
                        let mut inner = inner;
                        ck_set(&mut inner, "toolUses", Value::Array(tool_uses))?;
                        ck_set(last, "assistantResponseMessage", inner)?;
                    }
                }
                st.current_role = Value::Null;
            }
        }
    }

    if st.current_role != Value::Null {
        ckk_flush_pending(&mut st, model)?;
    }

    // Pop the last user turn as currentMessage.
    for i in (0..st.history.len()).rev() {
        let uim = ck_opt(&st.history[i], "userInputMessage")?;
        if uim.is_some_and(js_truthy) {
            st.current_message = Some(st.history.remove(i));
            break;
        }
    }

    // Cleanup pass over remaining history.
    for item in &mut st.history {
        let uim_present = ck_opt(item, "userInputMessage")?.is_some_and(js_truthy);
        if !uim_present {
            continue;
        }
        let uim = ck_read(item, "userInputMessage")?;
        let mut uim = uim;
        let ctx = ck_opt(&uim, "userInputMessageContext")?;
        if ctx.is_some_and(js_truthy) {
            let ctx_v = ctx.unwrap().clone();
            if js_object_keys(&ctx_v)?.is_empty() {
                ck_delete(&mut uim, "userInputMessageContext");
            }
        }
        let mid = ck_opt(&uim, "modelId")?;
        if !mid.is_some_and(js_truthy) {
            ck_set(&mut uim, "modelId", model.clone())?;
        }
        ck_set(item, "userInputMessage", uim)?;
    }

    // Merge consecutive user turns.
    let mut merged: Vec<Value> = Vec::new();
    for current in st.history {
        let cur_u = ck_opt(&current, "userInputMessage")?.is_some_and(js_truthy);
        let mergeable = if cur_u {
            match merged.last() {
                Some(prev) => ck_opt(prev, "userInputMessage")?.is_some_and(js_truthy),
                None => false,
            }
        } else {
            false
        };
        if mergeable {
            let prev = merged.last_mut().unwrap();
            // prev.userInputMessage.content += "\n\n" + current...content
            let prev_u = ck_read(prev, "userInputMessage")?;
            let mut prev_u = prev_u;
            let cur_u_v = ck_read(&current, "userInputMessage")?;
            let prev_content = ck_read(&prev_u, "content")?;
            let cur_content = ck_read(&cur_u_v, "content")?;
            let mut units = js_to_string(&prev_content)?;
            units.extend(u16s("\n\n"));
            units.extend(js_to_string(&cur_content)?);
            ck_set(&mut prev_u, "content", val_of(&units))?;

            // ctx merge
            let prev_ctx = ck_opt(&prev_u, "userInputMessageContext")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let cur_ctx = ck_opt(&cur_u_v, "userInputMessageContext")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            if js_truthy(&cur_ctx) {
                if !js_truthy(&prev_ctx) {
                    ck_set(&mut prev_u, "userInputMessageContext", cur_ctx)?;
                } else {
                    let mut prev_ctx_v = prev_ctx.clone();
                    if ck_prop_length_gt0(&cur_ctx, "toolResults")? {
                        let a = ck_or(
                            ck_opt(&prev_ctx_v, "toolResults")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined),
                            json!([]),
                        );
                        let b = ck_opt(&cur_ctx, "toolResults")?
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined);
                        let mut items = ck_spread_items(&a)?;
                        items.extend(ck_spread_items(&b)?);
                        ck_set(&mut prev_ctx_v, "toolResults", Value::Array(items))?;
                    }
                    if ck_prop_length_gt0(&cur_ctx, "tools")? {
                        let a = ck_or(
                            ck_opt(&prev_ctx_v, "tools")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined),
                            json!([]),
                        );
                        let b = ck_opt(&cur_ctx, "tools")?
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined);
                        let mut items = ck_spread_items(&a)?;
                        items.extend(ck_spread_items(&b)?);
                        ck_set(&mut prev_ctx_v, "tools", Value::Array(items))?;
                    }
                    ck_set(&mut prev_u, "userInputMessageContext", prev_ctx_v)?;
                }
            }
            ck_set(prev, "userInputMessage", prev_u)?;
        } else {
            merged.push(current);
        }
    }

    let current_message = match st.current_message {
        Some(cm) => cm,
        None => ck_obj(vec![(
            "userInputMessage",
            ck_obj(vec![
                ("content", val_of_str("")),
                ("modelId", model.clone()),
            ]),
        )]),
    };
    Ok((merged, current_message))
}

/// `extractClaudeSystemText`.
fn ckk_extract_system_text(system: &Value) -> Result<Value, String> {
    if !js_truthy(system) {
        return Ok(val_of_str(""));
    }
    if js_typeof(system) == "string" {
        return Ok(system.clone());
    }
    if let Value::Array(items) = system {
        let mut parts: Vec<Value> = Vec::new();
        for s in items {
            if js_typeof(s) == "string" {
                parts.push(s.clone());
            } else {
                let t = ck_opt(s, "text")?;
                let picked = t.cloned().unwrap_or_else(js_values::js::undefined);
                parts.push(ck_or(picked, val_of_str("")));
            }
        }
        parts.retain(js_truthy);
        let joined = ck_array_join(&parts, "\n")?;
        return Ok(val_of(&joined));
    }
    Ok(val_of_str(""))
}

// ── Date helpers (entropy.now -> toISOString) ──────────────────────────────

const CKK_MAX_TIME_MS: f64 = 8.64e15;

/// Howard Hinnant's civil-from-days.
fn ckk_civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn ckk_days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `date.toISOString()` for an epoch-ms value (already TimeClip'd).
fn ckk_epoch_to_iso(ms: f64) -> Result<String, String> {
    if !ms.is_finite() || ms.abs() > CKK_MAX_TIME_MS {
        return Err("RangeError: Invalid time value".to_string());
    }
    let ms_i = ms.trunc() as i64;
    let days = ms_i.div_euclid(86_400_000);
    let rem = ms_i.rem_euclid(86_400_000);
    let (y, m, d) = ckk_civil_from_days(days);
    let hh = rem / 3_600_000;
    let mm = rem % 3_600_000 / 60_000;
    let ss = rem % 60_000 / 1_000;
    let fff = rem % 1_000;
    let ystr = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{y:06}")
    };
    Ok(format!(
        "{ystr}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{fff:03}Z"
    ))
}

/// V8 `Date.parse` ISO-8601 subset -> epoch ms (NaN when unparseable).
/// Covers the extended-ISO forms `record` exercises; anything else -> NaN
/// (which makes `new Date(s)` an Invalid Date -> toISOString RangeError).
fn ckk_date_parse(s: &str) -> f64 {
    ckk_date_parse_opt(s).unwrap_or(f64::NAN)
}

fn ckk_date_parse_opt(s: &str) -> Option<f64> {
    let t = s.trim_matches(|c: char| {
        matches!(
            c,
            '\u{0009}'..='\u{000d}' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
                | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
        )
    });
    let b = t.as_bytes();
    let n = b.len();
    let dig = |i: usize, len: usize| -> Option<i64> {
        if i + len > n {
            return None;
        }
        let mut v: i64 = 0;
        for &c in &b[i..i + len] {
            if !c.is_ascii_digit() {
                return None;
            }
            v = v * 10 + (c - b'0') as i64;
        }
        Some(v)
    };
    // year: 4 digits, or signed 6
    let (mut i, y) = if n >= 6 && (b[0] == b'+' || b[0] == b'-') {
        let sign = if b[0] == b'-' { -1 } else { 1 };
        (7usize, dig(1, 6)? * sign)
    } else {
        (4usize, dig(0, 4)?)
    };
    let mut mo: i64 = 1;
    let mut d: i64 = 1;
    let mut hh: i64 = 0;
    let mut mi: i64 = 0;
    let mut ss: i64 = 0;
    let mut ms: i64 = 0;
    // optional -MM
    if i < n && b[i] == b'-' {
        i += 1;
        mo = dig(i, 2)?;
        i += 2;
        if i < n && b[i] == b'-' {
            i += 1;
            d = dig(i, 2)?;
            i += 2;
        }
    }
    // optional time part
    if i < n && (b[i] == b'T' || b[i] == b't' || b[i] == b' ') {
        i += 1;
        hh = dig(i, 2)?;
        i += 2;
        if i >= n || b[i] != b':' {
            return None;
        }
        i += 1;
        mi = dig(i, 2)?;
        i += 2;
        if i < n && b[i] == b':' {
            i += 1;
            ss = dig(i, 2)?;
            i += 2;
        }
        if i < n && b[i] == b'.' {
            i += 1;
            let start = i;
            while i < n && b[i].is_ascii_digit() {
                i += 1;
            }
            if i == start {
                return None;
            }
            let frac = &t[start..i];
            let mut digits = frac.to_string();
            while digits.len() < 3 {
                digits.push('0');
            }
            ms = digits[..3].parse().unwrap_or(0);
        }
    }
    // zone
    let mut offset_min: i64 = 0;
    if i < n {
        if b[i] == b'Z' || b[i] == b'z' {
            i += 1;
        } else if b[i] == b'+' || b[i] == b'-' {
            let sign = if b[i] == b'+' { 1 } else { -1 };
            i += 1;
            let oh = dig(i, 2)?;
            i += 2;
            let mut om: i64 = 0;
            if i < n && b[i] == b':' {
                i += 1;
                om = dig(i, 2)?;
                i += 2;
            } else if i + 2 <= n {
                om = dig(i, 2)?;
                i += 2;
            }
            offset_min = sign * (oh * 60 + om);
        } else {
            return None;
        }
    }
    if i != n {
        return None;
    }
    // day overflow is allowed (Feb 30 -> Mar 2) via civil math on month-1.
    let days = ckk_days_from_civil(y, mo, d);
    let ms_total = ((days * 86_400 + hh * 3_600 + mi * 60 + ss) * 1_000 + ms) - offset_min * 60_000;
    Some(ms_total as f64)
}

/// `new Date(v).getTime()` for the single-arg Date constructor.
fn ckk_date_ctor_ms(v: &Value) -> Result<f64, String> {
    match js_typeof(v) {
        "undefined" => Ok(f64::NAN),
        "object" => {
            if v == &Value::Null {
                return Ok(0.0); // ToNumber(null) = 0
            }
            if let Some(n) = js_values::js::as_number(v) {
                return Ok(n); // $num
            }
            if mark(v, "$date").is_some() {
                // Date instance -> copy its time value (Invalid -> NaN).
                return Ok(date_ms(v)
                    .unwrap_or(f64::NAN)
                    .clamp(f64::NEG_INFINITY, f64::INFINITY));
            }
            // ToPrimitive -> string -> Date.parse
            let s = js_to_string(v)?;
            Ok(ckk_date_parse(&units_str(&s)))
        }
        "string" => Ok(ckk_date_parse(&units_str(&string_units_of(v)))),
        "number" => Ok(js_values::js::as_number(v).unwrap_or(f64::NAN)),
        "boolean" => Ok(if v == &Value::Bool(true) { 1.0 } else { 0.0 }),
        "bigint" => Err("TypeError: Cannot convert a BigInt value to a number".to_string()),
        _ => Ok(f64::NAN),
    }
}

// ── public contract ────────────────────────────────────────────────────────

pub fn claude_to_kiro_request_value(
    model: serde_json::Value,
    body: serde_json::Value,
    stream: serde_json::Value,
    credentials: serde_json::Value,
    entropy: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = &stream; // unused by the source

    // const messages = Array.isArray(body.messages) ? body.messages : [];
    let messages_prop = ck_read(&body, "messages")?;
    let messages: Vec<Value> = match &messages_prop {
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    };
    let tools_prop = ck_read(&body, "tools")?;
    let tools: Vec<Value> = match &tools_prop {
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    };
    // const maxTokens = body.max_tokens || 32000;
    let max_tokens = ck_or(
        ck_read(&body, "max_tokens")?,
        js_values::js::number(32000.0),
    );
    let temperature = ck_read(&body, "temperature")?;
    let top_p = ck_read(&body, "top_p")?;

    let intent = ckk_resolve_model_intent(&model)?;
    let thinking_body = ckk_apply_thinking_override(&body, &intent.thinking_override)?;
    let cred_headers = ck_opt(&credentials, "rawHeaders")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let thinking_budget =
        ckk_resolve_thinking_budget(&thinking_body, &cred_headers, &intent.model)?;
    let amrf = ckk_amrf_for_model(&thinking_body, &intent.upstream)?;
    let native_gpt = ckk_uses_native_gpt_effort(&thinking_body, &intent.upstream)?;

    let specs_out = crate::shared::concerns_engine::normalize_kiro_tool_specs(Value::Array(tools))?;
    let tool_specs = js_prop_read(&specs_out, "specs")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let name_map = js_prop_read(&specs_out, "nameMap")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);

    let (history, current_message) = ckk_convert(&messages, &intent.upstream)?;

    // authMethod / profileArn
    let psd = ck_opt(&credentials, "providerSpecificData")?;
    let auth_method = psd
        .and_then(|p| ck_opt(p, "authMethod").ok().flatten())
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let account_bound = ck_is(&auth_method, "api_key")
        || ck_is(&auth_method, "idc")
        || ck_is(&auth_method, "external_idp");
    let psd_arn = psd
        .and_then(|p| ck_opt(p, "profileArn").ok().flatten())
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let profile_arn = if account_bound {
        ck_or(psd_arn, val_of_str(""))
    } else {
        ck_or(psd_arn, val_of_str(ckk_default_profile_arn(&auth_method)))
    };

    // timestamp = new Date(entropy.now).toISOString()
    let entropy_now = ck_read(&entropy, "now")?;
    let ms = ckk_date_ctor_ms(&entropy_now)?;
    let timestamp = ckk_epoch_to_iso(ms)?;

    let mut system_parts: Vec<Value> = Vec::new();
    if thinking_budget != Value::Null && !native_gpt {
        system_parts.push(ckk_build_thinking_prefix(&thinking_budget)?);
    }
    if intent.agentic {
        system_parts.push(val_of_str(CKK_AGENTIC_SYSTEM_PROMPT));
    }
    let system_instruction = ckk_extract_system_text(&ck_read(&body, "system")?)?;
    if js_truthy(&system_instruction) {
        system_parts.push(system_instruction);
    }
    let system_prompt = {
        let truthy: Vec<Value> = system_parts.into_iter().filter(js_truthy).collect();
        let joined = ck_array_join(&truthy, "\n\n")?;
        val_of(&joined)
    };
    let current_time_context = val_of_str(&format!("[Context: Current time is {timestamp}]"));
    // [systemPrompt, currentTimeContext].filter(Boolean).join("\n\n")
    let content_prefix = {
        let mut kept: Vec<Value> = Vec::new();
        for p in [system_prompt.clone(), current_time_context.clone()] {
            if js_truthy(&p) {
                kept.push(p);
            }
        }
        let j2 = ck_array_join(&kept, "\n\n")?;
        val_of(&j2)
    };

    let conn_id = ck_opt(&credentials, "connectionId")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let session_identity = openproxy_core::session::resolve_session_identity(&ck_obj(vec![
        ("headers", cred_headers.clone()),
        ("body", body.clone()),
        ("connectionId", conn_id.clone()),
        ("scope", val_of_str("kiro")),
    ]))?;
    let conversation_id = ck_read(&session_identity, "sessionId")?;
    let ephemeral = ck_read(&session_identity, "ephemeral")?;
    // continuationId is computed but never used in the payload (dead store).
    let _continuation_id = openproxy_core::session::resolve_continuation_id(&ck_obj(vec![
        ("sessionId", conversation_id.clone()),
        ("connectionId", conn_id.clone()),
        ("scope", val_of_str("kiro")),
        ("ephemeral", ephemeral),
    ]))?;

    let replay =
        openproxy_providers::kiro_session_replay::apply_kiro_session_replay(&ck_obj(vec![
            ("conversationId", conversation_id.clone()),
            ("connectionId", conn_id.clone()),
            ("modelId", intent.upstream.clone()),
            ("systemPrompt", system_prompt.clone()),
            ("contentPrefix", content_prefix.clone()),
            ("currentContentPrefix", current_time_context.clone()),
            ("history", Value::Array(history.clone())),
            ("currentMessage", current_message.clone()),
        ]))?;

    let canonical = crate::shared::concerns_engine::canonicalize_kiro_conversation(ck_obj(vec![
        ("history", ck_read(&replay, "history")?),
        ("currentMessage", ck_read(&replay, "currentMessage")?),
        ("modelId", intent.upstream.clone()),
        ("toolSpecs", tool_specs),
        ("nameMap", name_map.clone()),
    ]))?;

    let canonical_valid = ck_opt(&canonical, "valid")?.is_some_and(js_truthy);
    if !canonical_valid {
        let errors = ck_or(ck_read(&canonical, "errors")?, json!([]));
        let errs_joined = match &errors {
            Value::Array(items) => {
                let parts: Vec<Value> = items.to_vec();
                let u = ck_array_join(&parts, ", ")?;
                let s = units_str(&u);
                if s.is_empty() {
                    "unknown".to_string()
                } else {
                    s
                }
            }
            _ => {
                return Err(
                    "TypeError: (canonical.errors || []).join is not a function".to_string()
                );
            }
        };
        let hist = ck_or(ck_read(&canonical, "history")?, json!([]));
        let turns = match &hist {
            Value::Array(a) => a.len() as f64 + 1.0,
            Value::String(s) => string_units_of(&Value::String(s.clone())).len() as f64 + 1.0,
            _ => f64::NAN,
        };
        eprintln!(
            "[Kiro] refusing invalid conversation (claude → kiro): {} | turns={}",
            errs_joined,
            js_values::js::number_to_string(turns)
        );
        return Ok(Value::Null);
    }

    let replay_current =
        ck_read(&canonical, "currentMessage").and_then(|cm| ck_read(&cm, "userInputMessage"))?;

    let mut uim = Map::new();
    uim.insert(
        "content".to_string(),
        ck_or(ck_read(&replay_current, "content")?, val_of_str("")),
    );
    uim.insert("modelId".to_string(), intent.upstream.clone());
    uim.insert("origin".to_string(), val_of_str("AI_EDITOR"));
    let rc_ctx = ck_read(&replay_current, "userInputMessageContext")?;
    if js_truthy(&rc_ctx) {
        uim.insert("userInputMessageContext".to_string(), rc_ctx);
    }
    let rc_images = ck_read(&replay_current, "images")?;
    if js_truthy(&rc_images) {
        uim.insert("images".to_string(), rc_images);
    }

    let mut cs = Map::new();
    cs.insert("chatTriggerType".to_string(), val_of_str("MANUAL"));
    cs.insert("conversationId".to_string(), conversation_id);
    cs.insert(
        "currentMessage".to_string(),
        ck_obj(vec![("userInputMessage", Value::Object(uim))]),
    );
    cs.insert("history".to_string(), ck_read(&canonical, "history")?);
    let mut payload = Map::new();
    payload.insert("conversationState".to_string(), Value::Object(cs));

    if js_truthy(&profile_arn) {
        payload.insert("profileArn".to_string(), profile_arn);
    }
    if js_truthy(&amrf) {
        payload.insert("additionalModelRequestFields".to_string(), amrf);
    }

    let temp_undef = js_values::js::is_undefined(&temperature);
    let topp_undef = js_values::js::is_undefined(&top_p);
    if js_truthy(&max_tokens) || !temp_undef || !topp_undef {
        let mut ic = Map::new();
        if js_truthy(&max_tokens) {
            ic.insert("maxTokens".to_string(), max_tokens);
        }
        if !temp_undef {
            ic.insert("temperature".to_string(), temperature);
        }
        if !topp_undef {
            ic.insert("topP".to_string(), top_p);
        }
        payload.insert("inferenceConfig".to_string(), Value::Object(ic));
    }

    // restoredToolNames: for ([original, sanitized] of nameMap) when
    // original !== sanitized -> set(sanitized, original). nameMap crosses as
    // the {"$map": [[k,v]]} marker.
    let mut restored: Vec<(Value, Value)> = Vec::new();
    if let Some((_, pairs)) = marker(&name_map).filter(|(k, _)| *k == "$map")
        && let Some(arr) = pairs.as_array()
    {
        for pair in arr {
            if let Value::Array(kv) = pair
                && kv.len() == 2
                && !ck_strict_eq(&kv[0], &kv[1])
            {
                // Map.set(sanitized, original): existing key keeps position.
                if let Some(slot) = restored.iter_mut().find(|(k, _)| ck_strict_eq(k, &kv[1])) {
                    slot.1 = kv[0].clone();
                } else {
                    restored.push((kv[1].clone(), kv[0].clone()));
                }
            }
        }
    }
    if !restored.is_empty() {
        let entries: Vec<Value> = restored.iter().map(|(k, v)| json!([k, v])).collect();
        payload.insert("_toolNameMap".to_string(), json!({ "$map": entries }));
    }

    // STAGED CONTRACT: enumerable twin of the non-enumerable
    // `_kiroUpstreamModel` prop (the JS adapter re-installs the real one).
    payload.insert("__kiroUpstreamModel".to_string(), intent.upstream);

    Ok(Value::Object(payload))
}

/// Typed wrapper over the `claude_to_kiro_request_value` engine (former micro-crate lib API).
pub fn claude_to_kiro_request(
    model: &Value,
    body: &Value,
    stream: &Value,
    credentials: &Value,
    entropy: &Value,
) -> Result<Value, String> {
    claude_to_kiro_request_value(
        model.clone(),
        body.clone(),
        stream.clone(),
        credentials.clone(),
        entropy.clone(),
    )
}
