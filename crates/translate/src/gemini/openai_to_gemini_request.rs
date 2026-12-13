#![forbid(unsafe_code)]

//! OpenAI → Gemini / Gemini-CLI / Antigravity request translation. Concerns calls rewired to `crate::shared::concerns_engine`; the Claude-for-Antigravity step calls the in-crate `openai::openai_to_claude_request` engine; provider-capabilities / session-manager stay path deps.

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

// ── openai-to-gemini request domain ──────────────────────────────────────────
// request/openai-to-gemini.js — openaiToGeminiBase + the three registered
// exports. Staged contract adds trailing `entropy` (see module docstring).

use crate::shared::concerns_engine as concerns;
use openproxy_core::session as session_mgr;
use openproxy_providers::registry_capabilities as caps;

const OTG_AG_SIGNATURE: &str = "EuwGCukGAXLI2nxwZIq54WWSoL/YN0P3TsDZ7zRnLi8g0S4aVr2HUGxvaHKySuY6HAVzcE0GPGjXrytLIldxthSvfxgUlJh6Qa9Z+Oj5QZBlYdg6HaJ6yuY5R7waE6rdwBsRf7Ft2j3DJ9rMi9qhWFqApewYtPhls3VHtuvND3l8Rm09+lbAXQs6KKWEWrxNLKTBkfpMgXhRERc/TQRMZu1twAablm6/Zk1tsYRvfWKLsNbeKF+CCojJdXJKvnR/8Ouuoa+Y2Ti20hcW7aZIIjZDFYPU//k6Ybmhg69J/imbFai2ckhfLaisqdDkdoIiBJScTOUvYqP6AE9d4MsydSC+UlhIMk4hoP76R8vUSCZRMkjOaDXstf/QoVZKbt94wyRZgAJ1G0BqI8L5ow86kLpA4wJEtxsRGymOE4bKUvApveBakYDNM9APkf+LbtbzWSseGjoZcSlycF9iN8Q2XNYKRrHbv3Lr5Y8JjdH/5y/6SHkNehTEZugaeGnSPSyCTWto1kQgHpxdWmhkLfJGNUGLmue7Mesj4TSms4J33mRpYVhNB/J333FCqIP0hr/E7BkkjEn7yZ4X7SQlh+xKPurapsnHRwiKmtsilmEFrnTE9iQr+pMr6M29qqFNv1tr5yumbaJw8JW9sB15tNsRv+dW6BjNanbsKz7HCgKUBc8tGy+7YuhXzAfViyRefcjK7eZW0Fbyt7AbybJTKz78W8NH7ye6LAwzOebXpeZ4D43fNIt8bKh26qgduSQv/7o+pAflkuqHZ99YWgHQ8h8OkZFi3eOiSYjsjhdZ/czWOdoPI/OnqIldzMPF5YlrKBLFX8VhRKVmqgsmWf5PHGulHhMkVlS+XG2UIseGy69ARa93D78Gsa+1n1kJr7EEB7Rh+27vUMxVYLdz1yMSvE5nalTAlg/ZeG8+XQ0cHuAI3KbQpHW2Q++RdXfm5JzD5WdJZUU+Zn8t8UUn85BH4RxZLeE0qJikgSsKoYVBc6YhiMjhPgkR95ReimY4Z0xCJdRo1gjexOFeODZMpQF6Yxnoic7IrdgsFA3iePTbFnPp3IAM1fAThWhXJUn3QInUOTd5o1qmTmn6REbL15g/JQNl+dqUoPkhleeb2V3kjqp1okmO3wMZbPknR3S1LZNmlS72/iBQUm+n2b/RCn4PjmM2";
const OTG_CLI_SIGNATURE: &str = "CiQBjz1rX/AlslZWMe5RgBt4Tv9j4+YNZTTez+JH2/+5oAlICygKXgGPPWtf7/Sux9eLYap/bmYAdPqFThLXj+l7o0DLu/hdgU98MA9ZrlRDNHXx+T0tuY8AcnjPZbiDyOq2bE11Fjhsk6p5axqayaapC/Pt9GczcgIQf1z15WTxCeKWAPYKYQGPPWtfDYj0nlNFNoTlU39RC91Z16xFKJ2MLEmkm+NvimsoOJ6be3g2BssNPtJ/9BKDXRA5cVs17tBeeW72lH8TMB5999udtxHM2SiUsnWsrHlfVuGSCpNQQ+5REw8HNvEKkgEBjz1rXzBNWrqZGbjun55K+vgYPBhJO2qZ67uRWXUA5/qcU12U/mbi5XoA3swoxYE8LEXfZvFFC9WG/W28QNCA0Qd4Trk/WkWiAwZmB8a84Fs14rkv3wqyxwFavPkJorqurAfd2XzGiFy0sB0ITCOPYi1HzDGV5WfXk6b9k+jT66/RuzGa8EcSOWo/QtC3Bkhgowo4AY89a1/f/tw8A02zjIoK7JVDAbf8W4UfmbApJJhwXIiGtu1M0JItObx7g2reYqT+HHL2Q/R4VDc=";

fn otg_default_safety_settings() -> Value {
    json!([
        { "category": "HARM_CATEGORY_HATE_SPEECH", "threshold": "OFF" },
        { "category": "HARM_CATEGORY_DANGEROUS_CONTENT", "threshold": "OFF" },
        { "category": "HARM_CATEGORY_SEXUALLY_EXPLICIT", "threshold": "OFF" },
        { "category": "HARM_CATEGORY_HARASSMENT", "threshold": "OFF" },
        { "category": "HARM_CATEGORY_CIVIC_INTEGRITY", "threshold": "OFF" }
    ])
}

fn otg_read(v: &Value, key: &str) -> Result<Value, String> {
    Ok(js_prop_read(v, key)?
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

/// Strict `===` against a string literal (covers $utf16 markers).
fn otg_is(v: &Value, s: &str) -> bool {
    js_typeof(v) == "string" && string_units_of(v) == u16s(s)
}

fn otg_obj(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

/// `a || b` — returns b when a is falsy.
fn otg_or(a: Value, b: Value) -> Value {
    if js_truthy(&a) { a } else { b }
}

fn otg_str(v: &Value) -> Result<String, String> {
    Ok(units_str(&js_to_string(v)?))
}

fn otg_template(parts: &[Value]) -> Result<Vec<u16>, String> {
    let mut out = Vec::new();
    for p in parts {
        out.extend(js_to_string(p)?);
    }
    Ok(out)
}

// ── entropy ──────────────────────────────────────────────────────────────────

/// crypto.randomUUID() fallback — only reached when `entropy.uuids` is absent
/// or exhausted (recorded/fuzz inputs always supply enough; the JS oracle
/// falls back to the real crypto.randomUUID identically).
fn otg_uuid_v4() -> String {
    let b: [u8; 16] = rand::random();
    let b = [
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        (b[6] & 0x0f) | 0x40,
        b[7],
        (b[8] & 0x3f) | 0x80,
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15],
    ];
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

/// Per-call entropy view + the thoughtSignatureStore synchronous memory layer
/// (pre-seeded from `entropy.thoughtSigs`; family=null so every entry is
/// compatible with every model, TTL is real-time and always fresh in-call).
struct OtgEntropy<'a> {
    v: &'a Value,
    uuid_idx: usize,
    rand_idx: usize,
    sigs: Vec<(String, Value)>,
}

impl<'a> OtgEntropy<'a> {
    fn new(entropy: &'a Value) -> Result<Self, String> {
        let mut sigs: Vec<(String, Value)> = Vec::new();
        // `entropy && entropy.thoughtSigs && typeof entropy.thoughtSigs === "object"`
        if let Some(ts) = opt_chain_read(entropy, "thoughtSigs")?
            && js_typeof(ts) == "object"
            && ts != &Value::Null
        {
            // Object.entries order: canonical integer keys ascending, then
            // insertion order (js_own_keys_ordered reproduces it).
            let entries: Vec<(String, Value)> = match &ts {
                Value::Object(_) => js_own_keys_ordered(ts)
                    .into_iter()
                    .map(|k| {
                        let val = js_prop_read(ts, &k)
                            .ok()
                            .flatten()
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined);
                        (k, val)
                    })
                    .collect(),
                Value::Array(a) => a
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (i.to_string(), v.clone()))
                    .collect(),
                _ => Vec::new(),
            };
            for (id, sig) in entries {
                // storeGeminiThoughtSignature: non-empty string id and sig.
                let id_ok = !id.is_empty();
                let sig_ok = js_typeof(&sig) == "string" && js_truthy(&sig);
                if id_ok && sig_ok {
                    sigs.push((id, sig));
                }
            }
        }
        Ok(Self {
            v: entropy,
            uuid_idx: 0,
            rand_idx: 0,
            sigs,
        })
    }

    /// `ENT?.key` — optional-chain read: nullish receiver or primitive boxing
    /// yields absent; never throws for the shapes entropy can take.
    fn ent_prop(&self, key: &str) -> Result<Option<Value>, String> {
        Ok(opt_chain_read(self.v, key)?.cloned())
    }

    /// nextUUID(): uuids[idx++] -> ENT.uuid (string) -> random v4.
    fn next_uuid(&mut self) -> Result<Value, String> {
        if let Some(u) = self.ent_prop("uuids")?
            && let Value::Array(arr) = &u
            && self.uuid_idx < arr.len()
        {
            let e = arr[self.uuid_idx].clone();
            self.uuid_idx += 1;
            return Ok(e);
        }
        if let Some(u) = self.ent_prop("uuid")?
            && js_typeof(&u) == "string"
        {
            return Ok(u);
        }
        Ok(val_of_str(&otg_uuid_v4()))
    }

    /// nextRand(): rands[idx++] -> 0.
    fn next_rand(&mut self) -> Result<Value, String> {
        if let Some(r) = self.ent_prop("rands")?
            && let Value::Array(arr) = &r
            && self.rand_idx < arr.len()
        {
            let e = arr[self.rand_idx].clone();
            self.rand_idx += 1;
            return Ok(e);
        }
        Ok(json!(0))
    }

    /// nowMs(): `ENT && typeof ENT.now === "number" ? ENT.now : 0`.
    fn now_ms(&self) -> f64 {
        if !js_truthy(self.v) {
            return 0.0;
        }
        match self.ent_prop("now") {
            Ok(Some(n)) if js_typeof(&n) == "number" => js_to_number(&n),
            _ => 0.0,
        }
    }

    /// generateRequestId() / `agent-${generateUUID()}` — identical output.
    fn agent_id(&mut self) -> Result<Value, String> {
        let u = self.next_uuid()?;
        Ok(val_of(&otg_template(&[val_of_str("agent-"), u])?))
    }

    /// generateSessionId() = uuid + Date.now().toString().
    fn generate_session_id(&mut self) -> Result<Value, String> {
        let u = self.next_uuid()?;
        let now = js_values::js::number(self.now_ms());
        Ok(val_of(&otg_template(&[u, now])?))
    }

    /// generateProjectId() = `${adj}-${noun}-${uuid.slice(0,5)}`.
    fn generate_project_id(&mut self) -> Result<Value, String> {
        const ADJ: [&str; 5] = ["useful", "bright", "swift", "calm", "bold"];
        const NOUN: [&str; 5] = ["fuze", "wave", "spark", "flow", "core"];
        fn pick(words: &[&str; 5], r: &Value) -> String {
            // adjectives[Math.floor(nextRand() * len)] — out-of-range/NaN
            // indexes yield undefined -> "undefined" in the template.
            let f = (js_to_number(r) * words.len() as f64).floor();
            if f >= 0.0 && f < words.len() as f64 {
                words[f as usize].to_string()
            } else {
                "undefined".to_string()
            }
        }
        let adj = pick(&ADJ, &self.next_rand()?);
        let noun = pick(&NOUN, &self.next_rand()?);
        let u = self.next_uuid()?;
        let units = js_to_string(&u)?;
        let sliced: Vec<u16> = units.iter().take(5).copied().collect();
        let mut out = u16s(&adj);
        out.push(b'-' as u16);
        out.extend(u16s(&noun));
        out.push(b'-' as u16);
        out.extend(sliced);
        Ok(val_of(&out))
    }

    /// getGeminiThoughtSignatureSync(toolCallId, sessionId, model) — the
    /// seeded store only ever holds bare keys with family=null (compatible
    /// with every model) and a fresh TTL, so a hit returns the signature.
    /// The `${sessionId}:${id}` lookup is still honored because a thoughtSigs
    /// key may itself contain ':'.
    fn thought_sig(
        &self,
        tool_call_id: &Value,
        session_id: &Value,
        _model: &Value,
    ) -> Result<Option<Value>, String> {
        if !(js_typeof(tool_call_id) == "string" && js_truthy(tool_call_id)) {
            return Ok(None);
        }
        let tc_units = string_units_of(tool_call_id);
        if js_truthy(session_id) && js_typeof(session_id) == "string" {
            let mut key = string_units_of(session_id);
            key.push(b':' as u16);
            key.extend(tc_units.iter().copied());
            let k = units_str(&key);
            if let Some((_, sig)) = self.sigs.iter().find(|(k2, _)| *k2 == k) {
                return Ok(Some(sig.clone()));
            }
        }
        let k = units_str(&tc_units);
        Ok(self
            .sigs
            .iter()
            .find(|(k2, _)| *k2 == k)
            .map(|(_, s)| s.clone()))
    }
}

// ── schema constants ─────────────────────────────────────────────────────────

const OTG_ROLE_USER: &str = "user";
const OTG_ROLE_ASSISTANT: &str = "assistant";
const OTG_ROLE_TOOL: &str = "tool";
const OTG_ROLE_SYSTEM: &str = "system";
const OTG_GEMINI_MODEL: &str = "model";
const OTG_OPENAI_FUNCTION: &str = "function";
const OTG_CLAUDE_TEXT: &str = "text";
const OTG_CLAUDE_TOOL_USE: &str = "tool_use";
const OTG_CLAUDE_TOOL_RESULT: &str = "tool_result";

// formats/gemini.js UNSUPPORTED_SCHEMA_CONSTRAINTS (verbatim, duplicates kept).
const OTG_UNSUPPORTED_SCHEMA_CONSTRAINTS: &[&str] = &[
    "minLength",
    "maxLength",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "minItems",
    "maxItems",
    "format",
    "multipleOf",
    "uniqueItems",
    "contains",
    "unevaluatedProperties",
    "unevaluatedItems",
    "contentSchema",
    "prefixItems",
    "additionalItems",
    "default",
    "examples",
    "$schema",
    "$defs",
    "definitions",
    "const",
    "$ref",
    "$comment",
    "deprecated",
    "readOnly",
    "writeOnly",
    "additionalProperties",
    "propertyNames",
    "patternProperties",
    "enumDescriptions",
    "anyOf",
    "oneOf",
    "allOf",
    "not",
    "dependencies",
    "dependentSchemas",
    "dependentRequired",
    "title",
    "optional",
    "~optional",
    "deprecated",
    "if",
    "then",
    "else",
    "contentMediaType",
    "contentEncoding",
    "cornerRadius",
    "fillColor",
    "fontFamily",
    "fontSize",
    "fontWeight",
    "gap",
    "padding",
    "strokeColor",
    "strokeThickness",
    "textColor",
    "errorMessage",
    "errorMessages",
    "x-errorMessage",
    "x-errorMessages",
    "markdownDescription",
    "x-intellij-html-description",
    "x-taplo-info",
    "x-taplo",
    "doNotSuggest",
    "suggestSortText",
    "minProperties",
    "maxProperties",
];

// ── small JS-semantic helpers for the domain ────────────────────────────────

/// Object property write on a Value::Object (insertion-ordered).
fn otg_set(obj: &mut Value, key: &str, val: Value) {
    if let Value::Object(m) = obj {
        m.insert(key.to_string(), val);
    }
}

/// `delete obj[key]` on a Value::Object.
fn otg_delete(obj: &mut Value, key: &str) {
    if let Value::Object(m) = obj {
        m.shift_remove(key);
    }
}

/// Whether `v` is a non-null object (typeof === "object" && !== null),
/// including arrays — the guard every schema helper starts with.
fn otg_is_object(v: &Value) -> bool {
    js_typeof(v) == "object" && v != &Value::Null
}

/// `Object.entries(v)` for plain objects — (key, cloned value) in JS order.
fn otg_entries(v: &Value) -> Vec<(String, Value)> {
    match v {
        Value::Object(_) => js_own_keys_ordered(v)
            .into_iter()
            .filter_map(|k| {
                js_prop_read(v, &k)
                    .ok()
                    .flatten()
                    .map(|x| (k.clone(), x.clone()))
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `Object.values(v)` as owned clones in JS order (arrays yield items).
fn otg_values(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        Value::Object(_) => otg_entries(v).into_iter().map(|(_, v)| v).collect(),
        _ => Vec::new(),
    }
}

/// `hasOwnProperty.call(obj, key)` — key goes through ToPropertyKey.
fn otg_has_own(obj: &Value, key: &Value) -> bool {
    let Ok(k) = js_prop_key(key) else {
        return false;
    };
    match js_typeof(obj) {
        "object" => {
            if obj == &Value::Null {
                return false;
            }
            if let Value::Object(m) = obj {
                if marker(obj).map(|(t, _)| t) == Some("$map") {
                    return false;
                }
                return m.contains_key(&k);
            }
            if let Value::Array(a) = obj {
                return k
                    .parse::<usize>()
                    .map(|n| n.to_string() == k && n < a.len())
                    .unwrap_or(false);
            }
            false
        }
        "string" => {
            let units = string_units_of(obj);
            k.parse::<usize>()
                .map(|n| n.to_string() == k && n < units.len())
                .unwrap_or(false)
        }
        _ => false,
    }
}

/// Spread `{...v}` into (key, value) pairs — string/array index keys,
/// objects their entries, nullish/primitives nothing. Marker objects behave
/// like the JS values they stand for where it matters ($map/$set/$date have
/// no own enumerable props; typed arrays expose index keys).
fn otg_spread(v: &Value) -> Vec<(String, Value)> {
    match js_typeof(v) {
        "object" => {
            if v == &Value::Null {
                return Vec::new();
            }
            if let Some((tag, payload)) = marker(v) {
                return match tag {
                    "$map" | "$set" | "$date" | "$undefined" => Vec::new(),
                    "$bytes" | "$buffer" => payload
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .enumerate()
                                .map(|(i, x)| (i.to_string(), x.clone()))
                                .collect()
                        })
                        .unwrap_or_default(),
                    _ => otg_entries(v),
                };
            }
            match v {
                Value::Array(a) => a
                    .iter()
                    .enumerate()
                    .map(|(i, x)| (i.to_string(), x.clone()))
                    .collect(),
                Value::Object(_) => otg_entries(v),
                _ => Vec::new(),
            }
        }
        "string" => string_units_of(v)
            .iter()
            .enumerate()
            .map(|(i, u)| (i.to_string(), val_of(&[*u])))
            .collect(),
        _ => Vec::new(),
    }
}

/// `Object.assign(dst, src)` — src spread semantics; dst must be an object.
fn otg_assign(dst: &mut Value, src: &Value) {
    for (k, v) in otg_spread(src) {
        otg_set(dst, &k, v);
    }
}

/// `[...v]` iterable spread — for `obj.required || []` style expressions.
/// V8 reports "(intermediate value) is not iterable" for non-iterables.
fn otg_iterable_spread(v: &Value) -> Result<Vec<Value>, String> {
    cc_iterate(v, "(intermediate value)")
}

/// SameValueZero — Set membership / Array.prototype.includes.
fn otg_same_value_zero(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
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
        ("object", "object") => a == &Value::Null && b == &Value::Null,
        _ => false,
    }
}

/// `x.startsWith(needle)` on a known string value (UTF-16 units).
fn otg_starts_with_units(hay: &[u16], needle: &str) -> bool {
    let n = u16s(needle);
    hay.len() >= n.len() && hay[..n.len()] == *n
}

/// `str.indexOf(",")` on UTF-16 units → isize (-1 when absent).
fn otg_index_of(hay: &[u16], needle: &str) -> isize {
    let n = u16s(needle);
    if n.is_empty() {
        return 0;
    }
    hay.windows(n.len())
        .position(|w| w == n.as_slice())
        .map(|i| i as isize)
        .unwrap_or(-1)
}

/// JS `substring(start, end?)` on UTF-16 units — clamps negatives to 0, swaps
/// when start > end. Inputs are always integral here.
fn otg_substring(u: &[u16], start: isize, end: Option<isize>) -> Vec<u16> {
    let len = u.len() as isize;
    let mut a = start.clamp(0, len);
    let mut b = end.unwrap_or(len).clamp(0, len);
    if a > b {
        std::mem::swap(&mut a, &mut b);
    }
    u[a as usize..b as usize].to_vec()
}

/// First segment of `str.split(sep)`.
fn otg_split_first(u: &[u16], sep: &str) -> Vec<u16> {
    let s = u16s(sep);
    if s.is_empty() {
        return Vec::new();
    }
    for i in 0..=u.len().saturating_sub(s.len()) {
        if u[i..i + s.len()] == *s {
            return u[..i].to_vec();
        }
    }
    u.to_vec()
}

/// All segments of `str.split(sep)`.
fn otg_split(u: &[u16], sep: &str) -> Vec<Vec<u16>> {
    let s = u16s(sep);
    if s.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i + s.len() <= u.len() {
        if u[i..i + s.len()] == *s {
            out.push(u[start..i].to_vec());
            i += s.len();
            start = i;
        } else {
            i += 1;
        }
    }
    out.push(u[start..].to_vec());
    out
}

/// createToolCallIdUniquifier() — per-occurrence id rewriting (#4532).
struct OtgUniquifier {
    used: Vec<Value>,
}

impl OtgUniquifier {
    fn new() -> Self {
        Self { used: Vec::new() }
    }
    /// next(id): falsy → returned unchanged; first use → id; else `${id}-${n}`
    /// counting until free (an id may already end in "-2").
    fn next(&mut self, id: &Value) -> Value {
        if !js_truthy(id) {
            return id.clone();
        }
        if !self.used.iter().any(|u| otg_same_value_zero(u, id)) {
            self.used.push(id.clone());
            return id.clone();
        }
        let mut n = 2i64;
        loop {
            let mut units = js_to_string(id).unwrap_or_default();
            units.extend(u16s(&format!("-{n}")));
            let candidate = val_of(&units);
            if !self.used.iter().any(|u| otg_same_value_zero(u, &candidate)) {
                self.used.push(candidate.clone());
                return candidate;
            }
            n += 1;
        }
    }
}

// ── recursion over `Object.values(obj)` children ─────────────────────────────
// The schema phases all share `for (const value of Object.values(obj)) if
// (value && typeof value === "object") fn(value)`. Object.values snapshots the
// child list before the loop; each child is visited by reference. Since our
// Values are trees (no sharing), clone-recurse-write-back is equivalent.

/// Ordered child keys of an object/array as JS sees them: arrays → indices,
/// objects → js_own_keys_ordered.
fn otg_child_keys(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => (0..a.len()).map(|i| i.to_string()).collect(),
        Value::Object(_) => js_own_keys_ordered(v),
        _ => Vec::new(),
    }
}

fn otg_child_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Array(a) => key.parse::<usize>().ok().and_then(|i| a.get(i)),
        Value::Object(_) => js_prop_read(v, key).ok().flatten(),
        _ => None,
    }
}

fn otg_child_set(v: &mut Value, key: &str, val: Value) {
    match v {
        Value::Array(a) => {
            if let Ok(i) = key.parse::<usize>()
                && i < a.len()
            {
                a[i] = val;
            }
        }
        Value::Object(m) => {
            m.insert(key.to_string(), val);
        }
        _ => {}
    }
}

/// `for (const value of Object.values(obj)) if (value && typeof value ===
/// "object") f(value)` — visits object children (arrays included) in JS
/// order, mutating each in place.
fn otg_for_each_child(
    obj: &mut Value,
    f: &dyn Fn(&mut Value) -> Result<(), String>,
) -> Result<(), String> {
    if !otg_is_object(obj) {
        return Ok(());
    }
    for k in otg_child_keys(obj) {
        let child = otg_child_get(obj, &k).cloned();
        if let Some(mut c) = child
            && otg_is_object(&c)
        {
            f(&mut c)?;
            otg_child_set(obj, &k, c);
        }
    }
    Ok(())
}

// ── formats/gemini.js helpers ────────────────────────────────────────────────

/// remoteImageMimeType(url) — new URL(url).pathname.toLowerCase() extension
/// check; parse failure or unknown extension → DEFAULT_IMAGE_MIME ("image/png").
fn otg_remote_image_mime_type(url: &Value) -> Result<Value, String> {
    const DEFAULT: &str = "image/png";
    let s = otg_str(url)?;
    let mime = (|| -> Option<&'static str> {
        let u = url::Url::parse(&s).ok()?;
        let path = u.path().to_lowercase();
        if path.ends_with(".jpg") || path.ends_with(".jpeg") {
            Some("image/jpeg")
        } else if path.ends_with(".webp") {
            Some("image/webp")
        } else if path.ends_with(".gif") {
            Some("image/gif")
        } else if path.ends_with(".bmp") {
            Some("image/bmp")
        } else {
            None
        }
    })();
    Ok(val_of_str(mime.unwrap_or(DEFAULT)))
}

/// One `item.image_url?.url?.startsWith("data:")` style read: returns the url
/// value (undefined marker when absent) — caller applies string checks.
fn otg_opt_chain2(item: &Value, a: &str, b: &str) -> Result<Value, String> {
    let first = opt_chain_read(item, a)?;
    let second = match first {
        Some(v) => opt_chain_read(v, b)?.cloned(),
        None => None,
    };
    Ok(second.unwrap_or_else(js_values::js::undefined))
}

/// `v?.startsWith("data:")` guard used by the data: branches — nullish →
/// false; non-string truthy receiver → TypeError.
fn otg_is_data_url(url: &Value, full_ref: &str) -> Result<bool, String> {
    if loose_nullish(url) {
        return Ok(false);
    }
    if js_typeof(url) != "string" {
        return Err(format!("TypeError: {full_ref} is not a function"));
    }
    Ok(otg_starts_with_units(&string_units_of(url), "data:"))
}

/// The shared `data:` part builder: commaIndex, mimePart/data substrings.
/// Returns None when there is no comma (JS skips the push entirely).
fn otg_data_url_part(url: &Value) -> Result<Option<Value>, String> {
    let u = string_units_of(url);
    let comma = otg_index_of(&u, ",");
    if comma == -1 {
        return Ok(None);
    }
    let ci = comma as usize;
    let mime_part = otg_substring(&u, 5, Some(comma));
    let data = otg_substring(&u, (ci + 1) as isize, None);
    let mime = otg_split_first(&mime_part, ";");
    Ok(Some(otg_obj(vec![(
        "inlineData",
        otg_obj(vec![("mime_type", val_of(&mime)), ("data", val_of(&data))]),
    )])))
}

/// convertOpenAIContentToParts(content) — string / array of typed parts.
fn otg_convert_content_to_parts(content: &Value) -> Result<Vec<Value>, String> {
    let mut parts: Vec<Value> = Vec::new();
    if js_typeof(content) == "string" {
        parts.push(otg_obj(vec![("text", content.clone())]));
    } else if let Value::Array(items) = content {
        for item in items {
            let t = js_prop_read(item, "type")?.cloned();
            let t = t.unwrap_or_else(js_values::js::undefined);
            if otg_is(&t, "text") {
                parts.push(otg_obj(vec![("text", otg_read(item, "text")?)]));
            } else if otg_is(&t, "image_url") {
                let url = otg_opt_chain2(item, "image_url", "url")?;
                if otg_is_data_url(&url, "item.image_url?.url?.startsWith")? {
                    if let Some(p) = otg_data_url_part(&url)? {
                        parts.push(p);
                    }
                } else {
                    // item.image_url?.url && (startsWith("http://") || startsWith("https://"))
                    if js_truthy(&url) {
                        if js_typeof(&url) != "string" {
                            return Err(
                                "TypeError: item.image_url.url.startsWith is not a function".into(),
                            );
                        }
                        let u = string_units_of(&url);
                        if otg_starts_with_units(&u, "http://")
                            || otg_starts_with_units(&u, "https://")
                        {
                            parts.push(otg_obj(vec![(
                                "fileData",
                                otg_obj(vec![
                                    ("fileUri", url.clone()),
                                    ("mimeType", otg_remote_image_mime_type(&url)?),
                                ]),
                            )]));
                        }
                    }
                }
            } else if otg_is(&t, "input_audio") {
                let data = otg_opt_chain2(item, "input_audio", "data")?;
                if js_truthy(&data) {
                    let format = otg_opt_chain2(item, "input_audio", "format")?;
                    let format = otg_or(format, val_of_str("wav"));
                    let mime = if otg_is(&format, "mp3") {
                        val_of_str("audio/mpeg")
                    } else {
                        val_of(&otg_template(&[val_of_str("audio/"), format])?)
                    };
                    parts.push(otg_obj(vec![(
                        "inlineData",
                        otg_obj(vec![("mime_type", mime), ("data", data)]),
                    )]));
                }
            } else if otg_is(&t, "audio_url") {
                let url = otg_opt_chain2(item, "audio_url", "url")?;
                if otg_is_data_url(&url, "item.audio_url?.url?.startsWith")?
                    && let Some(p) = otg_data_url_part(&url)?
                {
                    parts.push(p);
                }
            } else if otg_is(&t, "file") {
                let fd = otg_opt_chain2(item, "file", "file_data")?;
                if otg_is_data_url(&fd, "item.file?.file_data?.startsWith")?
                    && let Some(p) = otg_data_url_part(&fd)?
                {
                    parts.push(p);
                }
            }
        }
    }
    Ok(parts)
}

/// extractTextContent(content, separator="") — string passthrough, array
/// filter+join, else "".
fn otg_extract_text_content(content: &Value) -> Result<Vec<u16>, String> {
    if js_typeof(content) == "string" {
        return Ok(string_units_of(content));
    }
    if let Value::Array(items) = content {
        let mut kept: Vec<Value> = Vec::new();
        for c in items {
            let t = js_prop_read(c, "type")?.cloned();
            let t = t.unwrap_or_else(js_values::js::undefined);
            if otg_is(&t, "text") {
                kept.push(otg_read(c, "text")?);
            }
        }
        return cc_join(&kept, "");
    }
    Ok(Vec::new())
}

/// tryParseJSON(str) = safeParseJSON(str, null) via concerns-rs.
fn otg_try_parse_json(v: &Value) -> Result<Value, String> {
    concerns::safe_parse_json(v.clone(), Value::Null)
}

// ── cleanJSONSchemaForAntigravity (formats/gemini.js) ────────────────────────

fn otg_convert_const_to_enum(obj: &mut Value) -> Result<(), String> {
    if !otg_is_object(obj) {
        return Ok(());
    }
    // `obj.const !== undefined && !obj.enum`
    let has_const = match js_prop_read(obj, "const")? {
        Some(v) => !js_values::js::is_undefined(v),
        None => false,
    };
    let enum_v = otg_read(obj, "enum")?;
    if has_const && !js_truthy(&enum_v) {
        let c = otg_read(obj, "const")?;
        otg_set(obj, "enum", json!([c]));
        otg_delete(obj, "const");
    }
    otg_for_each_child(obj, &|c| otg_convert_const_to_enum(c))
}

fn otg_convert_enum_values_to_strings(obj: &mut Value) -> Result<(), String> {
    if !otg_is_object(obj) {
        return Ok(());
    }
    let enum_v = otg_read(obj, "enum")?;
    if js_truthy(&enum_v) && matches!(enum_v, Value::Array(_)) {
        if let Value::Array(items) = &enum_v {
            let mut mapped = Vec::new();
            for it in items {
                mapped.push(val_of(&js_to_string(it)?));
            }
            otg_set(obj, "enum", Value::Array(mapped));
        }
        let ty = otg_read(obj, "type")?;
        if !js_truthy(&ty) {
            otg_set(obj, "type", val_of_str("string"));
        }
    }
    otg_for_each_child(obj, &|c| otg_convert_enum_values_to_strings(c))
}

fn otg_merge_all_of(obj: &mut Value) -> Result<(), String> {
    if !otg_is_object(obj) {
        return Ok(());
    }
    let all_of = otg_read(obj, "allOf")?;
    if js_truthy(&all_of)
        && matches!(all_of, Value::Array(_))
        && let Value::Array(items) = &all_of
    {
        let mut merged_props: Option<Map<String, Value>> = None;
        let mut merged_req: Option<Vec<Value>> = None;
        for item in items {
            // `if (item.properties)` — truthy check, Object.assign semantics.
            let props = js_prop_read(item, "properties")?.cloned();
            if let Some(p) = props
                && js_truthy(&p)
            {
                let mp = merged_props.get_or_insert_with(Map::new);
                let mut dst = Value::Object(std::mem::take(mp));
                otg_assign(&mut dst, &p);
                if let Value::Object(m) = dst {
                    *mp = m;
                }
            }
            // `if (item.required && Array.isArray(item.required))`
            let req = js_prop_read(item, "required")?.cloned();
            if let Some(r) = req
                && js_truthy(&r)
                && matches!(r, Value::Array(_))
                && let Value::Array(arr) = &r
            {
                let mr = merged_req.get_or_insert_with(Vec::new);
                for field in arr {
                    if !mr.iter().any(|x| otg_same_value_zero(x, field)) {
                        mr.push(field.clone());
                    }
                }
            }
        }
        otg_delete(obj, "allOf");
        if let Some(mp) = merged_props {
            // obj.properties = { ...obj.properties, ...merged.properties }
            let cur = otg_read(obj, "properties")?;
            let mut newp = Map::new();
            for (k, v) in otg_spread(&cur) {
                newp.insert(k, v);
            }
            for (k, v) in mp {
                newp.insert(k, v);
            }
            otg_set(obj, "properties", Value::Object(newp));
        }
        if let Some(mr) = merged_req {
            // obj.required = [...(obj.required || []), ...merged.required]
            let cur = otg_read(obj, "required")?;
            let base = if js_truthy(&cur) { cur } else { json!([]) };
            let mut combined = otg_iterable_spread(&base)?;
            combined.extend(mr);
            otg_set(obj, "required", Value::Array(combined));
        }
    }
    otg_for_each_child(obj, &|c| otg_merge_all_of(c))
}

fn otg_schema_type_is(v: &Value, s: &str) -> bool {
    otg_is(v, s)
}

fn otg_select_best(items: &[Value]) -> usize {
    let mut best_idx = 0usize;
    let mut best_score = -1i64;
    for (i, item) in items.iter().enumerate() {
        let ty = js_prop_read(item, "type")
            .ok()
            .flatten()
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let props = js_prop_read(item, "properties")
            .ok()
            .flatten()
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let its = js_prop_read(item, "items")
            .ok()
            .flatten()
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let mut score = 0i64;
        if otg_schema_type_is(&ty, "object") || js_truthy(&props) {
            score = 3;
        } else if otg_schema_type_is(&ty, "array") || js_truthy(&its) {
            score = 2;
        } else if js_truthy(&ty) && !otg_schema_type_is(&ty, "null") {
            score = 1;
        }
        if score > best_score {
            best_score = score;
            best_idx = i;
        }
    }
    best_idx
}

fn otg_flatten_any_of_one_of(obj: &mut Value) -> Result<(), String> {
    if !otg_is_object(obj) {
        return Ok(());
    }
    for key in ["anyOf", "oneOf"] {
        let combo = otg_read(obj, key)?;
        if js_truthy(&combo)
            && matches!(combo, Value::Array(_))
            && let Value::Array(items) = &combo
            && !items.is_empty()
        {
            // nonNullSchemas = filter(s => s && s.type !== "null")
            let mut non_null: Vec<Value> = Vec::new();
            for s in items {
                if js_truthy(s) {
                    let sty = js_prop_read(s, "type")
                        .ok()
                        .flatten()
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    if !(js_typeof(&sty) == "string" && string_units_of(&sty) == u16s("null")) {
                        non_null.push(s.clone());
                    }
                }
            }
            if !non_null.is_empty() {
                let best = otg_select_best(&non_null);
                let selected = non_null[best].clone();
                otg_delete(obj, key);
                otg_assign(obj, &selected);
            }
        }
    }
    otg_for_each_child(obj, &|c| otg_flatten_any_of_one_of(c))
}

fn otg_flatten_type_arrays(obj: &mut Value) -> Result<(), String> {
    if !otg_is_object(obj) {
        return Ok(());
    }
    let ty = otg_read(obj, "type")?;
    if js_truthy(&ty)
        && matches!(ty, Value::Array(_))
        && let Value::Array(items) = &ty
    {
        let non_null: Vec<Value> = items
            .iter()
            .filter(|t| !(js_typeof(t) == "string" && string_units_of(t) == u16s("null")))
            .cloned()
            .collect();
        let includes = |s: &str| {
            non_null
                .iter()
                .any(|t| js_typeof(t) == "string" && string_units_of(t) == u16s(s))
        };
        let new_ty = if non_null.is_empty() {
            val_of_str("string")
        } else if non_null.len() == 1 {
            non_null[0].clone()
        } else {
            let props = otg_read(obj, "properties")?;
            let items_v = otg_read(obj, "items")?;
            let items_ty = js_prop_read(&items_v, "type")
                .ok()
                .flatten()
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let items_keys = js_object_keys(&items_v).unwrap_or_default();
            if js_truthy(&props) && includes("object") {
                val_of_str("object")
            } else if js_truthy(&items_v)
                && js_typeof(&items_v) == "object"
                && !items_keys.is_empty()
                && js_truthy(&items_ty)
                && includes("array")
            {
                val_of_str("array")
            } else if includes("string") {
                val_of_str("string")
            } else if includes("number") {
                val_of_str("number")
            } else if includes("integer") {
                val_of_str("integer")
            } else if includes("boolean") {
                val_of_str("boolean")
            } else {
                non_null[0].clone()
            }
        };
        otg_set(obj, "type", new_ty);
    }
    otg_for_each_child(obj, &|c| otg_flatten_type_arrays(c))
}
// ── cleanJSONSchemaForAntigravity (formats/gemini.js) — part 2 ───────────────

/// Mutable child access for the phases that must assign into `obj.items`.
fn otg_child_get_mut<'a>(v: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    if marker(v).is_some() {
        return None;
    }
    match v {
        Value::Array(a) => key.parse::<usize>().ok().and_then(|i| a.get_mut(i)),
        Value::Object(m) => m.get_mut(key),
        _ => None,
    }
}

fn otg_ensure_object_type(obj: &mut Value) -> Result<(), String> {
    if !otg_is_object(obj) {
        return Ok(());
    }
    let props = otg_read(obj, "properties")?;
    let ty = otg_read(obj, "type")?;
    if js_truthy(&props) && !js_truthy(&ty) {
        otg_set(obj, "type", val_of_str("object"));
    }
    // `for (const [key, v] of Object.entries(obj))` — the "properties"
    // container recurses into its VALUES only, never itself.
    for k in otg_child_keys(obj) {
        let is_props = k == "properties";
        let Some(c) = otg_child_get_mut(obj, &k) else {
            continue;
        };
        if !otg_is_object(c) {
            continue;
        }
        if is_props && !matches!(c, Value::Array(_)) {
            for sk in otg_child_keys(c) {
                if let Some(sub) = otg_child_get_mut(c, &sk)
                    && otg_is_object(sub)
                {
                    otg_ensure_object_type(sub)?;
                }
            }
        } else {
            otg_ensure_object_type(c)?;
        }
    }
    Ok(())
}

fn otg_convert_prefix_items(obj: &mut Value) -> Result<(), String> {
    if !otg_is_object(obj) {
        return Ok(());
    }
    let pi = otg_read(obj, "prefixItems")?;
    if matches!(pi, Value::Array(_))
        && let Value::Array(items) = &pi
        && !items.is_empty()
    {
        // variants = filter(s => s && s.type !== "null")
        let mut variants: Vec<Value> = Vec::new();
        for s in items {
            if js_truthy(s) {
                let sty = js_prop_read(s, "type")
                    .ok()
                    .flatten()
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let is_null = js_typeof(&sty) == "string" && string_units_of(&sty) == u16s("null");
                if !is_null {
                    variants.push(s.clone());
                }
            }
        }
        let items_v = otg_read(obj, "items")?;
        if !js_truthy(&items_v) && variants.len() == 1 {
            otg_set(obj, "items", variants[0].clone());
        } else if !js_truthy(&items_v) && variants.len() > 1 {
            otg_set(
                obj,
                "items",
                otg_obj(vec![("anyOf", Value::Array(variants))]),
            );
        }
        otg_delete(obj, "prefixItems");
    }
    otg_for_each_child(obj, &|c| otg_convert_prefix_items(c))
}

/// Shared tail of ensureArrayItems / enforceTypeConstraints: when
/// `obj.type === "array"`, guarantee `items` is a non-empty object schema.
fn otg_ensure_items_shape(obj: &mut Value) -> Result<(), String> {
    let ty = otg_read(obj, "type")?;
    if !otg_is(&ty, "array") {
        return Ok(());
    }
    let items = otg_read(obj, "items")?;
    let needs_replace = !js_truthy(&items)
        || js_typeof(&items) != "object"
        || js_object_keys(&items).map(|k| k.is_empty()).unwrap_or(true);
    if needs_replace {
        otg_set(obj, "items", otg_obj(vec![("type", val_of_str("string"))]));
        return Ok(());
    }
    // `else if (!obj.items.type)` — assign .type on the items object.
    let ity = js_prop_read(&items, "type")
        .ok()
        .flatten()
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if !js_truthy(&ity) {
        let iprops = js_prop_read(&items, "properties")
            .ok()
            .flatten()
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let iitems = js_prop_read(&items, "items")
            .ok()
            .flatten()
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let new_ty = if js_truthy(&iprops) {
            "object"
        } else if js_truthy(&iitems) {
            "array"
        } else {
            "string"
        };
        // items is an object here (needs_replace excluded primitives); arrays
        // would take a named prop that JSON never sees — otg_set no-ops there.
        if let Some(slot) = otg_child_get_mut(obj, "items") {
            otg_set(slot, "type", val_of_str(new_ty));
        }
    }
    Ok(())
}

fn otg_ensure_array_items(obj: &mut Value) -> Result<(), String> {
    if !otg_is_object(obj) {
        return Ok(());
    }
    otg_ensure_items_shape(obj)?;
    otg_for_each_child(obj, &|c| otg_ensure_array_items(c))
}

fn otg_enforce_type_constraints(obj: &mut Value) -> Result<(), String> {
    if !otg_is_object(obj) {
        return Ok(());
    }
    // Recurse FIRST, then apply the node's own constraints.
    otg_for_each_child(obj, &|c| otg_enforce_type_constraints(c))?;
    let ty = otg_read(obj, "type")?;
    if otg_is(&ty, "array") {
        otg_delete(obj, "properties");
        otg_delete(obj, "required");
        otg_ensure_items_shape(obj)?;
    } else {
        otg_delete(obj, "items");
    }
    if !otg_is(&ty, "object") {
        otg_delete(obj, "properties");
        otg_delete(obj, "required");
    }
    Ok(())
}

fn otg_remove_unsupported_keywords(obj: &mut Value, keywords: &[&str]) -> Result<(), String> {
    if js_typeof(obj) != "object" || obj == &Value::Null {
        return Ok(());
    }
    if let Value::Array(items) = obj {
        for it in items.iter_mut() {
            otg_remove_unsupported_keywords(it, keywords)?;
        }
        return Ok(());
    }
    // `for (const key of Object.keys(obj))` — snapshot taken up front.
    for k in js_own_keys_ordered(obj) {
        if keywords.iter().any(|w| *w == k) || k.starts_with("x-") {
            otg_delete(obj, &k);
            continue;
        }
        if let Some(c) = otg_child_get_mut(obj, &k)
            && otg_is_object(c)
        {
            otg_remove_unsupported_keywords(c, keywords)?;
        }
    }
    Ok(())
}

fn otg_cleanup_required(obj: &mut Value) -> Result<(), String> {
    if !otg_is_object(obj) {
        return Ok(());
    }
    let req = otg_read(obj, "required")?;
    let props = otg_read(obj, "properties")?;
    if js_truthy(&req)
        && matches!(req, Value::Array(_))
        && js_truthy(&props)
        && let Value::Array(arr) = &req
    {
        let valid: Vec<Value> = arr
            .iter()
            .filter(|f| otg_has_own(&props, f))
            .cloned()
            .collect();
        if valid.is_empty() {
            otg_delete(obj, "required");
        } else {
            otg_set(obj, "required", Value::Array(valid));
        }
    }
    otg_for_each_child(obj, &|c| otg_cleanup_required(c))
}

fn otg_placeholder_properties() -> Value {
    otg_obj(vec![(
        "reason",
        otg_obj(vec![
            ("type", val_of_str("string")),
            (
                "description",
                val_of_str("Brief explanation of why you are calling this tool"),
            ),
        ]),
    )])
}

fn otg_add_placeholders(obj: &mut Value) -> Result<(), String> {
    if !otg_is_object(obj) {
        return Ok(());
    }
    // Arrays: Object.keys([]).length === 0 would set named props that JSON
    // never serializes and RETURN early (skipping element recursion only when
    // empty — nothing to recurse anyway). Skip self-mutation; still recurse.
    if !matches!(obj, Value::Array(_)) {
        if js_own_keys_ordered(obj).is_empty() {
            otg_set(obj, "type", val_of_str("object"));
            otg_set(obj, "properties", otg_placeholder_properties());
            otg_set(obj, "required", json!(["reason"]));
            return Ok(());
        }
        let ty = otg_read(obj, "type")?;
        if otg_is(&ty, "object") {
            let props = otg_read(obj, "properties")?;
            let empty = match &props {
                Value::Object(m) => m.is_empty(),
                Value::Array(a) => a.is_empty(),
                _ => true, // !obj.properties or Object.keys(non-object).length===0
            };
            // `!obj.properties || Object.keys(obj.properties).length === 0`
            let missing = !js_truthy(&props) || empty;
            if missing {
                otg_set(obj, "properties", otg_placeholder_properties());
                otg_set(obj, "required", json!(["reason"]));
            }
        }
    }
    otg_for_each_child(obj, &|c| otg_add_placeholders(c))
}

/// cleanJSONSchemaForAntigravity(schema) — mutates a clone; non-object input
/// returns unchanged. Phase order per formats/gemini.js:439-529.
fn otg_clean_json_schema(schema: &Value) -> Result<Value, String> {
    if !(js_truthy(schema) && js_typeof(schema) == "object") {
        return Ok(schema.clone());
    }
    let mut cleaned = schema.clone();
    otg_convert_const_to_enum(&mut cleaned)?;
    otg_convert_enum_values_to_strings(&mut cleaned)?;
    otg_merge_all_of(&mut cleaned)?;
    otg_convert_prefix_items(&mut cleaned)?;
    otg_flatten_any_of_one_of(&mut cleaned)?;
    otg_flatten_type_arrays(&mut cleaned)?;
    otg_ensure_object_type(&mut cleaned)?;
    otg_ensure_array_items(&mut cleaned)?;
    otg_remove_unsupported_keywords(&mut cleaned, OTG_UNSUPPORTED_SCHEMA_CONSTRAINTS)?;
    otg_cleanup_required(&mut cleaned)?;
    otg_add_placeholders(&mut cleaned)?;
    otg_enforce_type_constraints(&mut cleaned)?;
    Ok(cleaned)
}

// ── normalizeGeminiContents + response sanitizers (formats/gemini.js) ────────

/// sanitizeFunctionResponsePayload — recursive "$ref"→"_ref" rename.
/// Object.entries order preserved; "__proto__" assignments in JS set the
/// prototype rather than an own key, so the key is dropped here too.
fn otg_sanitize_payload(value: &Value) -> Result<Value, String> {
    if matches!(value, Value::Array(_)) {
        let mut out = Vec::new();
        for it in value.as_array().unwrap() {
            out.push(otg_sanitize_payload(it)?);
        }
        return Ok(Value::Array(out));
    }
    if !otg_is_object(value) {
        return Ok(value.clone());
    }
    // Marker objects stand in for JS values with no own enumerable string
    // keys that JSON would see ($map/$set/$date → {}), except typed arrays
    // which expose index keys.
    if let Some((tag, payload)) = marker(value) {
        return match tag {
            "$map" | "$set" | "$date" => Ok(otg_obj(vec![])),
            "$bytes" | "$buffer" => {
                let mut m = Map::new();
                if let Some(arr) = payload.as_array() {
                    for (i, b) in arr.iter().enumerate() {
                        m.insert(i.to_string(), otg_sanitize_payload(b)?);
                    }
                }
                Ok(Value::Object(m))
            }
            _ => Ok(value.clone()),
        };
    }
    let mut out = Map::new();
    for k in js_own_keys_ordered(value) {
        let child = js_prop_read(value, &k)?.cloned();
        let Some(child) = child else { continue };
        let nk = if k == "$ref" {
            "_ref".to_string()
        } else {
            k.clone()
        };
        if k == "__proto__" {
            // out["__proto__"] = v → prototype mutation or ignored; never an
            // own enumerable key → skip.
            continue;
        }
        out.insert(nk, otg_sanitize_payload(&child)?);
    }
    Ok(Value::Object(out))
}

/// sanitizeFunctionResponsePart — same reference when untouched.
fn otg_sanitize_fr_part(part: &Value) -> Result<Value, String> {
    let fr = opt_chain_read(part, "functionResponse")?;
    let resp = match fr {
        Some(f) => opt_chain_read(f, "response")?.cloned(),
        None => None,
    }
    .unwrap_or_else(js_values::js::undefined);
    if !js_truthy(&resp) || js_typeof(&resp) != "object" {
        return Ok(part.clone());
    }
    // {...part, functionResponse: {...part.functionResponse, response: X}}
    let mut np = Map::new();
    for (k, v) in otg_spread(part) {
        np.insert(k, v);
    }
    let frv = fr.cloned().unwrap_or_else(js_values::js::undefined);
    let mut nfr = Map::new();
    for (k, v) in otg_spread(&frv) {
        nfr.insert(k, v);
    }
    nfr.insert("response".to_string(), otg_sanitize_payload(&resp)?);
    np.insert("functionResponse".to_string(), Value::Object(nfr));
    Ok(Value::Object(np))
}

/// moveFunctionResponsesLast — only invoked on MERGED turns when the target
/// is a Gemini-4 model.
fn otg_move_fr_last(parts: &[Value]) -> Result<Vec<Value>, String> {
    let mut responses: Vec<Value> = Vec::new();
    let mut non: Vec<Value> = Vec::new();
    for p in parts {
        let fr = js_prop_read(p, "functionResponse")?.cloned();
        let fr = fr.unwrap_or_else(js_values::js::undefined);
        if js_truthy(&fr) {
            responses.push(p.clone());
        } else {
            non.push(p.clone());
        }
    }
    if responses.is_empty() {
        return Ok(parts.to_vec());
    }
    non.extend(responses);
    Ok(non)
}

/// Strict `===` for role comparisons (strings compare by units; null===null).
fn otg_strict_eq(a: &Value, b: &Value) -> bool {
    let (ta, tb) = (js_typeof(a), js_typeof(b));
    if ta != tb {
        return false;
    }
    match ta {
        "string" => string_units_of(a) == string_units_of(b),
        "number" => {
            let (x, y) = (js_values::js::as_number(a), js_values::js::as_number(b));
            matches!((x, y), (Some(p), Some(q)) if p == q)
        }
        "object" => a == &Value::Null && b == &Value::Null,
        "bigint" => mark(a, "$bigint") == mark(b, "$bigint"),
        _ => a == b,
    }
}

fn otg_is_gemini4(model: &Value) -> Result<bool, String> {
    Ok(matches!(
        caps::is_gemini4_model(model.clone())?,
        Value::Bool(true)
    ))
}

/// normalizeGeminiContents(contents, model) — merge same-role turns, sanitize
/// functionResponse payloads, guarantee user-turn boundaries.
fn otg_normalize_contents(contents: &Value, model: &Value) -> Result<Value, String> {
    let fr_last = otg_is_gemini4(model)?;
    let iter_src = if js_truthy(contents) {
        contents
    } else {
        &json!([])
    };
    let items = cc_iterate(iter_src, "contents")?;
    let mut out: Vec<Value> = Vec::new();
    for c in &items {
        // `!c?.role || !Array.isArray(c?.parts)`
        let role = opt_chain_read(c, "role")?.cloned();
        let role = role.unwrap_or_else(js_values::js::undefined);
        if !js_truthy(&role) {
            continue;
        }
        let parts_v = opt_chain_read(c, "parts")?.cloned();
        let parts_v = parts_v.unwrap_or_else(js_values::js::undefined);
        let Value::Array(raw_parts) = &parts_v else {
            continue;
        };
        // filter(p => p && Object.keys(p).length > 0).map(sanitize…)
        let mut mapped: Vec<Value> = Vec::new();
        for p in raw_parts {
            if !js_truthy(p) {
                continue;
            }
            let keys = js_object_keys(p)?;
            if keys.is_empty() {
                continue;
            }
            mapped.push(otg_sanitize_fr_part(p)?);
        }
        if mapped.is_empty() {
            continue;
        }
        let last_idx = out.len().wrapping_sub(1);
        let merge = !out.is_empty() && {
            let last_role = js_prop_read(&out[last_idx], "role")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            otg_strict_eq(&last_role, &role)
        };
        if merge {
            // last.parts.push(...parts); if (frLast) reorder.
            if let Some(last) = out.last_mut()
                && let Some(lp) = otg_child_get_mut(last, "parts")
                && let Value::Array(lp_arr) = lp
            {
                lp_arr.extend(mapped.iter().cloned());
                if fr_last {
                    let newp = otg_move_fr_last(lp_arr)?;
                    *lp_arr = newp;
                }
            }
        } else {
            // {...c, parts: [...mapped]} — c is an object here (role+parts
            // reads succeeded); spread preserves extra keys and order.
            let mut nc = Map::new();
            for (k, v) in otg_spread(c) {
                nc.insert(k, v);
            }
            nc.insert("parts".to_string(), Value::Array(mapped));
            out.push(Value::Object(nc));
        }
    }
    // Ensure initial user turn.
    if !out.is_empty() {
        let first_role = js_prop_read(&out[0], "role")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if !otg_strict_eq(&first_role, &val_of_str("user")) {
            out.insert(
                0,
                otg_obj(vec![
                    ("role", val_of_str("user")),
                    ("parts", json!([{ "text": "..." }])),
                ]),
            );
        }
    }
    // Ensure terminal user turn when the last turn is a model turn.
    if !out.is_empty() {
        let last_idx = out.len() - 1;
        let last_role = js_prop_read(&out[last_idx], "role")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if otg_strict_eq(&last_role, &val_of_str("model")) {
            let last_parts = js_prop_read(&out[last_idx], "parts")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let last_parts = if js_truthy(&last_parts) {
                last_parts
            } else {
                json!([])
            };
            // fnCalls = parts.filter(p => p && p.functionCall)
            let mut fn_calls: Vec<Value> = Vec::new();
            if let Value::Array(parr) = &last_parts {
                for p in parr {
                    if !js_truthy(p) {
                        continue;
                    }
                    let fc = js_prop_read(p, "functionCall")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    if js_truthy(&fc) {
                        fn_calls.push(p.clone());
                    }
                }
            }
            if !fn_calls.is_empty() {
                let mut responses: Vec<Value> = Vec::new();
                for p in &fn_calls {
                    let fc = js_prop_read(p, "functionCall")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    let call = otg_or(fc, otg_obj(vec![]));
                    let name = otg_or(
                        js_prop_read(&call, "name")?
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined),
                        val_of_str("tool"),
                    );
                    let mut fr_pairs = vec![
                        ("name", name),
                        (
                            "response",
                            otg_obj(vec![("result", val_of_str("Continue."))]),
                        ),
                    ];
                    let cid = js_prop_read(&call, "id")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    if js_truthy(&cid) {
                        fr_pairs.push(("id", cid));
                    }
                    responses.push(otg_obj(vec![("functionResponse", otg_obj(fr_pairs))]));
                }
                out.push(otg_obj(vec![
                    ("role", val_of_str("user")),
                    ("parts", Value::Array(responses)),
                ]));
            } else {
                out.push(otg_obj(vec![
                    ("role", val_of_str("user")),
                    ("parts", json!([{ "text": "Continue." }])),
                ]));
            }
        }
    }
    Ok(Value::Array(out))
}

// ── openai-to-gemini.js domain ───────────────────────────────────────────────

/// sanitizeGeminiFunctionName(name) — [a-zA-Z0-9_.:\-] only, first char
/// [a-zA-Z_], max 64 UTF-16 units.
fn otg_sanitize_function_name(name: &Value) -> Result<Value, String> {
    if !js_truthy(name) {
        return Ok(val_of_str("_unknown"));
    }
    if js_typeof(name) != "string" {
        return Err("TypeError: name.replace is not a function".into());
    }
    let units = string_units_of(name);
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    for &u in &units {
        let keep = (u < 128 && (u as u8).is_ascii_alphanumeric())
            || u == b'_' as u16
            || u == b'.' as u16
            || u == b':' as u16
            || u == b'-' as u16;
        out.push(if keep { u } else { b'_' as u16 });
    }
    // /^[a-zA-Z_]/ — empty string fails the test → prepend "_".
    let first_ok = out
        .first()
        .map(|&u| (u < 128 && (u as u8).is_ascii_alphabetic()) || u == b'_' as u16)
        .unwrap_or(false);
    if !first_ok {
        out.insert(0, b'_' as u16);
    }
    out.truncate(64);
    Ok(val_of(&out))
}

/// `body.messages && Array.isArray(body.messages)` guard.
fn otg_messages(body: &Value) -> Result<Option<Vec<Value>>, String> {
    let m = js_prop_read(body, "messages")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if js_truthy(&m)
        && matches!(m, Value::Array(_))
        && let Value::Array(a) = m
    {
        return Ok(Some(a));
    }
    Ok(None)
}

/// openaiToGeminiBase(model, body, stream, signature, sessionId)
/// — `stream` is accepted for signature parity and never read.
fn otg_base(
    model: &Value,
    body: &Value,
    _stream: &Value,
    signature: &str,
    session_id: &Value,
    ent: &mut OtgEntropy,
) -> Result<Value, String> {
    let sig_v = val_of_str(signature);
    let mut result = otg_obj(vec![
        ("model", model.clone()),
        ("contents", json!([])),
        ("generationConfig", otg_obj(vec![])),
        ("safetySettings", otg_default_safety_settings()),
    ]);

    // Generation config — Gemini 4 removed the sampling params.
    let allow_sampling = !otg_is_gemini4(model)?;
    let defined = |k: &str| -> Result<bool, String> {
        let v = js_prop_read(body, k)?.cloned();
        Ok(v.is_some() && !js_values::js::is_undefined(&v.unwrap()))
    };
    if allow_sampling && defined("temperature")? {
        let v = otg_read(body, "temperature")?;
        if let Value::Object(m) = &mut result
            && let Some(Value::Object(gc)) = m.get_mut("generationConfig")
        {
            gc.insert("temperature".to_string(), v);
        }
    }
    if allow_sampling && defined("top_p")? {
        let v = otg_read(body, "top_p")?;
        if let Value::Object(m) = &mut result
            && let Some(Value::Object(gc)) = m.get_mut("generationConfig")
        {
            gc.insert("topP".to_string(), v);
        }
    }
    if allow_sampling && defined("top_k")? {
        let v = otg_read(body, "top_k")?;
        if let Value::Object(m) = &mut result
            && let Some(Value::Object(gc)) = m.get_mut("generationConfig")
        {
            gc.insert("topK".to_string(), v);
        }
    }
    if defined("max_tokens")? {
        let v = otg_read(body, "max_tokens")?;
        if let Value::Object(m) = &mut result
            && let Some(Value::Object(gc)) = m.get_mut("generationConfig")
        {
            gc.insert("maxOutputTokens".to_string(), v);
        }
    }

    // tcID2Name: tool_call_id -> name map (first-write wins? JS plain object
    // assignment overwrites — later duplicates overwrite earlier).
    let mut tc_id2name: Vec<(String, Value)> = Vec::new();
    let mut tool_responses: Vec<(String, Vec<Value>)> = Vec::new();
    let mut tool_response_cursor: Vec<(String, i64)> = Vec::new();

    if let Some(messages) = otg_messages(body)? {
        for msg in &messages {
            let role = js_prop_read(msg, "role")?.cloned();
            let role = role.unwrap_or_else(js_values::js::undefined);
            if otg_is(&role, "assistant") {
                let tcs = js_prop_read(msg, "tool_calls")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if js_truthy(&tcs) {
                    // `msg.tool_calls` truthy — for..of requires iterable;
                    // non-array truthy (e.g. object) throws in JS.
                    for tc in cc_iterate(&tcs, "msg.tool_calls")? {
                        let ty = js_prop_read(&tc, "type")?
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined);
                        let id = js_prop_read(&tc, "id")?
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined);
                        let fname = opt_chain_read(&tc, "function")?
                            .and_then(|f| opt_chain_read(f, "name").ok().flatten())
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined);
                        if otg_is(&ty, "function") && js_truthy(&id) && js_truthy(&fname) {
                            let key = js_prop_key(&id)?;
                            if let Some(slot) = tc_id2name.iter_mut().find(|(k, _)| *k == key) {
                                slot.1 = fname;
                            } else {
                                tc_id2name.push((key, fname));
                            }
                        }
                    }
                }
            }
        }
        // toolResponses cache — role === "tool" && msg.tool_call_id truthy.
        for msg in &messages {
            let role = js_prop_read(msg, "role")?.cloned();
            let role = role.unwrap_or_else(js_values::js::undefined);
            if otg_is(&role, "tool") {
                let tcid = js_prop_read(msg, "tool_call_id")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if js_truthy(&tcid) {
                    let key = js_prop_key(&tcid)?;
                    let content = js_prop_read(msg, "content")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    if let Some(slot) = tool_responses.iter_mut().find(|(k, _)| *k == key) {
                        slot.1.push(content);
                    } else {
                        tool_responses.push((key, vec![content]));
                    }
                }
            }
        }
    }

    let mut uniquifier = OtgUniquifier::new();

    if let Some(messages) = otg_messages(body)? {
        let msg_count = messages.len();
        for (i, msg) in messages.iter().enumerate() {
            let role = js_prop_read(msg, "role")?.cloned();
            let role = role.unwrap_or_else(js_values::js::undefined);
            let content = js_prop_read(msg, "content")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);

            if otg_is(&role, "system") && msg_count > 1 {
                // systemInstruction = { role: "user", parts: [{ text }] }
                let text = if js_typeof(&content) == "string" {
                    content.clone()
                } else {
                    val_of(&otg_extract_text_content(&content)?)
                };
                otg_set(
                    &mut result,
                    "systemInstruction",
                    otg_obj(vec![
                        ("role", val_of_str("user")),
                        ("parts", json!([{ "text": text }])),
                    ]),
                );
            } else if otg_is(&role, "user") || (otg_is(&role, "system") && msg_count == 1) {
                let parts = otg_convert_content_to_parts(&content)?;
                if !parts.is_empty()
                    && let Some(contents) = otg_child_get_mut(&mut result, "contents")
                    && let Value::Array(arr) = contents
                {
                    arr.push(otg_obj(vec![
                        ("role", val_of_str("user")),
                        ("parts", Value::Array(parts)),
                    ]));
                }
            } else if otg_is(&role, "assistant") {
                let mut parts: Vec<Value> = Vec::new();

                // reasoning_content → thought parts
                let reasoning = js_prop_read(msg, "reasoning_content")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if js_truthy(&reasoning) {
                    parts.push(otg_obj(vec![("thought", json!(true)), ("text", reasoning)]));
                    parts.push(otg_obj(vec![
                        ("thoughtSignature", sig_v.clone()),
                        ("text", val_of_str("")),
                    ]));
                }

                if js_truthy(&content) {
                    let text = if js_typeof(&content) == "string" {
                        content.clone()
                    } else {
                        val_of(&otg_extract_text_content(&content)?)
                    };
                    if js_truthy(&text) {
                        parts.push(otg_obj(vec![("text", text)]));
                    }
                }

                let tcs = js_prop_read(msg, "tool_calls")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if js_truthy(&tcs) && matches!(tcs, Value::Array(_)) {
                    // tool_calls && Array.isArray(tool_calls)
                    let mut tool_call_ids: Vec<(Value, Value, Value)> = Vec::new();
                    let mut first_function_call_seen = false;
                    if let Value::Array(tc_arr) = &tcs {
                        for tc in tc_arr {
                            let ty = js_prop_read(tc, "type")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            if !otg_is(&ty, "function") {
                                continue;
                            }
                            let fargs = opt_chain_read(tc, "function")?
                                .and_then(|f| opt_chain_read(f, "arguments").ok().flatten())
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            let args_src = otg_or(fargs, val_of_str("{}"));
                            let args = otg_try_parse_json(&args_src)?;

                            let tcid = js_prop_read(tc, "id")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            let cached_sig = if js_truthy(&tcid) {
                                ent.thought_sig(&tcid, session_id, model)?
                                    .unwrap_or(Value::Null)
                            } else {
                                Value::Null
                            };
                            // callSig = cachedSig || (!first ? signature : undefined)
                            let call_sig = if js_truthy(&cached_sig) {
                                cached_sig
                            } else if !first_function_call_seen {
                                sig_v.clone()
                            } else {
                                js_values::js::undefined()
                            };
                            first_function_call_seen = true;

                            let emit_id = uniquifier.next(&tcid);
                            // JS `tc.function.name` — NON-optional: throws
                            // TypeError when `function` is null/undefined.
                            let fval = js_prop_read(tc, "function")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            let fname = js_prop_read(&fval, "name")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            let fc_name = otg_sanitize_function_name(&fname)?;
                            let mut fc_obj = otg_obj(vec![
                                ("id", emit_id.clone()),
                                ("name", fc_name),
                                ("args", args),
                            ]);
                            // part = { functionCall: {...} }; if (callSig) part.thoughtSignature
                            let mut part =
                                otg_obj(vec![("functionCall", std::mem::take(&mut fc_obj))]);
                            if js_truthy(&call_sig) {
                                otg_set(&mut part, "thoughtSignature", call_sig);
                            }
                            parts.push(part);
                            let call_name = opt_chain_read(tc, "function")?
                                .and_then(|f| opt_chain_read(f, "name").ok().flatten())
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            tool_call_ids.push((tcid, emit_id, call_name));
                        }
                    }

                    if !parts.is_empty()
                        && let Some(contents_v) = otg_child_get_mut(&mut result, "contents")
                        && let Value::Array(arr) = contents_v
                    {
                        arr.push(otg_obj(vec![
                            ("role", val_of_str("model")),
                            ("parts", Value::Array(parts.clone())),
                        ]));
                    }

                    // hasActualResponses / isIntermediate
                    let is_intermediate = i < msg_count - 1;
                    let mut has_actual = false;
                    for (orig_id, _, _) in &tool_call_ids {
                        let okey = js_prop_key(orig_id)?;
                        let cursor = tool_response_cursor
                            .iter()
                            .find(|(k, _)| *k == okey)
                            .map(|(_, c)| *c)
                            .unwrap_or(0);
                        let qlen = tool_responses
                            .iter()
                            .find(|(k, _)| *k == okey)
                            .map(|(_, q)| q.len() as i64)
                            .unwrap_or(0);
                        if cursor < qlen {
                            has_actual = true;
                            break;
                        }
                    }

                    if has_actual || is_intermediate {
                        let mut tool_parts: Vec<Value> = Vec::new();
                        for (orig_id, emit_id, call_name) in &tool_call_ids {
                            let okey = js_prop_key(orig_id)?;
                            // queue = toolResponses[origId]; cursor
                            let queue = tool_responses
                                .iter()
                                .find(|(k, _)| *k == okey)
                                .map(|(_, q)| q.clone());
                            let cursor = tool_response_cursor
                                .iter()
                                .find(|(k, _)| *k == okey)
                                .map(|(_, c)| *c)
                                .unwrap_or(0);
                            let resp = if let Some(q) = &queue {
                                if cursor < q.len() as i64 {
                                    let r = q[cursor as usize].clone();
                                    // toolResponseCursor[origId] = cursor + 1
                                    if let Some(slot) =
                                        tool_response_cursor.iter_mut().find(|(k, _)| *k == okey)
                                    {
                                        slot.1 = cursor + 1;
                                    } else {
                                        tool_response_cursor.push((okey.clone(), cursor + 1));
                                    }
                                    r
                                } else {
                                    val_of_str("")
                                }
                            } else {
                                val_of_str("")
                            };

                            // name = callName || tcID2Name[origId]; fallback idParts
                            let mut name = if js_truthy(call_name) {
                                call_name.clone()
                            } else {
                                tc_id2name
                                    .iter()
                                    .find(|(k, _)| *k == okey)
                                    .map(|(_, v)| v.clone())
                                    .unwrap_or_else(js_values::js::undefined)
                            };
                            if !js_truthy(&name) {
                                // String(origId).split("-")
                                let s = js_to_string(orig_id)?;
                                let segs = otg_split(&s, "-");
                                if segs.len() > 2 {
                                    // slice(0,-2).join("-")
                                    let keep = &segs[..segs.len() - 2];
                                    let mut joined: Vec<u16> = Vec::new();
                                    for (si, seg) in keep.iter().enumerate() {
                                        if si > 0 {
                                            joined.extend(u16s("-"));
                                        }
                                        joined.extend(seg.iter().copied());
                                    }
                                    name = val_of(&joined);
                                } else {
                                    name = orig_id.clone();
                                }
                            }

                            let parsed = otg_try_parse_json(&resp)?;
                            let parsed_resp = if parsed == Value::Null {
                                otg_obj(vec![("result", resp.clone())])
                            } else if js_typeof(&parsed) != "object" {
                                otg_obj(vec![("result", parsed)])
                            } else {
                                parsed
                            };

                            tool_parts.push(otg_obj(vec![(
                                "functionResponse",
                                otg_obj(vec![
                                    ("id", emit_id.clone()),
                                    ("name", otg_sanitize_function_name(&name)?),
                                    ("response", otg_obj(vec![("result", parsed_resp)])),
                                ]),
                            )]));
                        }
                        if !tool_parts.is_empty()
                            && let Some(contents_v) = otg_child_get_mut(&mut result, "contents")
                            && let Value::Array(arr) = contents_v
                        {
                            arr.push(otg_obj(vec![
                                ("role", val_of_str("user")),
                                ("parts", Value::Array(tool_parts)),
                            ]));
                        }
                    }
                } else if !parts.is_empty()
                    && let Some(contents_v) = otg_child_get_mut(&mut result, "contents")
                    && let Value::Array(arr) = contents_v
                {
                    arr.push(otg_obj(vec![
                        ("role", val_of_str("model")),
                        ("parts", Value::Array(parts)),
                    ]));
                }
            }
        }
    }

    // Convert tools
    let tools_v = js_prop_read(body, "tools")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if js_truthy(&tools_v)
        && matches!(tools_v, Value::Array(_))
        && let Value::Array(t_arr) = &tools_v
        && !t_arr.is_empty()
    {
        let mut function_declarations: Vec<Value> = Vec::new();
        for t in t_arr {
            // `t.name && t.input_schema` — Claude-ish shape first.
            let tname = js_prop_read(t, "name")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let tis = js_prop_read(t, "input_schema")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            if js_truthy(&tname) && js_truthy(&tis) {
                let schema_src = otg_or(
                    tis,
                    otg_obj(vec![
                        ("type", val_of_str("object")),
                        ("properties", otg_obj(vec![])),
                    ]),
                );
                let cleaned = otg_clean_json_schema(&schema_src)?;
                let tdesc = js_prop_read(t, "description")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                function_declarations.push(otg_obj(vec![
                    ("name", otg_sanitize_function_name(&tname)?),
                    ("description", otg_or(tdesc, val_of_str(""))),
                    ("parameters", cleaned),
                ]));
            } else {
                let tty = js_prop_read(t, "type")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let tf = js_prop_read(t, "function")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if otg_is(&tty, "function") && js_truthy(&tf) {
                    let fn_params = js_prop_read(&tf, "parameters")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    let schema_src = otg_or(
                        fn_params,
                        otg_obj(vec![
                            ("type", val_of_str("object")),
                            ("properties", otg_obj(vec![])),
                        ]),
                    );
                    let cleaned = otg_clean_json_schema(&schema_src)?;
                    let fname = js_prop_read(&tf, "name")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    let fdesc = js_prop_read(&tf, "description")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    function_declarations.push(otg_obj(vec![
                        ("name", otg_sanitize_function_name(&fname)?),
                        ("description", otg_or(fdesc, val_of_str(""))),
                        ("parameters", cleaned),
                    ]));
                }
            }
        }
        if !function_declarations.is_empty() {
            otg_set(
                &mut result,
                "tools",
                json!([{ "functionDeclarations": function_declarations }]),
            );
        }
    }

    // result.contents = normalizeGeminiContents(result.contents, model)
    let contents_v = otg_read(&result, "contents")?;
    let normalized = otg_normalize_contents(&contents_v, model)?;
    otg_set(&mut result, "contents", normalized);
    Ok(result)
}
// ── envelopes + exports (openai-to-gemini.js tail) ───────────────────────────

/// `credentials?.projectId || generateProjectId()` — short-circuit: the
/// generator only runs (consuming rands+uuid) when projectId is falsy.
fn otg_project_id(credentials: &Value, ent: &mut OtgEntropy) -> Result<Value, String> {
    let pid = opt_chain_read(credentials, "projectId")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if js_truthy(&pid) {
        return Ok(pid);
    }
    ent.generate_project_id()
}

/// `toNumericSessionId(credentials?._clientSessionId) || fallback`.
/// fallback: AG → deriveSessionId(email || connectionId) (real-random inside
/// session-manager; unreachable in recorded cases because _clientSessionId is
/// always numeric), CLI → generateSessionId() (uuid + now).
fn otg_session_id(
    credentials: &Value,
    is_antigravity: bool,
    ent: &mut OtgEntropy,
) -> Result<Value, String> {
    let csid = opt_chain_read(credentials, "_clientSessionId")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let num = session_mgr::to_numeric_session_id(&csid)?;
    if js_truthy(&num) {
        return Ok(num);
    }
    if is_antigravity {
        let email = opt_chain_read(credentials, "email")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let cid = opt_chain_read(credentials, "connectionId")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let arg = if js_truthy(&email) { email } else { cid };
        let id = session_mgr::derive_session_id_value(&arg)?;
        return Ok(val_of_str(&id));
    }
    ent.generate_session_id()
}

/// wrapInCloudCodeEnvelope(model, geminiCLI, credentials, isAntigravity)
fn otg_wrap_envelope(
    model: &Value,
    gemini_cli: &Value,
    credentials: &Value,
    is_antigravity: bool,
    ent: &mut OtgEntropy,
) -> Result<Value, String> {
    let project = otg_project_id(credentials, ent)?;
    // requestId: isAntigravity ? `agent-${generateUUID()}` : generateRequestId()
    // — both consume exactly one uuid and produce "agent-<uuid>".
    let request_id = ent.agent_id()?;
    let session_id = otg_session_id(credentials, is_antigravity, ent)?;

    let get = |k: &str| -> Result<Value, String> { otg_read(gemini_cli, k) };
    let mut request = otg_obj(vec![
        ("sessionId", session_id),
        ("contents", get("contents")?),
        ("systemInstruction", get("systemInstruction")?),
        ("generationConfig", get("generationConfig")?),
        ("tools", get("tools")?),
    ]);
    if !is_antigravity {
        otg_set(&mut request, "safetySettings", get("safetySettings")?);
    }
    // `geminiCLI.tools?.length > 0`
    let tools_v = get("tools")?;
    if let Value::Array(t) = &tools_v
        && !t.is_empty()
    {
        otg_set(
            &mut request,
            "toolConfig",
            otg_obj(vec![(
                "functionCallingConfig",
                otg_obj(vec![("mode", val_of_str("VALIDATED"))]),
            )]),
        );
    }

    Ok(otg_obj(vec![
        ("project", project),
        ("model", model.clone()),
        (
            "userAgent",
            val_of_str(if is_antigravity {
                "antigravity"
            } else {
                "gemini-cli"
            }),
        ),
        ("requestId", request_id),
        ("request", request),
    ]))
}

/// impl_openaiToGeminiCLIRequest — base with CLI signature, sessionId=null,
/// then the second schema-clean pass over tools[0].functionDeclarations.
fn otg_cli_inner(
    model: &Value,
    body: &Value,
    stream: &Value,
    ent: &mut OtgEntropy,
) -> Result<Value, String> {
    let null_v = Value::Null;
    let mut gemini = otg_base(model, body, stream, OTG_CLI_SIGNATURE, &null_v, ent)?;

    // `gemini.tools?.[0]?.functionDeclarations` — optional chain + index.
    let tools = opt_chain_read(&gemini, "tools")?;
    let fds = match tools {
        Some(t) => {
            let first = if let Value::Array(a) = t {
                a.first()
            } else {
                None
            };
            match first {
                Some(f0) => opt_chain_read(f0, "functionDeclarations")?,
                None => None,
            }
        }
        None => None,
    };
    if let Some(fds_v) = fds {
        // `for (const fn of gemini.tools[0].functionDeclarations)`
        let fns = cc_iterate(&fds_v.clone(), "gemini.tools[0].functionDeclarations")?;
        // Mutable access path: tools -> [0] -> functionDeclarations -> [i]
        let tools_slot = otg_child_get_mut(&mut gemini, "tools");
        if let Some(Value::Array(tarr)) = tools_slot
            && let Some(Value::Object(f0)) = tarr.first_mut()
            && let Some(Value::Array(fdecl)) = f0.get_mut("functionDeclarations")
        {
            for (i, fname_v) in fns.iter().enumerate() {
                let Some(fn_obj) = fdecl.get_mut(i) else {
                    break;
                };
                let params = js_prop_read(fn_obj, "parameters")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                if js_truthy(&params) {
                    // fn.parameters = cleanJSONSchemaForAntigravity(fn.parameters)
                    let cleaned = otg_clean_json_schema(&params)?;
                    if let Value::Object(m) = fn_obj {
                        m.insert("parameters".to_string(), cleaned);
                    }
                }
                let _ = fname_v;
            }
        }
    }
    Ok(gemini)
}

/// isClaudeModel(model) — `model.toLowerCase().includes("claude")`.
fn otg_is_claude_model(model: &Value) -> Result<bool, String> {
    if model == &Value::Null {
        return Err("Cannot read properties of null (reading 'toLowerCase')".into());
    }
    if js_values::js::is_undefined(model) {
        return Err("Cannot read properties of undefined (reading 'toLowerCase')".into());
    }
    if js_typeof(model) != "string" {
        return Err("TypeError: model.toLowerCase is not a function".into());
    }
    Ok(units_str(&string_units_of(model))
        .to_lowercase()
        .contains("claude"))
}

/// wrapInCloudCodeEnvelopeForClaude(model, claudeRequest, credentials)
fn otg_wrap_claude_envelope(
    model: &Value,
    claude_request: &Value,
    credentials: &Value,
    ent: &mut OtgEntropy,
) -> Result<Value, String> {
    let sig_v = val_of_str(OTG_AG_SIGNATURE);
    let project = otg_project_id(credentials, ent)?;
    let request_id = ent.agent_id()?;
    let session_id = otg_session_id(credentials, true, ent)?;

    // generationConfig: temperature || 1, maxOutputTokens || 4096
    let temp = js_prop_read(claude_request, "temperature")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let max_tok = js_prop_read(claude_request, "max_tokens")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let generation_config = otg_obj(vec![
        ("temperature", otg_or(temp, json!(1))),
        ("maxOutputTokens", otg_or(max_tok, json!(4096))),
    ]);

    let mut request = otg_obj(vec![
        ("sessionId", session_id),
        ("contents", json!([])),
        ("generationConfig", generation_config),
    ]);

    // toolUseIdToName map
    let mut tool_use_id_to_name: Vec<(String, Value)> = Vec::new();
    let cr_messages = js_prop_read(claude_request, "messages")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if js_truthy(&cr_messages)
        && matches!(cr_messages, Value::Array(_))
        && let Value::Array(msgs) = &cr_messages
    {
        for msg in msgs {
            let content = js_prop_read(msg, "content")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            if matches!(content, Value::Array(_))
                && let Value::Array(blocks) = &content
            {
                for block in blocks {
                    let bty = js_prop_read(block, "type")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    let bid = js_prop_read(block, "id")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    let bname = js_prop_read(block, "name")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    if otg_is(&bty, "tool_use") && js_truthy(&bid) && js_truthy(&bname) {
                        let key = js_prop_key(&bid)?;
                        if let Some(slot) = tool_use_id_to_name.iter_mut().find(|(k, _)| *k == key)
                        {
                            slot.1 = bname;
                        } else {
                            tool_use_id_to_name.push((key, bname));
                        }
                    }
                }
            }
        }
    }

    // Convert Claude messages → Gemini contents (pushed into request.contents)
    if js_truthy(&cr_messages)
        && matches!(cr_messages, Value::Array(_))
        && let Value::Array(msgs) = &cr_messages
    {
        for msg in msgs {
            let mut parts: Vec<Value> = Vec::new();
            let content = js_prop_read(msg, "content")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            if matches!(content, Value::Array(_)) {
                if let Value::Array(blocks) = &content {
                    let mut first_tool_use_seen = false;
                    for block in blocks {
                        let bty = js_prop_read(block, "type")?
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined);
                        if otg_is(&bty, "text") {
                            parts.push(otg_obj(vec![(
                                "text",
                                js_prop_read(block, "text")?
                                    .cloned()
                                    .unwrap_or_else(js_values::js::undefined),
                            )]));
                        } else if otg_is(&bty, "tool_use") {
                            let bid = js_prop_read(block, "id")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            let csid = opt_chain_read(credentials, "_clientSessionId")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            let cached_sig = if js_truthy(&bid) {
                                ent.thought_sig(&bid, &csid, model)?.unwrap_or(Value::Null)
                            } else {
                                Value::Null
                            };
                            let call_sig = if js_truthy(&cached_sig) {
                                cached_sig
                            } else if !first_tool_use_seen {
                                sig_v.clone()
                            } else {
                                js_values::js::undefined()
                            };
                            first_tool_use_seen = true;
                            let bname = js_prop_read(block, "name")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            let binput = js_prop_read(block, "input")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            let mut part = otg_obj(vec![(
                                "functionCall",
                                otg_obj(vec![
                                    ("id", bid),
                                    ("name", otg_sanitize_function_name(&bname)?),
                                    ("args", otg_or(binput, otg_obj(vec![]))),
                                ]),
                            )]);
                            if js_truthy(&call_sig) {
                                otg_set(&mut part, "thoughtSignature", call_sig);
                            }
                            parts.push(part);
                        } else if otg_is(&bty, "tool_result") {
                            let mut content_v = js_prop_read(block, "content")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            if matches!(content_v, Value::Array(_)) {
                                // map(c => c.type === "text" ? c.text : JSON.stringify(c)).join("\n")
                                if let Value::Array(carr) = &content_v {
                                    let mut mapped: Vec<Value> = Vec::new();
                                    for c in carr {
                                        let cty = js_prop_read(c, "type")?
                                            .cloned()
                                            .unwrap_or_else(js_values::js::undefined);
                                        if otg_is(&cty, "text") {
                                            mapped.push(
                                                js_prop_read(c, "text")?
                                                    .cloned()
                                                    .unwrap_or_else(js_values::js::undefined),
                                            );
                                        } else {
                                            match js_json_stringify(c)? {
                                                Some(u) => mapped.push(val_of(&u)),
                                                None => mapped.push(js_values::js::undefined()),
                                            }
                                        }
                                    }
                                    content_v = val_of(&cc_join(&mapped, "\n")?);
                                }
                            }
                            // resolvedName lookup
                            let tuid = js_prop_read(block, "tool_use_id")?
                                .cloned()
                                .unwrap_or_else(js_values::js::undefined);
                            let tkey = js_prop_key(&tuid)?;
                            let looked_up = tool_use_id_to_name
                                .iter()
                                .find(|(k, _)| *k == tkey)
                                .map(|(_, v)| v.clone())
                                .unwrap_or_else(js_values::js::undefined);
                            let resolved_name = if js_truthy(&looked_up) {
                                otg_sanitize_function_name(&looked_up)?
                            } else {
                                val_of_str("tool")
                            };
                            let parsed = otg_try_parse_json(&content_v)?;
                            let result_v = otg_or(parsed, content_v.clone());
                            parts.push(otg_obj(vec![(
                                "functionResponse",
                                otg_obj(vec![
                                    ("id", tuid),
                                    ("name", resolved_name),
                                    ("response", otg_obj(vec![("result", result_v)])),
                                ]),
                            )]));
                        }
                    }
                }
            } else if js_typeof(&content) == "string" {
                parts.push(otg_obj(vec![("text", content)]));
            }

            if !parts.is_empty() {
                let role_v = js_prop_read(msg, "role")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let gemini_role = if otg_is(&role_v, "assistant") {
                    val_of_str("model")
                } else {
                    val_of_str("user")
                };
                if let Some(req_contents) = otg_child_get_mut(&mut request, "contents")
                    && let Value::Array(arr) = req_contents
                {
                    arr.push(otg_obj(vec![
                        ("role", gemini_role),
                        ("parts", Value::Array(parts)),
                    ]));
                }
            }
        }
    }

    // Claude tools → functionDeclarations (+ toolConfig together)
    let cr_tools = js_prop_read(claude_request, "tools")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    if js_truthy(&cr_tools)
        && matches!(cr_tools, Value::Array(_))
        && let Value::Array(tarr) = &cr_tools
    {
        let mut function_declarations: Vec<Value> = Vec::new();
        for tool in tarr {
            let tname = js_prop_read(tool, "name")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let tis = js_prop_read(tool, "input_schema")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            if js_truthy(&tname) && js_truthy(&tis) {
                // cleanJSONSchemaForAntigravity(tool.input_schema) — mutates
                // in place in JS; equivalent via clone here.
                let cleaned = otg_clean_json_schema(&tis)?;
                let tdesc = js_prop_read(tool, "description")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                function_declarations.push(otg_obj(vec![
                    ("name", otg_sanitize_function_name(&tname)?),
                    ("description", otg_or(tdesc, val_of_str(""))),
                    ("parameters", cleaned),
                ]));
            }
        }
        if !function_declarations.is_empty() {
            otg_set(
                &mut request,
                "tools",
                json!([{ "functionDeclarations": function_declarations }]),
            );
            otg_set(
                &mut request,
                "toolConfig",
                otg_obj(vec![(
                    "functionCallingConfig",
                    otg_obj(vec![("mode", val_of_str("VALIDATED"))]),
                )]),
            );
        }
    }

    // system parts
    let cr_system = js_prop_read(claude_request, "system")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let mut system_parts: Vec<Value> = Vec::new();
    if js_truthy(&cr_system) {
        if matches!(cr_system, Value::Array(_)) {
            if let Value::Array(blocks) = &cr_system {
                for block in blocks {
                    let btext = js_prop_read(block, "text")?
                        .cloned()
                        .unwrap_or_else(js_values::js::undefined);
                    if js_truthy(&btext) {
                        system_parts.push(otg_obj(vec![("text", btext)]));
                    }
                }
            }
        } else if js_typeof(&cr_system) == "string" {
            system_parts.push(otg_obj(vec![("text", cr_system.clone())]));
        }
    }
    if !system_parts.is_empty() {
        otg_set(
            &mut request,
            "systemInstruction",
            otg_obj(vec![
                ("role", val_of_str("user")),
                ("parts", Value::Array(system_parts)),
            ]),
        );
    }

    // envelope.request.contents = normalizeGeminiContents(...)
    let contents_v = otg_read(&request, "contents")?;
    let normalized = otg_normalize_contents(&contents_v, model)?;
    otg_set(&mut request, "contents", normalized);

    Ok(otg_obj(vec![
        ("project", project),
        ("model", model.clone()),
        ("userAgent", val_of_str("antigravity")),
        ("requestId", request_id),
        ("request", request),
    ]))
}

// ── staged exports ───────────────────────────────────────────────────────────

/// openaiToGeminiRequest(model, body, stream, credentials)
pub fn openai_to_gemini_request_value(
    model: Value,
    body: Value,
    stream: Value,
    credentials: Value,
    entropy: Value,
) -> Result<Value, String> {
    let mut ent = OtgEntropy::new(&entropy)?;
    let csid = opt_chain_read(&credentials, "_clientSessionId")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    otg_base(&model, &body, &stream, OTG_AG_SIGNATURE, &csid, &mut ent)
}

/// openaiToGeminiCLIRequest — the registered lambda:
/// wrapInCloudCodeEnvelope(model, inner(m,b,s), credentials).
pub fn openai_to_gemini_cli_request_value(
    model: Value,
    body: Value,
    stream: Value,
    credentials: Value,
    entropy: Value,
) -> Result<Value, String> {
    let mut ent = OtgEntropy::new(&entropy)?;
    let gemini = otg_cli_inner(&model, &body, &stream, &mut ent)?;
    otg_wrap_envelope(&model, &gemini, &credentials, false, &mut ent)
}

/// openaiToAntigravityRequest — claude models delegate to
/// openaiToClaudeRequestForAntigravity + wrapInCloudCodeEnvelopeForClaude;
/// others take the CLI inner + antigravity envelope.
pub fn openai_to_antigravity_request_value(
    model: Value,
    body: Value,
    stream: Value,
    credentials: Value,
    entropy: Value,
) -> Result<Value, String> {
    let mut ent = OtgEntropy::new(&entropy)?;
    if otg_is_claude_model(&model)? {
        let max_out = ent
            .ent_prop("maxOutput")?
            .unwrap_or_else(js_values::js::undefined);
        let env = otg_obj(vec![("maxOutput", max_out)]);
        let claude = crate::openai::openai_to_claude_request::openai_to_claude_request_for_antigravity_value(
            model.clone(),
            body.clone(),
            stream.clone(),
            env,
        )?;
        return otg_wrap_claude_envelope(&model, &claude, &credentials, &mut ent);
    }
    let gemini = otg_cli_inner(&model, &body, &stream, &mut ent)?;
    otg_wrap_envelope(&model, &gemini, &credentials, true, &mut ent)
}

/// Typed wrapper over the `openai_to_gemini_request_value` engine (former micro-crate lib API).
pub fn openai_to_gemini_request(
    model: &Value,
    body: &Value,
    stream: &Value,
    credentials: &Value,
    entropy: &Value,
) -> Result<Value, String> {
    openai_to_gemini_request_value(
        model.clone(),
        body.clone(),
        stream.clone(),
        credentials.clone(),
        entropy.clone(),
    )
}

/// Typed wrapper over the `openai_to_gemini_cli_request_value` engine (former micro-crate lib API).
pub fn openai_to_gemini_cli_request(
    model: &Value,
    body: &Value,
    stream: &Value,
    credentials: &Value,
    entropy: &Value,
) -> Result<Value, String> {
    openai_to_gemini_cli_request_value(
        model.clone(),
        body.clone(),
        stream.clone(),
        credentials.clone(),
        entropy.clone(),
    )
}

/// Typed wrapper over the `openai_to_antigravity_request_value` engine (former micro-crate lib API).
pub fn openai_to_antigravity_request(
    model: &Value,
    body: &Value,
    stream: &Value,
    credentials: &Value,
    entropy: &Value,
) -> Result<Value, String> {
    openai_to_antigravity_request_value(
        model.clone(),
        body.clone(),
        stream.clone(),
        credentials.clone(),
        entropy.clone(),
    )
}
