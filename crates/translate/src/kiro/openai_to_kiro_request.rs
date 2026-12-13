#![forbid(unsafe_code)]

//! OpenAI → Kiro request translation. Concerns calls rewired to `crate::shared::concerns_engine`; session-manager / kiro-session-replay stay path deps.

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

// ── openai-to-kiro request domain ───────────────────────────────────────────
// request/openai-to-kiro.js — openaiToKiroRequest(model, body, stream,
// credentials, entropy). Staged contract adds trailing `entropy` = {now, uuid}
// replacing `new Date()` (ms epoch -> toISOString) and `uuidv4()` (per-call
// counter seeded by entropy.uuid: first call returns it verbatim, call n>1
// returns `${uuid}-${n}`).
// Deps via sibling crates: concerns-rs (parseDataUri, kiroEmptyUserContent,
// normalizeKiroToolSpecs, canonicalizeKiroConversation, parseSuffix,
// extractThinking, effortToBudget), sessionmanager-rs (resolveSessionIdentity),
// kirosessionreplay-rs (applyKiroSessionReplay). kiroConstants.js subset is
// inlined below (unported JS). resolveContinuationId is computed-but-unused in
// the source (result never read) — skipped; it has no output effect.
// `__kiroUpstreamModel` is the staged enumerable stand-in for the original's
// non-enumerable `_kiroUpstreamModel` (the JS adapter converts it back).

use crate::shared::concerns_engine as concerns;
use openproxy_core::session as session_mgr;
use openproxy_providers::kiro_session_replay as kiro_replay;

// ROLE / OPENAI_BLOCK / CLAUDE_BLOCK / DEFAULT_IMAGE_MIME (schema/*.js)
const ROLE_USER: &str = "user";
const ROLE_ASSISTANT: &str = "assistant";
const ROLE_TOOL: &str = "tool";
const ROLE_SYSTEM: &str = "system";
const OPENAI_TEXT: &str = "text";
const OPENAI_IMAGE_URL: &str = "image_url";
const CLAUDE_IMAGE: &str = "image";
const CLAUDE_TOOL_USE: &str = "tool_use";
const CLAUDE_TOOL_RESULT: &str = "tool_result";
const DEFAULT_IMAGE_MIME: &str = "image/png";

const KIRO_THINKING_BUDGET_DEFAULT: f64 = 16000.0;
const KIRO_AGENTIC_SUFFIX: &str = "-agentic";
const KIRO_THINKING_SUFFIX: &str = "-thinking";
const KIRO_DEFAULT_PROFILE_ARN_BUILDER: &str =
    "arn:aws:codewhisperer:us-east-1:638616132270:profile/AAAACCCCXXXX";
const KIRO_DEFAULT_PROFILE_ARN_SOCIAL: &str =
    "arn:aws:codewhisperer:us-east-1:699475941385:profile/EHGA3GRVQMUK";

const KIRO_AGENTIC_SYSTEM_PROMPT: &str = "\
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

// ── small JS-semantics helpers ───────────────────────────────────────────────

/// `v === "lit"` strict equality for the wire domain (UTF-16 units).
fn otk_is(v: &Value, lit: &str) -> bool {
    js_typeof(v) == "string" && string_units_of(v) == u16s(lit)
}

/// Strict `!==` for the values this unit compares.
fn otk_strict_eq(a: &Value, b: &Value) -> bool {
    let (ta, tb) = (js_typeof(a), js_typeof(b));
    if ta != tb {
        return false;
    }
    match ta {
        "undefined" => true,
        "object" => {
            if a == &Value::Null || b == &Value::Null {
                return a == &Value::Null && b == &Value::Null;
            }
            serde_json::to_string(a).ok() == serde_json::to_string(b).ok()
        }
        "string" => string_units_of(a) == string_units_of(b),
        "number" => {
            let (fa, fb) = (js_to_number(a), js_to_number(b));
            fa == fb || (fa.is_nan() && fb.is_nan())
        }
        "boolean" => a == b,
        "bigint" => mark(a, "$bigint") == mark(b, "$bigint"),
        _ => false,
    }
}

fn otk_ne(a: &Value, b: &Value) -> bool {
    !otk_strict_eq(a, b)
}

/// `haystack.includes(needle)` on UTF-16 units.
fn otk_units_contains(haystack: &[u16], needle: &str) -> bool {
    let n = u16s(needle);
    if n.is_empty() {
        return true;
    }
    haystack.len() >= n.len() && haystack.windows(n.len()).any(|w| w == n.as_slice())
}

fn otk_units_starts_with(u: &[u16], prefix: &str) -> bool {
    let p = u16s(prefix);
    u.len() >= p.len() && u[..p.len()] == p[..]
}

fn otk_units_ends_with(u: &[u16], suffix: &str) -> bool {
    let s = u16s(suffix);
    u.len() >= s.len() && u[u.len() - s.len()..] == s[..]
}

/// JS `String.prototype.toLowerCase` — ASCII fast path, Unicode via Rust.
fn otk_lower_units(u: &[u16]) -> Vec<u16> {
    if u.iter().all(|&c| c < 128) {
        return u
            .iter()
            .map(|&c| (c as u8).to_ascii_lowercase() as u16)
            .collect();
    }
    String::from_utf16_lossy(u)
        .to_lowercase()
        .encode_utf16()
        .collect()
}

/// `str.split("/")` on UTF-16 units.
fn otk_split_slash(u: &[u16]) -> Vec<Vec<u16>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    for &c in u {
        if c == b'/' as u16 {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

/// `x.length > 0` for images/toolResults checks: arrays/strings give element
/// count, objects read `length` through ToNumber, else NaN -> false.
fn otk_length_gt0(v: &Value) -> Result<bool, String> {
    let n = match js_typeof(v) {
        "object" => {
            if let Value::Array(a) = v {
                a.len() as f64
            } else if v == &Value::Null {
                return Ok(false);
            } else {
                match js_prop_read(v, "length")? {
                    Some(lv) => js_to_number(lv),
                    None => f64::NAN,
                }
            }
        }
        "string" => string_units_of(v).len() as f64,
        _ => f64::NAN,
    };
    Ok(n > 0.0)
}

/// `v.length` as f64 (`(canonical.history || []).length + 1`).
fn otk_length_f64(v: &Value) -> Result<f64, String> {
    match js_typeof(v) {
        "object" => {
            if let Value::Array(a) = v {
                Ok(a.len() as f64)
            } else if v == &Value::Null {
                Ok(f64::NAN)
            } else {
                match js_prop_read(v, "length")? {
                    Some(lv) => Ok(js_to_number(lv)),
                    None => Ok(f64::NAN),
                }
            }
        }
        "string" => Ok(string_units_of(v).len() as f64),
        _ => Ok(f64::NAN),
    }
}

/// Indexed read `v[i]` for `for (i < messages.length; i++)`.
fn otk_index_get(v: &Value, i: usize) -> Result<Value, String> {
    match js_typeof(v) {
        "object" => {
            if let Value::Array(a) = v {
                return Ok(a.get(i).cloned().unwrap_or_else(js_values::js::undefined));
            }
            if v == &Value::Null {
                return Err("TypeError: Cannot read properties of null (reading '0')".to_string());
            }
            if marker(v).is_some() {
                return Ok(js_values::js::undefined());
            }
            Ok(js_prop_read(v, &i.to_string())?
                .cloned()
                .unwrap_or_else(js_values::js::undefined))
        }
        "string" => {
            let u = string_units_of(v);
            if i < u.len() {
                Ok(val_of(&u[i..i + 1]))
            } else {
                Ok(js_values::js::undefined())
            }
        }
        _ => Ok(js_values::js::undefined()),
    }
}

/// `{...obj}` spread into an ordered map (own enumerable string-keyed props;
/// string spreads iterate code POINTS).
fn otk_spread(v: &Value) -> Result<Map<String, Value>, String> {
    let mut m = Map::new();
    match js_typeof(v) {
        "object" => {
            if v == &Value::Null || marker(v).is_some() {
                return Ok(m);
            }
            if let Value::Object(o) = v {
                for (k, val) in o {
                    m.insert(k.clone(), val.clone());
                }
            } else if let Value::Array(a) = v {
                for (i, val) in a.iter().enumerate() {
                    m.insert(i.to_string(), val.clone());
                }
            }
        }
        "string" => {
            for (i, ch) in units_str(&string_units_of(v)).chars().enumerate() {
                m.insert(i.to_string(), val_of_str(&ch.to_string()));
            }
        }
        _ => {}
    }
    Ok(m)
}

// safeJSONParse(str, fallback) — `str ?? fallback` for non-strings.
fn otk_safe_json_parse(str_v: &Value, fallback: &Value) -> Result<Value, String> {
    if js_typeof(str_v) != "string" {
        return Ok(cc_q(str_v, fallback.clone()));
    }
    match js_json_parse(&units_str(&string_units_of(str_v))) {
        Ok(v) => Ok(v),
        Err(_) => Ok(fallback.clone()),
    }
}

// ── kiroConstants.js subset ─────────────────────────────────────────────────

fn kiro_resolve_default_profile_arn(auth_method: &Value) -> Value {
    let social = otk_is(auth_method, "google") || otk_is(auth_method, "github");
    val_of_str(if social {
        KIRO_DEFAULT_PROFILE_ARN_SOCIAL
    } else {
        KIRO_DEFAULT_PROFILE_ARN_BUILDER
    })
}

/// parseClaudeVersion(model) -> Option<(major, minor)>
fn kiro_parse_claude_version(model: &Value) -> Option<(i64, Option<i64>)> {
    if js_typeof(model) != "string" {
        return None;
    }
    let lowered = otk_lower_units(&string_units_of(model));
    let normalized: String = units_str(&lowered)
        .chars()
        .map(|c| if c == '-' { '.' } else { c })
        .collect();
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?:^|[/.])claude(?:[/.][a-z]+)*[/.]([0-9]+)(?:[/.]([0-9]+))?(?:[/.]|$)")
            .unwrap()
    });
    let caps = RE.captures(&normalized)?;
    let major: i64 = caps.get(1)?.as_str().parse().ok()?;
    let minor = caps.get(2).and_then(|m| m.as_str().parse::<i64>().ok());
    Some((major, minor))
}

fn kiro_model_lacks_xhigh(model: &Value) -> bool {
    match kiro_parse_claude_version(model) {
        None => true,
        Some((major, minor)) => major == 4 && minor.is_some_and(|m| m <= 6),
    }
}

/// `body?.output_config?.effort ?? body?.reasoning_effort ??
///  (typeof body?.reasoning === "object" ? body.reasoning?.effort : null)`
/// Null-safe optional reads throughout (`body?` may be null/primitive).
fn kiro_effort_field(body: &Value) -> Result<Value, String> {
    let prop = |v: &Value, k: &str| -> Result<Option<Value>, String> {
        if loose_nullish(v) {
            return Ok(None);
        }
        Ok(js_prop_read(v, k)?.cloned())
    };
    if let Some(oc) = prop(body, "output_config")?
        && let Some(eff) = prop(&oc, "effort")?
        && !loose_nullish(&eff)
    {
        return Ok(eff);
    }
    if let Some(eff) = prop(body, "reasoning_effort")?
        && !loose_nullish(&eff)
    {
        return Ok(eff);
    }
    let reasoning = prop(body, "reasoning")?;
    match reasoning {
        Some(r) if js_typeof(&r) == "object" => {
            if r == Value::Null {
                Ok(js_values::js::undefined()) // null?.effort -> undefined
            } else {
                Ok(prop(&r, "effort")?.unwrap_or_else(js_values::js::undefined))
            }
        }
        _ => Ok(Value::Null),
    }
}

/// extractKiroEffortLevel(body, model) -> Option<String>
fn kiro_extract_effort_level(body: &Value, model: &Value) -> Result<Option<String>, String> {
    let effort = kiro_effort_field(body)?;
    if js_typeof(&effort) != "string" {
        return Ok(None);
    }
    let lowered = otk_lower_units(&string_units_of(&effort));
    let normalized = units_str(&lowered);
    Ok(match normalized.as_str() {
        "none" | "off" | "disabled" => None,
        "xhigh" => Some(if kiro_model_lacks_xhigh(model) {
            "high".to_string()
        } else {
            "xhigh".to_string()
        }),
        "max" => Some("max".to_string()),
        "low" | "medium" | "high" => Some(normalized),
        _ => None,
    })
}

/// extractKiroGptEffortLevel(body) -> Option<String>
fn kiro_extract_gpt_effort_level(body: &Value) -> Result<Option<String>, String> {
    let effort = kiro_effort_field(body)?;
    if js_typeof(&effort) != "string" {
        return Ok(None);
    }
    let lowered = otk_lower_units(&string_units_of(&effort));
    let normalized = units_str(&lowered);
    Ok(match normalized.as_str() {
        "max" => Some("xhigh".to_string()),
        "low" | "medium" | "high" | "xhigh" => Some(normalized),
        _ => None,
    })
}

/// resolveKiroEffortPath(model) -> Option<"reasoning"|"output_config">
fn kiro_resolve_effort_path(model: &Value) -> Option<&'static str> {
    if js_typeof(model) != "string" {
        return None;
    }
    let lowered = otk_lower_units(&string_units_of(model));
    let normalized_vec: Vec<u16> = lowered
        .iter()
        .map(|c| if *c == b'-' as u16 { b'.' as u16 } else { *c })
        .collect();
    let normalized = units_str(&normalized_vec);
    static RE_GPT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?:^|[/.])gpt[/.]5[/.]6(?:[/.]|$)").unwrap()
    });
    if RE_GPT.is_match(&normalized) {
        return Some("reasoning");
    }
    if !normalized_vec
        .windows(u16s("claude").len())
        .any(|w| w == u16s("claude").as_slice())
    {
        return None;
    }
    let (major, minor) = kiro_parse_claude_version(model)?;
    let date_suffix_minor = minor.is_some_and(|m| m >= 1000);
    if major < 4
        || (major == 4 && (minor.is_none() || minor.is_some_and(|m| m <= 5) || date_suffix_minor))
    {
        None
    } else {
        Some("output_config")
    }
}

/// buildKiroAdditionalModelRequestFields(body, effortPath, model)
fn kiro_build_additional_fields(
    body: &Value,
    effort_path: &str,
    model: &Value,
) -> Result<Value, String> {
    let effort = if effort_path == "reasoning" {
        kiro_extract_gpt_effort_level(body)?
    } else {
        kiro_extract_effort_level(body, model)?
    };
    let Some(effort) = effort else {
        return Ok(js_values::js::undefined());
    };
    if effort_path == "reasoning" {
        let mut inner = Map::new();
        js_set(&mut inner, "effort", val_of_str(&effort));
        let mut out = Map::new();
        js_set(&mut out, "reasoning", Value::Object(inner));
        return Ok(Value::Object(out));
    }
    let mut thinking = Map::new();
    js_set(&mut thinking, "type", val_of_str("adaptive"));
    js_set(&mut thinking, "display", val_of_str("summarized"));
    let mut oc = Map::new();
    js_set(&mut oc, "effort", val_of_str(&effort));
    let mut out = Map::new();
    js_set(&mut out, "thinking", Value::Object(thinking));
    js_set(&mut out, "output_config", Value::Object(oc));
    Ok(Value::Object(out))
}

fn kiro_build_additional_fields_for_model(body: &Value, model: &Value) -> Result<Value, String> {
    match kiro_resolve_effort_path(model) {
        None => Ok(js_values::js::undefined()),
        Some(path) => kiro_build_additional_fields(body, path, model),
    }
}

fn kiro_uses_native_gpt_effort(body: &Value, model: &Value) -> Result<bool, String> {
    Ok(kiro_resolve_effort_path(model) == Some("reasoning")
        && kiro_extract_gpt_effort_level(body)?.is_some())
}

/// normalizeKiroUpstreamModelId(model)
fn kiro_normalize_upstream_model_id(model: &Value) -> Result<Value, String> {
    if js_typeof(model) != "string" {
        return Ok(model.clone());
    }
    let units = string_units_of(model);
    if units.is_empty() {
        return Ok(model.clone());
    }
    let lowered = otk_lower_units(&units);
    let mut id_str = units_str(&lowered);
    // .replace(/-\d{8}$/, "") — trailing '-' + exactly 8 ASCII digits at end
    let b = id_str.as_bytes();
    if b.len() >= 9 && b[b.len() - 9] == b'-' && b[b.len() - 8..].iter().all(|c| c.is_ascii_digit())
    {
        id_str.truncate(b.len() - 9);
    }
    let id_units: Vec<u16> = id_str.encode_utf16().collect();
    let has = |needle: &str| otk_units_contains(&id_units, needle);

    if has("sonnet") {
        if has("5.5") || has("5-5") {
            return Ok(val_of_str("claude-sonnet-5.5"));
        }
        if has("4.6") || has("4-6") {
            return Ok(val_of_str("claude-sonnet-4.6"));
        }
        if has("sonnet-5") || has("sonnet.5") {
            return Ok(val_of_str("claude-sonnet-5"));
        }
        if has("4.5") || has("4-5") {
            return Ok(val_of_str("claude-sonnet-4.5"));
        }
        if has("sonnet-4") || has("sonnet.4") {
            return Ok(val_of_str("claude-sonnet-4"));
        }
        return Ok(val_of_str("claude-sonnet-4.5"));
    }
    if has("fable") {
        return Ok(val_of_str("claude-fable-5"));
    }
    if has("opus") {
        if has("5.5") || has("5-5") {
            return Ok(val_of_str("claude-opus-5.5"));
        }
        if has("opus-5") || has("opus.5") || has("opus 5") {
            return Ok(val_of_str("claude-opus-5"));
        }
        if has("4.8") || has("4-8") {
            return Ok(val_of_str("claude-opus-4.8"));
        }
        if has("4.7") || has("4-7") {
            return Ok(val_of_str("claude-opus-4.7"));
        }
        if has("4.5") || has("4-5") {
            return Ok(val_of_str("claude-opus-4.5"));
        }
        return Ok(val_of_str("claude-opus-4.6"));
    }
    if has("haiku") {
        return Ok(val_of_str(if has("5.5") || has("5-5") {
            "claude-haiku-5.5"
        } else {
            "claude-haiku-4.5"
        }));
    }
    if id_str == "auto" {
        return Ok(val_of_str("auto"));
    }
    if has("deepseek") {
        return Ok(val_of_str("deepseek-3.2"));
    }
    if has("glm") {
        return Ok(val_of_str("glm-5"));
    }
    if has("minimax") {
        return Ok(val_of_str(if has("2.5") || has("2-5") {
            "minimax-m2.5"
        } else {
            "minimax-m2.1"
        }));
    }
    if has("qwen") {
        return Ok(val_of_str("qwen3-coder-next"));
    }
    if has("kimi") {
        return Ok(val_of_str("kimi-k3"));
    }
    if has("gpt") {
        if has("terra") {
            return Ok(val_of_str("gpt-5.6-terra"));
        }
        if has("luna") {
            return Ok(val_of_str("gpt-5.6-luna"));
        }
        if has("sol") || has("5.6") || has("5-6") {
            return Ok(val_of_str("gpt-5.6-sol"));
        }
        return Ok(model.clone());
    }
    Ok(model.clone())
}

/// resolveKiroModel(model) -> {upstream, agentic, thinking}
fn kiro_resolve_model(model: &Value) -> Result<Value, String> {
    let mut upstream = model.clone();
    let mut agentic = false;
    let mut thinking = false;
    if js_typeof(&upstream) == "string"
        && otk_units_ends_with(&string_units_of(&upstream), KIRO_AGENTIC_SUFFIX)
    {
        agentic = true;
        let u = string_units_of(&upstream);
        upstream = val_of(&u[..u.len() - KIRO_AGENTIC_SUFFIX.len()]);
    }
    if js_typeof(&upstream) == "string"
        && otk_units_ends_with(&string_units_of(&upstream), KIRO_THINKING_SUFFIX)
    {
        thinking = true;
        let u = string_units_of(&upstream);
        upstream = val_of(&u[..u.len() - KIRO_THINKING_SUFFIX.len()]);
    }
    let resolved = kiro_normalize_upstream_model_id(&upstream)?;
    let mut out = Map::new();
    js_set(&mut out, "upstream", resolved);
    js_set(&mut out, "agentic", Value::Bool(agentic));
    js_set(&mut out, "thinking", Value::Bool(thinking));
    Ok(Value::Object(out))
}

/// resolveKiroModelIntent(model)
fn kiro_resolve_model_intent(model: &Value) -> Result<Value, String> {
    let parsed = concerns::parse_suffix(model.clone())?;
    let clean_model = js_prop_read(&parsed, "cleanModel")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let override_v = js_prop_read(&parsed, "override")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let resolved = kiro_resolve_model(&clean_model)?;
    let mut out = Map::new();
    js_set(&mut out, "model", clean_model);
    for k in ["upstream", "agentic", "thinking"] {
        if let Some(v) = js_prop_read(&resolved, k)? {
            js_set(&mut out, k, v.clone());
        }
    }
    js_set(&mut out, "thinkingOverride", override_v);
    Ok(Value::Object(out))
}

/// applyKiroThinkingOverride(body, override)
fn kiro_apply_thinking_override(body: &Value, override_v: &Value) -> Result<Value, String> {
    if !js_truthy(override_v) {
        return Ok(body.clone());
    }
    let mut next = otk_spread(body)?;
    let mode = js_prop_read(override_v, "mode")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if otk_is(&mode, "budget") {
        next.shift_remove("output_config");
        next.shift_remove("reasoning_effort");
        next.shift_remove("reasoning");
        let budget = js_prop_read(override_v, "budget")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let mut thinking = Map::new();
        js_set(&mut thinking, "type", val_of_str("enabled"));
        js_set(&mut thinking, "budget_tokens", budget);
        next.insert("thinking".to_string(), Value::Object(thinking));
        return Ok(Value::Object(next));
    }
    let oc_raw = js_prop_read(body, "output_config")?;
    let oc_base = match oc_raw {
        Some(v) if js_truthy(v) => v.clone(),
        _ => json!({}),
    };
    let mut oc = otk_spread(&oc_base)?;
    let effort = if otk_is(&mode, "level") {
        js_prop_read(override_v, "level")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined)
    } else {
        mode.clone()
    };
    oc.insert("effort".to_string(), effort);
    next.insert("output_config".to_string(), Value::Object(oc));
    Ok(Value::Object(next))
}

/// buildThinkingSystemPrefix(budget)
fn kiro_build_thinking_system_prefix(budget: &Value) -> Result<Value, String> {
    let n = js_to_number(budget);
    let v = if n == 0.0 || n.is_nan() {
        KIRO_THINKING_BUDGET_DEFAULT
    } else {
        n
    };
    // v is never NaN here (n==NaN took the default branch), so clamp == min().max()
    // and preserves the JS `Math.min(32000, Math.max(1, v))` semantics.
    let safe = v.clamp(1.0, 32000.0);
    Ok(val_of_str(&format!(
        "<thinking_mode>enabled</thinking_mode>\n<max_thinking_length>{}</max_thinking_length>",
        js_values::js::number_to_string(safe)
    )))
}

/// pickHeader(headers, "anthropic-beta") — plain-object path (wire carries no
/// Headers instances; a `get` data prop is not a function).
fn kiro_pick_header<'a>(headers: &'a Value, name: &str) -> Result<Option<&'a Value>, String> {
    if loose_nullish(headers) || marker(headers).is_some() {
        return Ok(None);
    }
    let Value::Object(m) = headers else {
        return Ok(None);
    };
    let lower = name.to_lowercase();
    for key in js_own_keys_ordered(headers) {
        if key.to_lowercase() == lower {
            return Ok(m.get(&key));
        }
    }
    Ok(None)
}

/// containsTagInText(text)
fn kiro_tag_in_text(units: &[u16]) -> bool {
    if !otk_units_contains(units, "<thinking_mode>") {
        return false;
    }
    otk_units_contains(units, "<thinking_mode>enabled</thinking_mode>")
        || otk_units_contains(units, "<thinking_mode>interleaved</thinking_mode>")
}

/// containsThinkingModeTag(body) — `body?.` null-safe throughout.
fn kiro_contains_thinking_mode_tag(body: &Value) -> Result<bool, String> {
    let opt_prop = |v: &Value, k: &str| -> Result<Option<Value>, String> {
        if loose_nullish(v) {
            return Ok(None);
        }
        Ok(js_prop_read(v, k)?.cloned())
    };
    if let Some(Value::Array(msgs)) = opt_prop(body, "messages")? {
        for msg in &msgs {
            if !js_truthy(msg) {
                continue; // `if (!msg) continue`
            }
            let role = opt_prop(msg, "role")?;
            let is_sys_or_user = role
                .as_ref()
                .is_some_and(|r| otk_is(r, "system") || otk_is(r, "user"));
            if !is_sys_or_user {
                continue;
            }
            if let Some(c) = opt_prop(msg, "content")? {
                if js_typeof(&c) == "string" {
                    if kiro_tag_in_text(&string_units_of(&c)) {
                        return Ok(true);
                    }
                } else if let Value::Array(parts) = &c {
                    for part in parts {
                        // part?.text
                        let t = if loose_nullish(part) {
                            None
                        } else {
                            opt_prop(part, "text")?
                        };
                        if let Some(t) = t
                            && js_typeof(&t) == "string"
                            && kiro_tag_in_text(&string_units_of(&t))
                        {
                            return Ok(true);
                        }
                    }
                }
            }
        }
    }
    if let Some(sys) = opt_prop(body, "system")?
        && js_typeof(&sys) == "string"
        && kiro_tag_in_text(&string_units_of(&sys))
    {
        return Ok(true);
    }
    Ok(false)
}

/// resolveKiroThinkingBudget(body, headers, model) -> Null | number
fn kiro_resolve_thinking_budget(
    body: &Value,
    headers: &Value,
    model: &Value,
) -> Result<Value, String> {
    let cfg = concerns::extract_thinking(body.clone())?;
    if js_truthy(&cfg) {
        let mode = js_prop_read(&cfg, "mode")?.cloned().unwrap_or(Value::Null);
        if otk_is(&mode, "none") {
            return Ok(Value::Null);
        }
        if otk_is(&mode, "level") {
            let level = js_prop_read(&cfg, "level")?.cloned().unwrap_or(Value::Null);
            if otk_is(&level, "disabled") {
                return Ok(Value::Null);
            }
        }
        if otk_is(&mode, "budget") {
            return Ok(js_prop_read(&cfg, "budget")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined));
        }
        if otk_is(&mode, "level") {
            let level = js_prop_read(&cfg, "level")?.cloned().unwrap_or(Value::Null);
            let b = concerns::effort_to_budget(level)?;
            // `?? KIRO_THINKING_BUDGET_DEFAULT` — nullish (null|undefined)
            return Ok(if loose_nullish(&b) {
                js_values::js::number(KIRO_THINKING_BUDGET_DEFAULT)
            } else {
                b
            });
        }
        return Ok(js_values::js::number(KIRO_THINKING_BUDGET_DEFAULT));
    }

    if let Some(beta) = kiro_pick_header(headers, "anthropic-beta")?
        && js_typeof(beta) == "string"
    {
        let lowered = otk_lower_units(&string_units_of(beta));
        if otk_units_contains(&lowered, "interleaved-thinking") {
            return Ok(js_values::js::number(KIRO_THINKING_BUDGET_DEFAULT));
        }
    }

    if kiro_contains_thinking_mode_tag(body)? {
        return Ok(js_values::js::number(KIRO_THINKING_BUDGET_DEFAULT));
    }

    if js_typeof(model) == "string" {
        let lowered = otk_lower_units(&string_units_of(model));
        if !lowered.is_empty()
            && (otk_units_contains(&lowered, "thinking") || otk_units_contains(&lowered, "-reason"))
        {
            return Ok(js_values::js::number(KIRO_THINKING_BUDGET_DEFAULT));
        }
    }

    Ok(Value::Null)
}

// ── convertMessages ─────────────────────────────────────────────────────────

/// Deterministic uuidv4() replacement: per-invocation counter; `entropy.uuid`
/// is read lazily on first use (JS reads the property inside the closure).
struct OtkUuid {
    entropy: Value,
    count: u32,
    seed: Option<Value>,
}

impl OtkUuid {
    fn next(&mut self) -> Result<Value, String> {
        self.count += 1;
        if self.count > 1 {
            // `${entropy.uuid}-${n}` — template ToString of the seed
            if let Some(seed) = &self.seed {
                let mut u = js_to_string(seed)?;
                u.extend(u16s("-"));
                u.extend(u16s(&self.count.to_string()));
                return Ok(val_of(&u));
            }
        }
        if self.seed.is_none() {
            self.seed = Some(cc_read(&self.entropy, "uuid")?);
        }
        if self.count == 1 {
            return Ok(self.seed.clone().unwrap_or(Value::Null));
        }
        unreachable!()
    }
}

struct OtkConv {
    history: Vec<Value>,
    current_message: Value,
    pending_user: Vec<Value>,
    pending_assistant: Vec<Value>,
    pending_tool_results: Vec<Value>,
    pending_images: Vec<Value>,
    current_role: Value,
}

impl OtkConv {
    fn new() -> Self {
        Self {
            history: Vec::new(),
            current_message: Value::Null,
            pending_user: Vec::new(),
            pending_assistant: Vec::new(),
            pending_tool_results: Vec::new(),
            pending_images: Vec::new(),
            current_role: Value::Null,
        }
    }

    fn flush(&mut self) -> Result<(), String> {
        if otk_is(&self.current_role, ROLE_USER) {
            let joined = cc_join(&self.pending_user, "\n\n")?;
            let trimmed = js_trim_units(&joined);
            let content_str = val_of(&trimmed);
            let content = if string_units_of(&content_str).is_empty() {
                concerns::kiro_empty_user_content(json!(!self.pending_tool_results.is_empty()))?
            } else {
                content_str
            };
            let mut uim = Map::new();
            js_set(&mut uim, "content", content);
            js_set(&mut uim, "modelId", val_of_str(""));
            if !self.pending_images.is_empty() {
                js_set(
                    &mut uim,
                    "images",
                    Value::Array(self.pending_images.clone()),
                );
            }
            if !self.pending_tool_results.is_empty() {
                let mut ctx = Map::new();
                js_set(
                    &mut ctx,
                    "toolResults",
                    Value::Array(self.pending_tool_results.clone()),
                );
                js_set(&mut uim, "userInputMessageContext", Value::Object(ctx));
            }
            let mut msg = Map::new();
            js_set(&mut msg, "userInputMessage", Value::Object(uim));
            let user_msg = Value::Object(msg);
            self.history.push(user_msg.clone());
            self.current_message = user_msg;
            self.pending_user = Vec::new();
            self.pending_tool_results = Vec::new();
            self.pending_images = Vec::new();
        } else if otk_is(&self.current_role, ROLE_ASSISTANT) {
            let joined = cc_join(&self.pending_assistant, "\n\n")?;
            let trimmed = js_trim_units(&joined);
            let content_str = val_of(&trimmed);
            let content = if string_units_of(&content_str).is_empty() {
                val_of_str("...")
            } else {
                content_str
            };
            let mut arm = Map::new();
            js_set(&mut arm, "content", content);
            let mut msg = Map::new();
            js_set(&mut msg, "assistantResponseMessage", Value::Object(arm));
            self.history.push(Value::Object(msg));
            self.pending_assistant = Vec::new();
        }
        Ok(())
    }
}

/// Mutable `v[key]` read for the `lastMsg.assistantResponseMessage` write.
fn js_prop_read_mut<'a>(v: &'a mut Value, key: &str) -> Result<Option<&'a mut Value>, String> {
    match js_typeof(v) {
        "undefined" => Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{key}')"
        )),
        "object" if v == &Value::Null => Err(format!(
            "TypeError: Cannot read properties of null (reading '{key}')"
        )),
        "object" => {
            if let Value::Object(m) = v {
                Ok(m.get_mut(key))
            } else {
                Ok(None)
            }
        }
        _ => Ok(None),
    }
}

/// convertMessages(messages, model, uuid) -> {history, currentMessage}
fn otk_convert_messages(
    messages: &Value,
    model: &Value,
    uuid: &mut OtkUuid,
) -> Result<Value, String> {
    let mut conv = OtkConv::new();
    let total = otk_length_f64(messages)?;
    let mut i = 0usize;
    while (i as f64) < total {
        let msg = otk_index_get(messages, i)?;
        i += 1;
        let role = js_prop_read(&msg, "role")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let mut role = role;
        let was_system = otk_is(&role, ROLE_SYSTEM);
        if otk_is(&role, ROLE_SYSTEM) || otk_is(&role, ROLE_TOOL) {
            role = val_of_str(ROLE_USER);
        }
        if otk_ne(&role, &conv.current_role) && conv.current_role != Value::Null {
            conv.flush()?;
        }
        conv.current_role = role.clone();

        if otk_is(&role, ROLE_USER) {
            let mut content = val_of_str("");
            let mcontent = js_prop_read(&msg, "content")?.cloned();
            if let Some(c) = &mcontent {
                if js_typeof(c) == "string" {
                    content = c.clone();
                } else if let Value::Array(parts) = c {
                    let mut text_parts: Vec<Value> = Vec::new();
                    for part in parts {
                        let ptype = js_prop_read(part, "type")?;
                        let ptext = js_prop_read(part, "text")?;
                        // `c.type === "text" || c.text`
                        if ptype.is_some_and(|t| otk_is(t, OPENAI_TEXT))
                            || ptext.is_some_and(js_truthy)
                        {
                            let pushed = match ptext {
                                Some(t) if js_truthy(t) => t.clone(),
                                _ => val_of_str(""),
                            };
                            text_parts.push(pushed);
                        } else if ptype.is_some_and(|t| otk_is(t, OPENAI_IMAGE_URL)) {
                            // c.image_url?.url || ""
                            let iu = js_prop_read(part, "image_url")?;
                            let url = match iu {
                                Some(v) if !loose_nullish(v) => js_prop_read(v, "url")?
                                    .cloned()
                                    .unwrap_or_else(js_values::js::undefined),
                                _ => js_values::js::undefined(),
                            };
                            let url = cc_or(url, val_of_str(""));
                            let parsed = concerns::parse_data_uri(url.clone())?;
                            if js_typeof(&parsed) == "object" && !parsed.is_null() {
                                let mime = js_prop_read(&parsed, "mimeType")?
                                    .cloned()
                                    .unwrap_or_else(js_values::js::undefined);
                                let sp = otk_split_slash(&string_units_of(&mime));
                                let fmt = if sp.len() > 1 {
                                    cc_or(val_of(&sp[1]), mime.clone())
                                } else {
                                    mime.clone()
                                };
                                let bytes = js_prop_read(&parsed, "base64")?
                                    .cloned()
                                    .unwrap_or_else(js_values::js::undefined);
                                let mut source = Map::new();
                                js_set(&mut source, "bytes", bytes);
                                let mut img = Map::new();
                                js_set(&mut img, "format", fmt);
                                js_set(&mut img, "source", Value::Object(source));
                                conv.pending_images.push(Value::Object(img));
                            } else {
                                if js_typeof(&url) != "string" {
                                    return Err(
                                        "TypeError: url.startsWith is not a function".to_string()
                                    );
                                }
                                let u = string_units_of(&url);
                                if otk_units_starts_with(&u, "http://")
                                    || otk_units_starts_with(&u, "https://")
                                {
                                    let mut s = u16s("[Image: ");
                                    s.extend(u.iter().copied());
                                    s.extend(u16s("]"));
                                    text_parts.push(val_of(&s));
                                }
                            }
                        } else if ptype.is_some_and(|t| otk_is(t, CLAUDE_IMAGE)) {
                            let src = js_prop_read(part, "source")?;
                            let src_ok = match src {
                                Some(s) if !loose_nullish(s) => {
                                    let st = js_prop_read(s, "type")?;
                                    let sd = js_prop_read(s, "data")?;
                                    st.is_some_and(|t| otk_is(t, "base64"))
                                        && sd.is_some_and(js_truthy)
                                }
                                _ => false,
                            };
                            if src_ok {
                                let s = src.unwrap();
                                let media = cc_or(
                                    js_prop_read(s, "media_type")?
                                        .cloned()
                                        .unwrap_or_else(js_values::js::undefined),
                                    val_of_str(DEFAULT_IMAGE_MIME),
                                );
                                if js_typeof(&media) != "string" {
                                    return Err(
                                        "TypeError: mediaType.split is not a function".to_string()
                                    );
                                }
                                let sp = otk_split_slash(&string_units_of(&media));
                                let fmt = if sp.len() > 1 {
                                    cc_or(val_of(&sp[1]), media.clone())
                                } else {
                                    media.clone()
                                };
                                let data = js_prop_read(s, "data")?
                                    .cloned()
                                    .unwrap_or_else(js_values::js::undefined);
                                let mut source = Map::new();
                                js_set(&mut source, "bytes", data);
                                let mut img = Map::new();
                                js_set(&mut img, "format", fmt);
                                js_set(&mut img, "source", Value::Object(source));
                                conv.pending_images.push(Value::Object(img));
                            }
                        }
                    }
                    content = val_of(&cc_join(&text_parts, "\n")?);

                    // tool_result blocks (msg.content.filter(...))
                    if let Some(Value::Array(arr)) = &mcontent {
                        for block in arr {
                            let bt = js_prop_read(block, "type")?;
                            if !bt.is_some_and(|t| otk_is(t, CLAUDE_TOOL_RESULT)) {
                                continue;
                            }
                            let bcontent = js_prop_read(block, "content")?;
                            let text = match bcontent {
                                Some(Value::Array(parts)) => {
                                    let mut pieces: Vec<Value> = Vec::new();
                                    for p in parts {
                                        let pt = js_prop_read(p, "text")?;
                                        pieces.push(cc_or(
                                            pt.cloned().unwrap_or_else(js_values::js::undefined),
                                            val_of_str(""),
                                        ));
                                    }
                                    val_of(&cc_join(&pieces, "\n")?)
                                }
                                Some(v) if js_typeof(v) == "string" => v.clone(),
                                _ => val_of_str(""),
                            };
                            let tuid = js_prop_read(block, "tool_use_id")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            let is_err = js_prop_read(block, "is_error")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            let status = if js_truthy(&is_err) {
                                val_of_str("error")
                            } else {
                                val_of_str("success")
                            };
                            let mut trc = Map::new();
                            js_set(&mut trc, "text", text);
                            let mut tr = Map::new();
                            js_set(&mut tr, "toolUseId", tuid);
                            js_set(&mut tr, "status", status);
                            js_set(&mut tr, "content", Value::Array(vec![Value::Object(trc)]));
                            conv.pending_tool_results.push(Value::Object(tr));
                        }
                    }
                }
            }

            let orig_role = js_prop_read(&msg, "role")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            if otk_is(&orig_role, ROLE_TOOL) {
                let tc = js_prop_read(&msg, "content")?;
                let tool_content = match tc {
                    Some(v) if js_typeof(v) == "string" => v.clone(),
                    _ => val_of_str(""),
                };
                let tuid = js_prop_read(&msg, "tool_call_id")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let is_err = js_prop_read(&msg, "is_error")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let st = js_prop_read(&msg, "status")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let status_is_error = Value::Bool(otk_is(&st, "error"));
                let err_or = cc_or(is_err, status_is_error);
                let status = if js_truthy(&err_or) {
                    val_of_str("error")
                } else {
                    val_of_str("success")
                };
                let mut trc = Map::new();
                js_set(&mut trc, "text", tool_content);
                let mut tr = Map::new();
                js_set(&mut tr, "toolUseId", tuid);
                js_set(&mut tr, "status", status);
                js_set(&mut tr, "content", Value::Array(vec![Value::Object(trc)]));
                conv.pending_tool_results.push(Value::Object(tr));
            } else if js_truthy(&content) {
                let pushed = if was_system {
                    let mut s = u16s("<instructions>\n");
                    s.extend(string_units_of(&content));
                    s.extend(u16s("\n</instructions>"));
                    val_of(&s)
                } else {
                    content
                };
                conv.pending_user.push(pushed);
            }
        } else if otk_is(&role, ROLE_ASSISTANT) {
            let mut text_content = val_of_str("");
            let mut tool_use_blocks: Vec<Value> = Vec::new();
            let mcontent = js_prop_read(&msg, "content")?;
            if let Some(Value::Array(cblocks)) = &mcontent {
                let mut text_blocks: Vec<Value> = Vec::new();
                for b in cblocks {
                    let bt = js_prop_read(b, "type")?;
                    if bt.is_some_and(|t| otk_is(t, OPENAI_TEXT)) {
                        text_blocks.push(b.clone());
                    } else if bt.is_some_and(|t| otk_is(t, CLAUDE_TOOL_USE)) {
                        tool_use_blocks.push(b.clone());
                    }
                }
                let texts: Vec<Value> = text_blocks
                    .iter()
                    .map(|b| {
                        Ok(js_prop_read(b, "text")?
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined))
                    })
                    .collect::<Result<_, String>>()?;
                text_content = val_of(&js_trim_units(&cc_join(&texts, "\n")?));
            } else if let Some(c) = &mcontent
                && js_typeof(c) == "string"
            {
                text_content = val_of(&js_trim_units(&string_units_of(c)));
            }

            enum ToolUses {
                Blocks(Vec<Value>),
                Raw(Value),
            }
            let tcs = js_prop_read(&msg, "tool_calls")?;
            let tool_uses_v = match tcs {
                Some(tc) if js_truthy(tc) && otk_length_gt0(tc)? => ToolUses::Raw(tc.clone()),
                _ => ToolUses::Blocks(tool_use_blocks),
            };

            if js_truthy(&text_content) {
                conv.pending_assistant.push(text_content);
            }

            let tu_len = match &tool_uses_v {
                ToolUses::Blocks(b) => b.len() as f64,
                ToolUses::Raw(r) => otk_length_f64(r)?,
            };
            if tu_len > 0.0 {
                conv.flush()?;
                if let Some(last) = conv.history.last_mut() {
                    let arm = js_prop_read_mut(last, "assistantResponseMessage")?;
                    if let Some(arm_v) = arm
                        && js_truthy(arm_v)
                        && let Value::Object(arm_obj) = &mut *arm_v
                    {
                        let items: Vec<Value> = match &tool_uses_v {
                            ToolUses::Blocks(b) => b.clone(),
                            ToolUses::Raw(r) => match r {
                                Value::Array(a) => a.clone(),
                                _ => {
                                    return Err(
                                        "TypeError: toolUses.map is not a function".to_string()
                                    );
                                }
                            },
                        };
                        let mut mapped: Vec<Value> = Vec::new();
                        for tc in &items {
                            let f = js_prop_read(tc, "function")?;
                            if let Some(fv) = f
                                && js_truthy(fv)
                            {
                                let id = js_prop_read(tc, "id")?
                                    .cloned()
                                    .unwrap_or_else(js_values::js::undefined);
                                let tool_use_id = if js_truthy(&id) { id } else { uuid.next()? };
                                let name = js_prop_read(fv, "name")?
                                    .cloned()
                                    .unwrap_or_else(js_values::js::undefined);
                                let args = js_prop_read(fv, "arguments")?
                                    .cloned()
                                    .unwrap_or_else(js_values::js::undefined);
                                let input = otk_safe_json_parse(&args, &json!({}))?;
                                let mut o = Map::new();
                                js_set(&mut o, "toolUseId", tool_use_id);
                                js_set(&mut o, "name", name);
                                js_set(&mut o, "input", input);
                                mapped.push(Value::Object(o));
                            } else {
                                let id = js_prop_read(tc, "id")?
                                    .cloned()
                                    .unwrap_or_else(js_values::js::undefined);
                                let tool_use_id = if js_truthy(&id) { id } else { uuid.next()? };
                                let name = js_prop_read(tc, "name")?
                                    .cloned()
                                    .unwrap_or_else(js_values::js::undefined);
                                let input = cc_or(
                                    js_prop_read(tc, "input")?
                                        .cloned()
                                        .unwrap_or_else(js_values::js::undefined),
                                    json!({}),
                                );
                                let mut o = Map::new();
                                js_set(&mut o, "toolUseId", tool_use_id);
                                js_set(&mut o, "name", name);
                                js_set(&mut o, "input", input);
                                mapped.push(Value::Object(o));
                            }
                        }
                        arm_obj.insert("toolUses".to_string(), Value::Array(mapped));
                    }
                }
                conv.current_role = Value::Null;
            }
        }
    }

    if conv.current_role != Value::Null {
        conv.flush()?;
    }

    // Pop last userInputMessage as currentMessage
    for idx in (0..conv.history.len()).rev() {
        let has_uim = js_prop_read(&conv.history[idx], "userInputMessage")?.is_some_and(js_truthy);
        if has_uim {
            conv.current_message = conv.history.remove(idx);
            break;
        }
    }

    // Cleanup history for Kiro API compatibility
    for item in conv.history.iter_mut() {
        let uim = match js_prop_read(item, "userInputMessage")? {
            Some(v) => v.clone(),
            None => continue,
        };
        if !js_truthy(&uim) {
            continue;
        }
        // delete empty userInputMessageContext
        let ctx = js_prop_read(&uim, "userInputMessageContext")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if js_truthy(&ctx) {
            let keys_empty = match js_typeof(&ctx) {
                "object" => match &ctx {
                    Value::Object(m) => m.is_empty(),
                    Value::Array(a) => a.is_empty(),
                    _ => false, // markers/Date-like keep their marker key
                },
                "string" => string_units_of(&ctx).is_empty(),
                "number" | "boolean" | "bigint" => true, // Object.keys -> []
                _ => false,
            };
            if keys_empty
                && let Value::Object(um) = item
                && let Some(Value::Object(ui)) = um.get_mut("userInputMessage")
            {
                ui.shift_remove("userInputMessageContext");
            }
        }
        // !item.userInputMessage.modelId -> model
        let mid = js_prop_read(&uim, "modelId")?.cloned();
        let mid_falsy = match mid {
            None => true,
            Some(m) => !js_truthy(&m),
        };
        if mid_falsy
            && let Value::Object(um) = item
            && let Some(Value::Object(ui)) = um.get_mut("userInputMessage")
        {
            ui.insert("modelId".to_string(), model.clone());
        }
    }

    // Merge consecutive user messages
    let mut merged: Vec<Value> = Vec::new();
    for current in conv.history {
        let cur_uim = js_prop_read(&current, "userInputMessage")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let merge = js_truthy(&cur_uim)
            && match merged.last() {
                Some(p) => js_prop_read(p, "userInputMessage")?.is_some_and(js_truthy),
                None => false,
            };
        if merge {
            // INFALLIBLE: `merge` requires `merged.last()` to be Some above.
            let prev = merged.last_mut().unwrap();
            // prev.userInputMessage.content += "\n\n" + current...content
            let prev_content = js_prop_read(prev, "userInputMessage")?
                .and_then(|u| js_prop_read(u, "content").ok().flatten())
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let cur_content = js_prop_read(&cur_uim, "userInputMessageContext") // placeholder
                ;
            let _ = cur_content;
            let cur_content = js_prop_read(&cur_uim, "content")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let mut units = js_to_string(&prev_content)?;
            units.extend(u16s("\n\n"));
            units.extend(js_to_string(&cur_content)?);
            let new_content = val_of(&units);
            // ctx merge — read prevCtx fresh, merge, write back once
            let prev_ctx = js_prop_read(prev, "userInputMessage")?
                .and_then(|u| js_prop_read(u, "userInputMessageContext").ok().flatten())
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let cur_ctx = js_prop_read(&cur_uim, "userInputMessageContext")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let mut new_ctx: Option<Value> = None;
            if js_truthy(&cur_ctx) {
                if !js_truthy(&prev_ctx) {
                    new_ctx = Some(cur_ctx);
                } else {
                    let mut ctx_obj = prev_ctx.clone();
                    for key in ["toolResults", "tools"] {
                        let cur_list = js_prop_read(&cur_ctx, key)?;
                        let has = match cur_list {
                            Some(v) => otk_length_gt0(v)?,
                            None => false,
                        };
                        if has {
                            let cur_v = cur_list.unwrap();
                            let cur_items = match cur_v {
                                Value::Array(a) => a.clone(),
                                v => cc_iterate(v, "curCtx.list")?,
                            };
                            let prev_list = js_prop_read(&prev_ctx, key)?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            let mut combined = if js_truthy(&prev_list) {
                                match &prev_list {
                                    Value::Array(a) => a.clone(),
                                    v => cc_iterate(v, "prevCtx.list")?,
                                }
                            } else {
                                Vec::new()
                            };
                            combined.extend(cur_items);
                            if let Value::Object(cm) = &mut ctx_obj {
                                cm.insert(key.to_string(), Value::Array(combined));
                            }
                        }
                    }
                    new_ctx = Some(ctx_obj);
                }
            }
            // write content + ctx back into prev.userInputMessage
            if let Value::Object(um) = prev
                && let Some(Value::Object(ui)) = um.get_mut("userInputMessage")
            {
                ui.insert("content".to_string(), new_content);
                if let Some(nc) = new_ctx {
                    ui.insert("userInputMessageContext".to_string(), nc);
                }
            }
        } else {
            merged.push(current);
        }
    }

    if conv.current_message == Value::Null {
        let mut uim = Map::new();
        js_set(&mut uim, "content", val_of_str(""));
        js_set(&mut uim, "modelId", model.clone());
        let mut msg = Map::new();
        js_set(&mut msg, "userInputMessage", Value::Object(uim));
        conv.current_message = Value::Object(msg);
    }

    let mut out = Map::new();
    js_set(&mut out, "history", Value::Array(merged));
    js_set(&mut out, "currentMessage", conv.current_message);
    Ok(Value::Object(out))
}

// ── openaiToKiroRequest ─────────────────────────────────────────────────────

/// new Date(v).toISOString() — ms-epoch -> full ISO-8601 with milliseconds.
fn otk_iso_string(now: &Value) -> Result<String, String> {
    let ms = match js_typeof(now) {
        "number" => js_to_number(now),
        "bigint" => {
            return Err("TypeError: Cannot convert a BigInt value to a number".to_string());
        }
        "string" => f64::NAN, // Date.parse approximation (numeric strings -> NaN)
        "boolean" => {
            if now == &Value::Bool(true) {
                1.0
            } else {
                0.0
            }
        }
        "undefined" => f64::NAN,
        "object" => {
            if now == &Value::Null {
                0.0
            } else {
                date_ms(now).unwrap_or(f64::NAN)
            }
        }
        _ => f64::NAN,
    };
    if !ms.is_finite() || ms.abs() > 8.64e15 {
        return Err("RangeError: Invalid time value".to_string());
    }
    // ECMAScript TimeClip: ToIntegerOrInfinity (truncate toward zero) applies
    // to the WHOLE ms value before day/time decomposition — new Date(1.5) is
    // ...00.001Z and new Date(-1.5) is 1969-12-31T23:59:59.999Z.
    let ms = ms.trunc();
    let days = (ms / 86_400_000.0).floor() as i64;
    let rem = ms - (days as f64) * 86_400_000.0;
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
    let millis = (rem - secs as f64 * 1000.0) as i64;
    let hour = secs / 3600;
    let minute = (secs % 3600) / 60;
    let sec = secs % 60;
    let ystr = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else if year < 0 {
        format!("-{:06}", -year)
    } else {
        format!("+{year:06}")
    };
    Ok(format!(
        "{ystr}-{m:02}-{d:02}T{hour:02}:{minute:02}:{sec:02}.{millis:03}Z"
    ))
}

/// `[a, b].filter(Boolean).join("\n\n")`.
fn cc_join_filtered(parts: &[Value], sep: &str) -> Result<Vec<u16>, String> {
    let kept: Vec<Value> = parts.iter().filter(|p| js_truthy(p)).cloned().collect();
    cc_join(&kept, sep)
}

pub fn openai_to_kiro_request_value(
    model: Value,
    body: Value,
    stream: Value,
    credentials: Value,
    entropy: Value,
) -> Result<Value, String> {
    let _ = &stream; // unused by the source

    let mut uuid = OtkUuid {
        entropy: entropy.clone(),
        count: 0,
        seed: None,
    };

    let messages = cc_or(cc_read(&body, "messages")?, json!([]));
    let tools = cc_or(cc_read(&body, "tools")?, json!([]));
    let temperature = cc_read(&body, "temperature")?;
    let top_p = cc_read(&body, "top_p")?;

    let model_intent = kiro_resolve_model_intent(&model)?;
    let intent_get = |k: &str| -> Result<Value, String> {
        Ok(js_prop_read(&model_intent, k)?
            .cloned()
            .unwrap_or_else(js_values::js::undefined))
    };
    let upstream_model = intent_get("upstream")?;
    let agentic = intent_get("agentic")?;
    let intent_model = intent_get("model")?;
    let thinking_override = intent_get("thinkingOverride")?;

    let thinking_body = kiro_apply_thinking_override(&body, &thinking_override)?;
    let raw_headers = cc_opt_read(&credentials, "rawHeaders")?;
    let thinking_budget =
        kiro_resolve_thinking_budget(&thinking_body, &raw_headers, &intent_model)?;
    let additional_fields =
        kiro_build_additional_fields_for_model(&thinking_body, &upstream_model)?;
    let uses_native_gpt = kiro_uses_native_gpt_effort(&thinking_body, &upstream_model)?;

    let specs_out = concerns::normalize_kiro_tool_specs(tools)?;
    let tool_specs = js_prop_read(&specs_out, "specs")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let name_map = js_prop_read(&specs_out, "nameMap")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);

    let conv = otk_convert_messages(&messages, &upstream_model, &mut uuid)?;
    let conv_get = |k: &str| -> Result<Value, String> {
        Ok(js_prop_read(&conv, k)?
            .cloned()
            .unwrap_or_else(js_values::js::undefined))
    };
    let history = conv_get("history")?;
    let current_message = conv_get("currentMessage")?;

    let psd = cc_opt_read(&credentials, "providerSpecificData")?;
    let auth_method = cc_opt_read(&psd, "authMethod")?;
    let psd_profile = cc_opt_read(&psd, "profileArn")?;
    let account_bound = otk_is(&auth_method, "api_key")
        || otk_is(&auth_method, "idc")
        || otk_is(&auth_method, "external_idp");
    let profile_arn = if account_bound {
        cc_or(psd_profile.clone(), val_of_str(""))
    } else {
        cc_or(
            psd_profile.clone(),
            kiro_resolve_default_profile_arn(&auth_method),
        )
    };

    let enow = cc_read(&entropy, "now")?;
    let timestamp = otk_iso_string(&enow)?;

    let mut system_prompt_parts: Vec<Value> = Vec::new();
    if thinking_budget != Value::Null && !uses_native_gpt {
        system_prompt_parts.push(kiro_build_thinking_system_prefix(&thinking_budget)?);
    }
    if js_truthy(&agentic) {
        system_prompt_parts.push(val_of_str(KIRO_AGENTIC_SYSTEM_PROMPT));
    }
    let system_prompt = val_of(&cc_join_filtered(&system_prompt_parts, "\n\n")?);
    let current_time_context = val_of(&{
        let mut u = u16s("[Context: Current time is ");
        u.extend(u16s(&timestamp));
        u.extend(u16s("]"));
        u
    });
    let mut prefix_parts: Vec<Value> = Vec::new();
    if js_truthy(&system_prompt) {
        prefix_parts.push(system_prompt.clone());
    }
    prefix_parts.push(current_time_context.clone());
    let content_prefix = val_of(&cc_join(&prefix_parts, "\n\n")?);

    let connection_id = cc_opt_read(&credentials, "connectionId")?;
    let session_identity = session_mgr::resolve_session_identity(&json!({
        "headers": raw_headers,
        "body": body,
        "connectionId": connection_id,
        "scope": "kiro",
    }))?;
    let conversation_id = js_prop_read(&session_identity, "sessionId")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    // resolveContinuationId({sessionId, connectionId, scope:"kiro", ephemeral})
    // — computed in the source but its result is never read; skipped (dead
    // code, no output effect).

    let replay = kiro_replay::apply_kiro_session_replay(&json!({
        "conversationId": conversation_id,
        "connectionId": connection_id,
        "modelId": upstream_model,
        "systemPrompt": system_prompt,
        "contentPrefix": content_prefix,
        "currentContentPrefix": current_time_context,
        "history": history,
        "currentMessage": current_message,
    }))?;
    let replay_get = |k: &str| -> Result<Value, String> {
        Ok(js_prop_read(&replay, k)?
            .cloned()
            .unwrap_or_else(js_values::js::undefined))
    };
    let replay_history = replay_get("history")?;
    let replay_current = replay_get("currentMessage")?;

    let canonical = concerns::canonicalize_kiro_conversation(json!({
        "history": replay_history,
        "currentMessage": replay_current,
        "modelId": upstream_model,
        "toolSpecs": tool_specs,
        "nameMap": name_map.clone(),
    }))?;
    let canonical_get = |k: &str| -> Result<Value, String> {
        Ok(js_prop_read(&canonical, k)?
            .cloned()
            .unwrap_or_else(js_values::js::undefined))
    };
    let canonical_valid = canonical_get("valid")?;
    if !js_truthy(&canonical_valid) {
        let errors = canonical_get("errors")?;
        let errors_joined = if js_truthy(&errors) {
            match &errors {
                Value::Array(_) => val_of(&cc_join(
                    errors.as_array().map(Vec::as_slice).unwrap_or(&[]),
                    ", ",
                )?),
                _ => {
                    return Err(
                        "TypeError: (canonical.errors || []).join is not a function".to_string()
                    );
                }
            }
        } else {
            val_of_str("")
        };
        let errors_units = string_units_of(&errors_joined);
        let errors_str = if errors_units.is_empty() {
            val_of_str("unknown")
        } else {
            errors_joined
        };
        let ch = canonical_get("history")?;
        let hist_for_len = cc_or(ch, json!([]));
        let hist_len = otk_length_f64(&hist_for_len)?;
        let turns = hist_len + 1.0;
        eprintln!(
            "[Kiro] refusing invalid conversation (openai → kiro): {} | turns={}",
            units_str(&string_units_of(&errors_str)),
            js_values::js::number_to_string(turns)
        );
        return Ok(Value::Null);
    }
    let canon_current = canonical_get("currentMessage")?;
    let replay_current_uim = js_prop_read(&canon_current, "userInputMessage")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let rc_content = cc_or(
        js_prop_read(&replay_current_uim, "content")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined),
        val_of_str(""),
    );
    let canon_history = canonical_get("history")?;

    let mut uim = Map::new();
    js_set(&mut uim, "content", rc_content);
    js_set(&mut uim, "modelId", upstream_model.clone());
    js_set(&mut uim, "origin", val_of_str("AI_EDITOR"));
    let rc_images = js_prop_read(&replay_current_uim, "images")?;
    if let Some(v) = rc_images
        && otk_length_gt0(v)?
    {
        js_set(&mut uim, "images", v.clone());
    }
    if let Some(c) = js_prop_read(&replay_current_uim, "userInputMessageContext")?
        && js_truthy(c)
    {
        js_set(&mut uim, "userInputMessageContext", c.clone());
    }
    let mut cur_msg = Map::new();
    js_set(&mut cur_msg, "userInputMessage", Value::Object(uim));
    let mut conv_state = Map::new();
    js_set(&mut conv_state, "chatTriggerType", val_of_str("MANUAL"));
    js_set(&mut conv_state, "conversationId", conversation_id);
    js_set(&mut conv_state, "currentMessage", Value::Object(cur_msg));
    js_set(&mut conv_state, "history", canon_history);
    let mut payload = Map::new();
    js_set(&mut payload, "conversationState", Value::Object(conv_state));

    if js_truthy(&profile_arn) {
        js_set(&mut payload, "profileArn", profile_arn);
    }
    if js_truthy(&additional_fields) {
        js_set(
            &mut payload,
            "additionalModelRequestFields",
            additional_fields,
        );
    }

    // maxTokens(32000) is always truthy -> inferenceConfig always present
    let mut inf = Map::new();
    js_set(&mut inf, "maxTokens", js_values::js::number(32000.0));
    if !js_values::js::is_undefined(&temperature) {
        js_set(&mut inf, "temperature", temperature);
    }
    if !js_values::js::is_undefined(&top_p) {
        js_set(&mut inf, "topP", top_p);
    }
    js_set(&mut payload, "inferenceConfig", Value::Object(inf));

    js_set(&mut payload, "__kiroUpstreamModel", upstream_model);

    // restoredToolNames: nameMap $map pairs [original, sanitized]
    let mut restored: Vec<(Value, Value)> = Vec::new();
    if let Some(pairs) = mark(&name_map, "$map").and_then(|p| p.as_array()) {
        for pair in pairs {
            if let Value::Array(kv) = pair
                && kv.len() == 2
            {
                let (original, sanitized) = (&kv[0], &kv[1]);
                if otk_ne(original, sanitized) {
                    let found = restored.iter_mut().find(|(k, _)| {
                        js_typeof(k) == js_typeof(sanitized)
                            && match js_typeof(k) {
                                "string" => string_units_of(k) == string_units_of(sanitized),
                                "number" => {
                                    let (a, b) = (js_to_number(k), js_to_number(sanitized));
                                    a == b || (a.is_nan() && b.is_nan())
                                }
                                _ => otk_strict_eq(k, sanitized),
                            }
                    });
                    if let Some(slot) = found {
                        slot.1 = original.clone();
                    } else {
                        restored.push((sanitized.clone(), original.clone()));
                    }
                }
            }
        }
    }
    if !restored.is_empty() {
        let pairs: Vec<Value> = restored
            .iter()
            .map(|(k, v)| json!([k.clone(), v.clone()]))
            .collect();
        js_set(&mut payload, "_toolNameMap", json!({ "$map": pairs }));
    }

    Ok(Value::Object(payload))
}

// ── shared small helpers (from the commandcode toolkit domain head) ────────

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

/// Typed wrapper over the `openai_to_kiro_request_value` engine (former micro-crate lib API).
pub fn openai_to_kiro_request(
    model: &Value,
    body: &Value,
    stream: &Value,
    credentials: &Value,
    entropy: &Value,
) -> Result<Value, String> {
    openai_to_kiro_request_value(
        model.clone(),
        body.clone(),
        stream.clone(),
        credentials.clone(),
        entropy.clone(),
    )
}
