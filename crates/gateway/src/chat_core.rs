//! The Rust port of `open-sse/handlers/chatCore/`.
//!
//!
//! `Date.now()`/`new Date()` read `pinned::now_ms()` (`src/port/pinned.rs`, written for

mod pinned;

use serde_json::{Map, Value, json};

// ── JS value helpers ─────────────────────────────────────────────────────────

// Marker detection lives in `js-values` (`js_values::js::marker_tag`);
/// this thin alias keeps the many local call sites unchanged.
fn marker(v: &Value) -> Option<(&str, &Value)> {
    js_values::js::marker_tag(v)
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
/// Optional-chain read `v?.key`: nullish receiver → absent (no throw);
/// primitives box → absent; otherwise own-prop read.
fn opt_chain_read<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    if loose_nullish(v) {
        return Ok(None);
    }
    js_prop_read(v, key)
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

// ── chat-core domain ────────────────────────────────────────────────────────

/// `open-sse/handlers/chatCore/requestDetail.js:5-14` — OPTIONAL_PARAMS order
/// is observable (insertion order of the result object).
const OPTIONAL_PARAMS: [&str; 24] = [
    "temperature",
    "top_p",
    "top_k",
    "max_tokens",
    "max_completion_tokens",
    "thinking",
    "reasoning",
    "enable_thinking",
    "presence_penalty",
    "frequency_penalty",
    "seed",
    "stop",
    "tools",
    "tool_choice",
    "response_format",
    "prediction",
    "store",
    "metadata",
    "n",
    "logprobs",
    "top_logprobs",
    "logit_bias",
    "user",
    "parallel_tool_calls",
];

fn is_undef(v: &Value) -> bool {
    js_typeof(v) == "undefined"
}

/// `v === s` where `s` is a string literal — only string-typed `v` can match.
fn fmt_is(v: &Value, s: &str) -> bool {
    js_typeof(v) == "string" && units_str(&string_units_of(v)) == s
}

/// JS `===` over the wire domain (objects compare structurally — identity is
/// not representable; documented approximation shared with sibling crates).
fn strict_eq(a: &Value, b: &Value) -> bool {
    match (js_typeof(a), js_typeof(b)) {
        ("number", "number") => js_to_number(a) == js_to_number(b),
        ("string", "string") => string_units_of(a) == string_units_of(b),
        ("boolean", "boolean") | ("undefined", "undefined") | ("bigint", "bigint") => a == b,
        ("object", "object") => a == b,
        _ => false,
    }
}

/// `a?.b?.c…` optional-chain read, cloned. Nullish at any hop → `None`.
fn opt_path(v: &Value, path: &[&str]) -> Result<Option<Value>, String> {
    let mut cur = v;
    for k in path {
        match opt_chain_read(cur, k)? {
            Some(n) => cur = n,
            None => return Ok(None),
        }
    }
    Ok(Some(cur.clone()))
}

/// `v.k ?? fallback-chain…` — first prop that is neither null nor undefined.
fn nn_prop<'a>(v: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    Ok(js_prop_read(v, key)?.filter(|x| !loose_nullish(x)))
}

/// `u.k1 ?? u.k2 ?? … ?? default` over plain prop reads (u is never nullish —
/// callers pass `x || {}`).
fn nullish_chain(u: &Value, keys: &[&str], default: Value) -> Result<Value, String> {
    for k in keys {
        if let Some(v) = nn_prop(u, k)? {
            return Ok(v.clone());
        }
    }
    Ok(default)
}

/// Template-literal `${v}` → JS ToString → UTF-16-lossy String.
fn tpl(v: &Value) -> Result<String, String> {
    Ok(units_str(&js_to_string(v)?))
}

fn now_ms_value() -> Value {
    js_values::js::number(pinned::now_ms())
}

fn now_sec_value() -> Value {
    js_values::js::number((pinned::now_ms() / 1000.0).floor())
}

fn now_ms_string() -> String {
    js_values::js::number_to_string(pinned::now_ms())
}

/// `new Date(v).getTime()` — number→ms, string→ISO-8601 parse (subset of V8
/// Date.parse; non-ISO strings → NaN, documented approximation), $date marker
/// → its payload, boolean/null → ToNumber, bigint → TypeError.
fn js_new_date_ms(v: &Value) -> Result<f64, String> {
    match js_typeof(v) {
        "number" | "boolean" => Ok(js_to_number(v)),
        "undefined" => Ok(f64::NAN),
        "bigint" => Err("TypeError: Cannot convert a BigInt value to a number".into()),
        "string" => {
            let s = units_str(&string_units_of(v));
            Ok(date_ms(&json!({ "$date": s })).unwrap_or(f64::NAN))
        }
        "object" => {
            if let Some(m) = mark(v, "$date") {
                return Ok(date_ms(&json!({ "$date": m.clone() })).unwrap_or(f64::NAN));
            }
            if v == &Value::Null {
                return Ok(0.0);
            }
            Ok(f64::NAN)
        }
        _ => Ok(f64::NAN),
    }
}

/// `Math.floor(ms / 1000)` as a JS number Value.
fn created_seconds_from_ms(ms: f64) -> Value {
    js_values::js::number((ms / 1000.0).floor())
}

/// `new Date().toISOString()` — valid ms only (the pinned/real clock always is).
fn now_iso() -> Result<String, String> {
    let ms = pinned::now_ms();
    if !ms.is_finite() || ms < -8_640_000_000_000_000.0 || ms > 8_640_000_000_000_000.0 {
        return Err("RangeError: Invalid time value".into());
    }
    let days = (ms / 86_400_000.0).floor();
    let rem = ms - days * 86_400_000.0;
    // civil-from-days (Howard Hinnant), inverse of days-from-civil
    let z = days as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    if m <= 2 {
        y += 1;
    }
    let (h, mi) = (
        (rem / 3_600_000.0) as i64,
        ((rem % 3_600_000.0) / 60_000.0) as i64,
    );
    let (s, msec) = (((rem % 60_000.0) / 1000.0) as i64, (rem % 1000.0) as i64);
    Ok(format!(
        "{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{msec:03}Z"
    ))
}

/// `for (const x of v)` — arrays yield items, strings yield chars, $set yields
/// items, $map yields [k,v] pairs, $bytes/$buffer yield byte numbers.
/// `desc` is the V8 "X is not iterable" source text approximation.
fn for_of(v: &Value, desc: &str) -> Result<Vec<Value>, String> {
    match js_typeof(v) {
        "object" => {
            if v == &Value::Null {
                return Err(format!("TypeError: {desc} is not iterable"));
            }
            if let Value::Array(a) = v {
                return Ok(a.clone());
            }
            if let Some(tag) = marker(v).map(|(k, _)| k) {
                if tag == "$set"
                    && let Some(items) = mark(v, "$set").and_then(|x| x.as_array())
                {
                    return Ok(items.clone());
                }
                if tag == "$map"
                    && let Some(pairs) = mark(v, "$map").and_then(|x| x.as_array())
                {
                    return Ok(pairs.clone());
                }
                if (tag == "$bytes" || tag == "$buffer")
                    && let Some(b) = mark(v, tag).and_then(|x| x.as_array())
                {
                    return Ok(b
                        .iter()
                        .map(|n| n.as_u64().map(|u| json!(u)).unwrap_or(Value::Null))
                        .collect());
                }
            }
            Err(format!("TypeError: {desc} is not iterable"))
        }
        "string" => {
            let s = units_str(&string_units_of(v));
            Ok(s.chars().map(|c| json!(c.to_string())).collect())
        }
        _ => Err(format!("TypeError: {desc} is not iterable")),
    }
}

/// `JSON.stringify(v)` → JS string Value, or `undefined` when stringify
/// returns undefined (functions/symbols/undefined top-level).
fn js_stringify_value(v: &Value) -> Result<Value, String> {
    match js_json_stringify(v)? {
        Some(units) => Ok(val_of(&units)),
        None => Ok(js_values::js::undefined()),
    }
}

/// `customToolNames?.has(name)` — $set/$map markers implement `has`;
/// nullish → `undefined` (falsy); anything else → TypeError (no `.has`).
fn custom_tool_names_has(custom_tool_names: &Value, name: &Value) -> Result<Value, String> {
    if loose_nullish(custom_tool_names) || is_undef(custom_tool_names) {
        return Ok(js_values::js::undefined());
    }
    if let Some((tag, _)) = marker(custom_tool_names) {
        match tag {
            "$set" => return Ok(json!(ors_set_has(custom_tool_names, name)?)),
            "$map" => return Ok(json!(ors_map_has(custom_tool_names, name)?)),
            _ => {}
        }
    }
    Err("TypeError: customToolNames.has is not a function".into())
}

fn truthy_or(v: Option<&Value>, default: Value) -> Value {
    match v {
        Some(x) if js_truthy(x) => x.clone(),
        _ => default,
    }
}

fn prop_or_undef(v: &Value, key: &str) -> Result<Value, String> {
    Ok(match js_prop_read(v, key)? {
        Some(x) if js_truthy(x) => x.clone(),
        _ => js_values::js::undefined(),
    })
}

/// `{...overrides}` own-enumerable entries in JS key order.
fn spread_entries(overrides: Option<&Value>) -> Result<Vec<(String, Value)>, String> {
    let Some(v) = overrides else {
        return Ok(Vec::new());
    };
    if is_undef(v) || v == &Value::Null {
        return Ok(Vec::new());
    }
    match js_typeof(v) {
        "object" => {
            if let Value::Object(m) = v {
                if marker(v).map(|(k, _)| k) == Some("$map")
                    || marker(v).map(|(k, _)| k) == Some("$set")
                {
                    return Ok(Vec::new()); // Map/Set have no own enumerable string keys
                }
                let mut out = Vec::new();
                for k in js_own_keys_ordered(v) {
                    if let Some(val) = m.get(&k) {
                        out.push((k, val.clone()));
                    }
                }
                return Ok(out);
            }
            if let Value::Array(a) = v {
                return Ok(a
                    .iter()
                    .enumerate()
                    .map(|(i, x)| (i.to_string(), x.clone()))
                    .collect());
            }
            Ok(Vec::new())
        }
        "string" => {
            // {..."ab"} → {"0":"a","1":"b"} over UTF-16 code units
            let units = string_units_of(v);
            Ok(units
                .iter()
                .enumerate()
                .map(|(i, u)| (i.to_string(), val_of(&[*u])))
                .collect())
        }
        _ => Ok(Vec::new()),
    }
}

// ---------------------------------------------------------------------------
// requestDetail.js
// ---------------------------------------------------------------------------

pub fn extract_request_config_value(body: Value, stream: Value) -> Result<Value, String> {
    // const config = { messages: body.messages || [], model: body.model, stream };
    let messages = truthy_or(js_prop_read(&body, "messages")?, json!([]));
    let model = js_prop_read(&body, "model")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let mut m = Map::new();
    js_set(&mut m, "messages", messages);
    js_set(&mut m, "model", model);
    js_set(&mut m, "stream", stream);
    for p in OPTIONAL_PARAMS {
        // `body[param] !== undefined`
        if let Some(v) = js_prop_read(&body, p)?
            && !is_undef(v)
        {
            js_set(&mut m, p, v.clone());
        }
    }
    Ok(Value::Object(m))
}

pub fn extract_usage_from_response_value(response_body: Value) -> Result<Value, String> {
    if !js_truthy(&response_body) || js_typeof(&response_body) != "object" {
        return Ok(Value::Null);
    }

    // Claude / OpenAI-Responses branch: usage.input_tokens !== undefined
    let claude_input = opt_path(&response_body, &["usage", "input_tokens"])?;
    if let Some(v) = &claude_input
        && !is_undef(v)
    {
        let usage = opt_read(&response_body, "usage")?.unwrap_or_else(|| json!({}));
        let pick = |k: &str, or_zero: bool| -> Result<Value, String> {
            let v = js_prop_read(&usage, k)?.cloned();
            Ok(match v {
                Some(x) if js_truthy(&x) => x,
                _ if or_zero => json!(0),
                _ => js_values::js::undefined(),
            })
        };
        // cached_tokens: `usage.cached_tokens ?? usage.input_tokens_details?.cached_tokens`
        let cached = match nn_prop(&usage, "cached_tokens")? {
            Some(v) => v.clone(),
            None => opt_path(&usage, &["input_tokens_details", "cached_tokens"])?
                .unwrap_or_else(js_values::js::undefined),
        };
        let mut m = Map::new();
        js_set(&mut m, "prompt_tokens", pick("input_tokens", true)?);
        js_set(&mut m, "completion_tokens", pick("output_tokens", true)?);
        js_set(&mut m, "cached_tokens", cached);
        js_set(
            &mut m,
            "cache_read_input_tokens",
            js_prop_read(&usage, "cache_read_input_tokens")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined),
        );
        js_set(
            &mut m,
            "cache_creation_input_tokens",
            js_prop_read(&usage, "cache_creation_input_tokens")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined),
        );
        return Ok(Value::Object(m));
    }

    // OpenAI branch: usage.prompt_tokens !== undefined
    let oai_input = opt_path(&response_body, &["usage", "prompt_tokens"])?;
    if let Some(v) = &oai_input
        && !is_undef(v)
    {
        let usage = opt_read(&response_body, "usage")?.unwrap_or_else(|| json!({}));
        let pick = |k: &str| -> Result<Value, String> {
            Ok(match js_prop_read(&usage, k)?.cloned() {
                Some(x) if js_truthy(&x) => x,
                _ => json!(0),
            })
        };
        let cached = match nn_prop(&usage, "cached_tokens")? {
            Some(v) => v.clone(),
            None => opt_path(&usage, &["prompt_tokens_details", "cached_tokens"])?
                .unwrap_or_else(js_values::js::undefined),
        };
        let reasoning = opt_path(&usage, &["completion_tokens_details", "reasoning_tokens"])?
            .unwrap_or_else(js_values::js::undefined);
        let mut m = Map::new();
        js_set(&mut m, "prompt_tokens", pick("prompt_tokens")?);
        js_set(&mut m, "completion_tokens", pick("completion_tokens")?);
        js_set(&mut m, "cached_tokens", cached);
        js_set(&mut m, "reasoning_tokens", reasoning);
        return Ok(Value::Object(m));
    }

    // Gemini / Antigravity: usageMetadata || response?.usageMetadata
    let um = {
        let a = js_prop_read(&response_body, "usageMetadata")?.cloned();
        match a {
            Some(x) if js_truthy(&x) => Some(x),
            _ => opt_path(&response_body, &["response", "usageMetadata"])?,
        }
    };
    if let Some(usage_metadata) = um
        && js_truthy(&usage_metadata)
    {
        let gpick = |k: &str| -> Result<Value, String> {
            Ok(match js_prop_read(&usage_metadata, k)?.cloned() {
                Some(x) if js_truthy(&x) => x,
                _ => json!(0),
            })
        };
        let mut m = Map::new();
        js_set(&mut m, "prompt_tokens", gpick("promptTokenCount")?);
        js_set(&mut m, "completion_tokens", gpick("candidatesTokenCount")?);
        js_set(&mut m, "cached_tokens", gpick("cachedContentTokenCount")?);
        js_set(&mut m, "reasoning_tokens", gpick("thoughtsTokenCount")?);
        return Ok(Value::Object(m));
    }

    // Ollama: done === true && (prompt_eval_count|eval_count !== undefined)
    let done_true =
        matches!(js_prop_read(&response_body, "done")?, Some(v) if v == &Value::Bool(true));
    let pe = js_prop_read(&response_body, "prompt_eval_count")?;
    let ec = js_prop_read(&response_body, "eval_count")?;
    let pe_def = matches!(pe, Some(v) if !is_undef(v));
    let ec_def = matches!(ec, Some(v) if !is_undef(v));
    if done_true && (pe_def || ec_def) {
        let pick0 = |v: Option<&Value>| -> Value {
            match v {
                Some(x) if js_truthy(x) => x.clone(),
                _ => json!(0),
            }
        };
        let prompt = pick0(pe);
        let completion = pick0(ec);
        let cached = pick0(js_prop_read(&response_body, "prompt_eval_cached_count")?);
        let total = js_add(&prompt, &completion)?;
        let mut m = Map::new();
        js_set(&mut m, "prompt_tokens", prompt);
        js_set(&mut m, "completion_tokens", completion);
        js_set(&mut m, "total_tokens", total);
        js_set(&mut m, "cached_tokens", cached);
        return Ok(Value::Object(m));
    }

    Ok(Value::Null)
}

pub fn build_request_detail_value(base: Value, overrides: Option<Value>) -> Result<Value, String> {
    let mut m = Map::new();
    // provider: base.provider || "unknown" — `base.provider` throws on nullish base.
    js_set(
        &mut m,
        "provider",
        truthy_or(js_prop_read(&base, "provider")?, json!("unknown")),
    );
    js_set(
        &mut m,
        "model",
        truthy_or(js_prop_read(&base, "model")?, json!("unknown")),
    );
    // connectionId: base.connectionId || undefined
    js_set(
        &mut m,
        "connectionId",
        prop_or_undef(&base, "connectionId")?,
    );
    js_set(&mut m, "timestamp", json!(now_iso()?));
    // latency: base.latency || { ttft: 0, total: 0 }
    js_set(
        &mut m,
        "latency",
        truthy_or(
            js_prop_read(&base, "latency")?,
            json!({ "ttft": 0, "total": 0 }),
        ),
    );
    // tokens: base.tokens || { prompt_tokens: 0, completion_tokens: 0 }
    js_set(
        &mut m,
        "tokens",
        truthy_or(
            js_prop_read(&base, "tokens")?,
            json!({ "prompt_tokens": 0, "completion_tokens": 0 }),
        ),
    );
    // request: base.request — no fallback; absent → undefined
    js_set(
        &mut m,
        "request",
        js_prop_read(&base, "request")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined),
    );
    js_set(
        &mut m,
        "providerRequest",
        truthy_or(js_prop_read(&base, "providerRequest")?, Value::Null),
    );
    js_set(
        &mut m,
        "providerResponse",
        truthy_or(js_prop_read(&base, "providerResponse")?, Value::Null),
    );
    js_set(
        &mut m,
        "response",
        truthy_or(js_prop_read(&base, "response")?, json!({})),
    );
    js_set(&mut m, "pxpipe", prop_or_undef(&base, "pxpipe")?);
    js_set(
        &mut m,
        "status",
        truthy_or(js_prop_read(&base, "status")?, json!("success")),
    );
    // ...overrides
    for (k, v) in spread_entries(overrides.as_ref())? {
        js_set(&mut m, &k, v);
    }
    Ok(Value::Object(m))
}

pub fn format_done_line_value(arg0: Value) -> Result<Value, String> {
    // const { usage, latency } = arg0 — destructuring null/undefined throws.
    if arg0 == Value::Null || is_undef(&arg0) {
        // V8 wording: null destructure reports "'object null' ... as it
        // is null"; undefined reports "'usage' of 'undefined' ...".
        let (of_what, is_what) = if arg0 == Value::Null {
            ("object null", "null")
        } else {
            ("undefined", "undefined")
        };
        return Err(format!(
            "TypeError: Cannot destructure property 'usage' of '{of_what}' as it is {is_what}."
        ));
    }
    let usage = opt_read(&arg0, "usage")?.unwrap_or_else(js_values::js::undefined);
    let latency = opt_read(&arg0, "latency")?.unwrap_or_else(js_values::js::undefined);

    // const u = usage || {}
    let u = if js_truthy(&usage) { usage } else { json!({}) };
    let in_tok = nullish_chain(&u, &["prompt_tokens", "input_tokens"], json!(0))?;
    let out_tok = nullish_chain(&u, &["completion_tokens", "output_tokens"], json!(0))?;
    // cacheRead = u.cache_read_input_tokens ?? u.cached_tokens
    //   ?? u.prompt_tokens_details?.cached_tokens ?? 0
    let cache_read = {
        let v = nn_prop(&u, "cache_read_input_tokens")?.cloned();
        match v {
            Some(x) => x,
            None => match nn_prop(&u, "cached_tokens")?.cloned() {
                Some(x) => x,
                None => opt_path(&u, &["prompt_tokens_details", "cached_tokens"])?
                    .filter(|x| !loose_nullish(x))
                    .unwrap_or_else(|| json!(0)),
            },
        }
    };
    let cache_create = nullish_chain(&u, &["cache_creation_input_tokens"], json!(0))?;

    // let inStr = `IN ${inTok}`
    let mut in_str = format!("IN {}", tpl(&in_tok)?);
    if js_truthy(&cache_read) || js_truthy(&cache_create) {
        let mut parts: Vec<String> = Vec::new();
        if js_truthy(&cache_read) {
            parts.push(format!("↻{}", tpl(&cache_read)?));
        }
        if js_truthy(&cache_create) {
            parts.push(format!("+{}", tpl(&cache_create)?));
        }
        in_str.push_str(&format!(" (CACHE {})", parts.join(" ")));
    }
    // const ttftStr = latency?.ttft ? ` · TTFT ${latency.ttft}ms` : ""
    let ttft_str = match opt_chain_read(&latency, "ttft")? {
        Some(t) if js_truthy(t) => format!(" · TTFT {}ms", tpl(t)?),
        _ => String::new(),
    };
    // `DONE ${latency?.total ?? 0}ms${ttftStr} · ${inStr} · OUT ${outTok}`
    let total = opt_path(&latency, &["total"])?.unwrap_or_else(|| json!(0));
    let total = if loose_nullish(&total) {
        json!(0)
    } else {
        total
    };
    Ok(json!(format!(
        "DONE {}ms{} · {} · OUT {}",
        tpl(&total)?,
        ttft_str,
        in_str,
        tpl(&out_tok)?
    )))
}

/// `saveUsageStats` with injected store:
/// skips non-object/zero tokens, canonicalizes via the usage crate,
/// persists a usage-detail row (kv + compat mirrors, same shape as
/// server `record_request_detail`), and appends the console line to
/// `stdout` unless `silent`. Failures are swallowed like the
/// oracle's `.catch(() => {})` — always `Ok(())`.
pub fn save_usage_stats_with_store(
    arg: &Value,
    store: &openproxy_db::sqlite_store::SqliteStore,
    stdout: &mut String,
) -> Result<(), String> {
    let Some(tokens) = arg.get("tokens").filter(|t| t.is_object()) else {
        return Ok(());
    };
    let num = |keys: &[&str]| -> f64 {
        keys.iter()
            .find_map(|k| tokens.get(*k))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    };
    let in_tokens = num(&["input_tokens", "prompt_tokens"]);
    let out_tokens = num(&["output_tokens", "completion_tokens"]);
    if in_tokens == 0.0 && out_tokens == 0.0 {
        return Ok(());
    }
    let provider = arg
        .get("provider")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown");
    let model = arg
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown");
    if arg.get("silent") != Some(&Value::Bool(true)) {
        let label = arg.get("label").and_then(Value::as_str).unwrap_or("USAGE");
        let account = arg
            .get("connectionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|id| format!(" | account={}...", &id[..id.len().min(8)]))
            .unwrap_or_default();
        let time = openproxy_core::time_compat::local_now_hms_string();
        stdout.push_str(&format!(
            "\u{1b}[32m[{time}] \u{1f4ca} [{label}] {} | in={} | out={}{account}\u{1b}[0m\n",
            provider.to_uppercase(),
            fmt_num(in_tokens),
            fmt_num(out_tokens)
        ));
    }
    let normalized = openproxy_usage::tracking::canonicalize_usage(tokens.clone())
        .ok()
        .flatten()
        .unwrap_or_else(|| {
            json!({
                "prompt_tokens": num(&["prompt_tokens", "input_tokens"]),
                "completion_tokens": num(&["completion_tokens", "output_tokens"]),
            })
        });
    let detail = json!({
        "provider": provider,
        "model": model,
        "tokens": normalized,
        "timestamp": openproxy_core::time_compat::utc_now_rfc3339_millis(),
        "connectionId": arg.get("connectionId").cloned().unwrap_or(Value::Null),
        "apiKey": arg.get("apiKey").cloned().unwrap_or(Value::Null),
        "endpoint": arg.get("endpoint").cloned().unwrap_or(Value::Null),
    });
    let key = openproxy_db::sqlite_store::new_uuid_v4();
    let mut d = detail;
    if let Some(o) = d.as_object_mut() {
        o.entry("id".to_string())
            .or_insert(Value::String(key.clone()));
    }
    let _ = store.kv_set("usageDetails", &key, &d);
    let _ = store.insert_usage_history_compat(&d);
    let _ = store.insert_usage_daily_compat(&d);
    let _ = store.insert_request_detail_compat(&key, &d);
    Ok(())
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
}

/// `saveUsageStats(arg, stdout)`: `_stdout` may be a DB path string
/// (test seam), an object `{dbPath}`, or null for the default store
/// under the data dir. Console line goes to stderr when not silent
/// (no stdout sink in this legacy signature).
pub fn save_usage_stats(arg0: Value, stdout: Value) -> Result<(), String> {
    let db_path = match &stdout {
        Value::String(p) if !p.is_empty() => std::path::PathBuf::from(p),
        Value::Object(o) => o
            .get("dbPath")
            .and_then(Value::as_str)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| openproxy_db::sqlite_store::data_dir().join("openproxy.db")),
        _ => openproxy_db::sqlite_store::data_dir().join("openproxy.db"),
    };
    // Zero/non-object tokens skip before touching the DB (oracle).
    let tokens_ok = arg0
        .get("tokens")
        .filter(|t| t.is_object())
        .is_some_and(|t| {
            let n = |k: &str| t.get(k).and_then(Value::as_f64).unwrap_or(0.0);
            n("input_tokens") + n("prompt_tokens") + n("output_tokens") + n("completion_tokens")
                != 0.0
        });
    if !tokens_ok {
        return Ok(());
    }
    let store = match openproxy_db::sqlite_store::SqliteStore::open(&db_path) {
        Ok(s) => s,
        Err(_) => return Ok(()), // oracle .catch(() => {})
    };
    let mut sink = String::new();
    let _ = save_usage_stats_with_store(&arg0, &store, &mut sink);
    if !sink.is_empty() {
        eprint!("{sink}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// sseToJsonHandler.js
// ---------------------------------------------------------------------------

pub fn parse_sse_to_open_ai_response_value(
    raw_sse: Value,
    fallback_model: Value,
) -> Result<Value, String> {
    // const chunks = []; let streamError = null;
    // for (const line of String(rawSSE || "").split("\n"))
    let raw_text = if js_truthy(&raw_sse) {
        js_to_string(&raw_sse)?
    } else {
        Vec::new()
    };
    let raw_text = String::from_utf16_lossy(&raw_text);
    let mut chunks: Vec<Value> = Vec::new();
    let mut stream_error: Option<Value> = None;

    for line in raw_text.split('\n') {
        let trimmed = line.trim();
        if !trimmed.starts_with("data:") {
            continue;
        }
        let payload = trimmed[5..].trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        // try { JSON.parse } catch { ignore }
        if let Ok(chunk) = js_json_parse(payload) {
            // if (chunk?.error) streamError = chunk.error; else chunks.push(chunk)
            match opt_chain_read(&chunk, "error")? {
                Some(e) if js_truthy(e) => stream_error = Some(e.clone()),
                _ => chunks.push(chunk),
            }
        }
    }

    if let Some(e) = stream_error {
        let mut m = Map::new();
        js_set(&mut m, "error", e);
        return Ok(Value::Object(m));
    }
    if chunks.is_empty() {
        return Ok(Value::Null);
    }

    let first = chunks[0].clone();
    let mut content_parts: Vec<u16> = Vec::new();
    let mut reasoning_parts: Vec<u16> = Vec::new();
    // toolCallMap: JS Map — insertion-ordered (key, tc) pairs, SameValueZero keys.
    let mut tool_call_map: Vec<(Value, Value)> = Vec::new();
    let mut finish_reason = json!("stop");
    let mut usage: Option<Value> = None;

    for chunk in &chunks {
        // const choice = chunk?.choices?.[0]; const delta = choice?.delta || {};
        let choice = opt_path(chunk, &["choices"])?.and_then(|c| opt_index0(&c).ok().flatten());
        let delta = match &choice {
            Some(c) => truthy_or(opt_read(c, "delta")?.as_ref(), json!({})),
            None => json!({}),
        };
        // typeof delta.content === "string" && delta.content.length > 0
        if let Some(c) = js_prop_read(&delta, "content")?
            && js_typeof(c) == "string"
        {
            let units = string_units_of(c);
            if !units.is_empty() {
                content_parts.extend(units);
            }
        }
        // extractReasoningText(delta) — translate concerns_engine.
        let rt =
            openproxy_translate::shared::concerns_engine::extract_reasoning_text(delta.clone())?;
        if js_typeof(&rt) == "string" {
            let units = string_units_of(&rt);
            if !units.is_empty() {
                reasoning_parts.extend(units);
            }
        }
        // if (choice?.finish_reason) finishReason = choice.finish_reason
        if let Some(c) = &choice
            && let Some(fr) = opt_read(c, "finish_reason")?
            && js_truthy(&fr)
        {
            finish_reason = fr;
        }
        // if (chunk?.usage && typeof chunk.usage === "object") usage = chunk.usage
        if let Some(u) = opt_path(chunk, &["usage"])?
            && js_truthy(&u)
            && js_typeof(&u) == "object"
        {
            usage = Some(u);
        }
        // tool_calls accumulation
        if let Some(tcs) = js_prop_read(&delta, "tool_calls")?
            && let Value::Array(arr) = tcs
        {
            for tc in arr {
                // const idx = tc.index ?? 0
                let idx = match nn_prop(tc, "index")? {
                    Some(v) => v.clone(),
                    None => json!(0),
                };
                let pos = tool_call_map.iter().position(|(k, _)| ors_svz(k, &idx));
                let existing_idx = match pos {
                    Some(i) => i,
                    None => {
                        // toolCallMap.set(idx, { id: tc.id || "", type: "function",
                        //   function: { name: "", arguments: "" } })
                        let id = truthy_or(js_prop_read(tc, "id")?, json!(""));
                        let mut f = Map::new();
                        js_set(&mut f, "name", json!(""));
                        js_set(&mut f, "arguments", json!(""));
                        let mut tcobj = Map::new();
                        js_set(&mut tcobj, "id", id);
                        js_set(&mut tcobj, "type", json!("function"));
                        js_set(&mut tcobj, "function", Value::Object(f));
                        tool_call_map.push((idx.clone(), Value::Object(tcobj)));
                        tool_call_map.len() - 1
                    }
                };
                let existing = &mut tool_call_map[existing_idx].1;
                // if (tc.id) existing.id = tc.id
                if let Some(tcid) = js_prop_read(tc, "id")?
                    && js_truthy(tcid)
                    && let Value::Object(em) = existing
                {
                    em.insert("id".to_string(), tcid.clone());
                }
                // tc.function?.name / tc.function?.arguments — `+=` concat
                let fcn = opt_path(tc, &["function", "name"])?.filter(js_truthy);
                let fca = opt_path(tc, &["function", "arguments"])?.filter(js_truthy);
                for (key, add) in [("name", fcn), ("arguments", fca)] {
                    if let Some(addv) = add
                        && let Value::Object(em) = existing
                        && let Some(Value::Object(fm)) = em.get_mut("function")
                    {
                        let cur = fm
                            .get(key)
                            .cloned()
                            .unwrap_or_else(js_values::js::undefined);
                        let sum = js_add(&cur, &addv)?;
                        fm.insert(key.to_string(), sum);
                    }
                }
            }
        }
    }

    // const message = { role: "assistant", content: contentParts.join("") || (toolCallMap.size > 0 ? null : "") };
    let content_val = if !content_parts.is_empty() {
        val_of(&content_parts)
    } else if !tool_call_map.is_empty() {
        Value::Null
    } else {
        val_of_str("")
    };
    let mut message = Map::new();
    js_set(&mut message, "role", val_of_str("assistant"));
    js_set(&mut message, "content", content_val);
    if !reasoning_parts.is_empty() {
        js_set(&mut message, "reasoning_content", val_of(&reasoning_parts));
    }
    if !tool_call_map.is_empty() {
        // [...toolCallMap.entries()].sort((a,b)=>a[0]-b[0]).map(([,tc])=>tc)
        let mut entries = std::mem::take(&mut tool_call_map);
        js_values::js::sort(&mut entries, |a, b| js_to_number(&a.0) - js_to_number(&b.0));
        let arr: Vec<Value> = entries.into_iter().map(|(_, tc)| tc).collect();
        js_set(&mut message, "tool_calls", Value::Array(arr));
    }

    // const result = { id: first.id || `chatcmpl-${Date.now()}`, object, created, model, choices }
    let id = match js_prop_read(&first, "id")? {
        Some(v) if js_truthy(v) => v.clone(),
        _ => val_of_str(&format!("chatcmpl-{}", now_ms_string())),
    };
    let created = match js_prop_read(&first, "created")? {
        Some(v) if js_truthy(v) => v.clone(),
        _ => now_sec_value(),
    };
    // model: first.model || fallbackModel || "unknown"
    let model = {
        let m1 = js_prop_read(&first, "model")?.cloned();
        match m1 {
            Some(v) if js_truthy(&v) => v,
            _ => {
                if js_truthy(&fallback_model) {
                    fallback_model.clone()
                } else {
                    json!("unknown")
                }
            }
        }
    };

    let mut choice_obj = Map::new();
    js_set(&mut choice_obj, "index", js_values::js::number(0.0));
    js_set(&mut choice_obj, "message", Value::Object(message));
    js_set(&mut choice_obj, "finish_reason", finish_reason);

    let mut result = Map::new();
    js_set(&mut result, "id", id);
    js_set(&mut result, "object", val_of_str("chat.completion"));
    js_set(&mut result, "created", created);
    js_set(&mut result, "model", model);
    js_set(
        &mut result,
        "choices",
        Value::Array(vec![Value::Object(choice_obj)]),
    );
    // if (usage) result.usage = usage — appended last
    if let Some(u) = usage
        && js_truthy(&u)
    {
        js_set(&mut result, "usage", u);
    }
    Ok(Value::Object(result))
}

// ---------------------------------------------------------------------------
// nonStreamingHandler.js — translateNonStreamingResponse (pure core)
// ---------------------------------------------------------------------------

/// `extractCustomToolInput` (nonStreamingHandler.js:24; duplicated in
/// sseToJsonHandler.js — both inlined identically here).
fn extract_custom_tool_input(arguments_value: &Value) -> Result<Value, String> {
    // const argumentsText = typeof argumentsValue === "string"
    //   ? argumentsValue : JSON.stringify(argumentsValue || {});
    let arguments_text = if js_typeof(arguments_value) == "string" {
        arguments_value.clone()
    } else {
        let v = if js_truthy(arguments_value) {
            arguments_value.clone()
        } else {
            json!({})
        };
        js_stringify_value(&v)?
    };
    // try { const parsed = JSON.parse(argumentsText);
    //   if (parsed && typeof parsed === "object" && typeof parsed.input === "string")
    //     return parsed.input; } catch {}
    // return argumentsText;
    if js_typeof(&arguments_text) == "string" {
        let text = units_str(&string_units_of(&arguments_text));
        if let Ok(parsed) = js_json_parse(&text)
            && js_truthy(&parsed)
            && js_typeof(&parsed) == "object"
            && let Some(inp) = js_prop_read(&parsed, "input")?
            && js_typeof(inp) == "string"
        {
            return Ok(inp.clone());
        }
    }
    Ok(arguments_text)
}

/// `openAICompletionToResponses` (nonStreamingHandler.js:33).
fn openai_completion_to_responses(
    response_body: &Value,
    custom_tool_names: &Value,
) -> Result<Value, String> {
    // const choice = responseBody?.choices?.[0]; if (!choice) return responseBody;
    let choice = if loose_nullish(response_body) {
        None
    } else {
        match opt_chain_read(response_body, "choices")? {
            Some(c) => opt_index0(c)?.filter(js_truthy),
            None => None,
        }
    };
    let Some(choice) = choice else {
        return Ok(response_body.clone());
    };

    // const message = choice.message || {};
    let message = truthy_or(js_prop_read(&choice, "message")?, json!({}));
    let mut output: Vec<Value> = Vec::new();

    // const reasoning = message.reasoning_content || message.reasoning;
    let reasoning = {
        let rc = js_prop_read(&message, "reasoning_content")?.cloned();
        match rc {
            Some(v) if js_truthy(&v) => Some(v),
            _ => js_prop_read(&message, "reasoning")?.cloned(),
        }
    };
    if let Some(r) = &reasoning
        && js_typeof(r) == "string"
        && !string_units_of(r).is_empty()
    {
        // { type: "reasoning", summary: [{ type: "summary_text", text: reasoning }] }
        let mut st = Map::new();
        js_set(&mut st, "type", val_of_str("summary_text"));
        js_set(&mut st, "text", r.clone());
        let mut item = Map::new();
        js_set(&mut item, "type", val_of_str("reasoning"));
        js_set(&mut item, "summary", json!([Value::Object(st)]));
        output.push(Value::Object(item));
    }

    // const text = typeof message.content === "string" ? message.content : "";
    let text = match js_prop_read(&message, "content")?.cloned() {
        Some(v) if js_typeof(&v) == "string" => v,
        _ => val_of_str(""),
    };
    if js_typeof(&text) == "string" && !string_units_of(&text).is_empty() {
        // { type: "message", role: "assistant",
        //   content: [{ type: "output_text", text, annotations: [] }] }
        let mut c = Map::new();
        js_set(&mut c, "type", val_of_str("output_text"));
        js_set(&mut c, "text", text);
        js_set(&mut c, "annotations", json!([]));
        let mut item = Map::new();
        js_set(&mut item, "type", val_of_str("message"));
        js_set(&mut item, "role", val_of_str("assistant"));
        js_set(&mut item, "content", json!([Value::Object(c)]));
        output.push(Value::Object(item));
    }

    // for (const tc of message.tool_calls || [])
    let tcs = truthy_or(js_prop_read(&message, "tool_calls")?, json!([]));
    for tc in for_of(&tcs, "(intermediate value)")? {
        // const fn = tc.function || {};
        let f = truthy_or(js_prop_read(&tc, "function")?, json!({}));
        // const custom = customToolNames?.has(fn.name);
        let fn_name = js_prop_read(&f, "name")?
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let custom = js_truthy(&custom_tool_names_has(custom_tool_names, &fn_name)?);
        // id: `${custom ? "ctc" : "fc"}_${tc.id || ""}`
        let tcid_display = truthy_or(js_prop_read(&tc, "id")?, val_of_str(""));
        let id_str = format!(
            "{}_{}",
            if custom { "ctc" } else { "fc" },
            tpl(&tcid_display)?
        );
        // call_id: tc.id || "" ; name: fn.name || ""
        let call_id = match js_prop_read(&tc, "id")? {
            Some(v) if js_truthy(v) => v.clone(),
            _ => json!(""),
        };
        let name = match js_prop_read(&f, "name")? {
            Some(v) if js_truthy(v) => v.clone(),
            _ => json!(""),
        };
        let mut item = Map::new();
        js_set(
            &mut item,
            "type",
            val_of_str(if custom {
                "custom_tool_call"
            } else {
                "function_call"
            }),
        );
        js_set(&mut item, "id", val_of_str(&id_str));
        js_set(&mut item, "call_id", call_id);
        js_set(&mut item, "name", name);
        if custom {
            // input: extractCustomToolInput(fn.arguments)
            let args = js_prop_read(&f, "arguments")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            js_set(&mut item, "input", extract_custom_tool_input(&args)?);
        } else {
            // arguments: typeof fn.arguments === "string"
            //   ? fn.arguments : JSON.stringify(fn.arguments || {})
            let args = js_prop_read(&f, "arguments")?.cloned();
            let aval = match &args {
                Some(v) if js_typeof(v) == "string" => v.clone(),
                _ => {
                    let inner = match &args {
                        Some(v) if js_truthy(v) => v.clone(),
                        _ => json!({}),
                    };
                    js_stringify_value(&inner)?
                }
            };
            js_set(&mut item, "arguments", aval);
        }
        output.push(Value::Object(item));
    }

    // const usage = responseBody.usage || {};
    let usage = truthy_or(js_prop_read(response_body, "usage")?, json!({}));
    // status
    let fr = js_prop_read(&choice, "finish_reason")?
        .cloned()
        .unwrap_or_else(js_values::js::undefined);
    let status = if strict_eq(&fr, &json!("tool_calls")) || strict_eq(&fr, &json!("stop")) {
        json!("completed")
    } else if js_truthy(&fr) {
        fr
    } else {
        json!("completed")
    };

    // id: `resp_${responseBody.id || ""}`.replace(/^resp_chatcmpl-/, "resp_")
    let inner_id = truthy_or(js_prop_read(response_body, "id")?, val_of_str(""));
    let base_id = format!("resp_{}", tpl(&inner_id)?);
    let id = match base_id.strip_prefix("resp_chatcmpl-") {
        Some(rest) => format!("resp_{rest}"),
        None => base_id,
    };

    let or_chain = |keys: &[&str]| -> Result<Value, String> {
        for k in keys {
            if let Some(v) = js_prop_read(&usage, k)?
                && js_truthy(v)
            {
                return Ok(v.clone());
            }
        }
        Ok(json!(0))
    };
    let in_tok = or_chain(&["prompt_tokens", "input_tokens"])?;
    let out_tok = or_chain(&["completion_tokens", "output_tokens"])?;
    // total_tokens: usage.total_tokens || (usage.prompt_tokens || 0) + (usage.completion_tokens || 0)
    let total_tok = match js_prop_read(&usage, "total_tokens")? {
        Some(v) if js_truthy(v) => v.clone(),
        _ => {
            let p = or_chain(&["prompt_tokens"])?;
            let c = or_chain(&["completion_tokens"])?;
            js_add(&p, &c)?
        }
    };

    let mut um = Map::new();
    js_set(&mut um, "input_tokens", in_tok);
    js_set(&mut um, "output_tokens", out_tok);
    js_set(&mut um, "total_tokens", total_tok);

    let mut o = Map::new();
    js_set(&mut o, "id", val_of_str(&id));
    js_set(&mut o, "object", val_of_str("response"));
    // created_at: responseBody.created || Math.floor(Date.now() / 1000)
    js_set(
        &mut o,
        "created_at",
        truthy_or(js_prop_read(response_body, "created")?, now_sec_value()),
    );
    js_set(
        &mut o,
        "model",
        truthy_or(js_prop_read(response_body, "model")?, json!("unknown")),
    );
    js_set(&mut o, "status", status);
    js_set(&mut o, "background", json!(false));
    js_set(&mut o, "error", Value::Null);
    js_set(&mut o, "output", Value::Array(output));
    js_set(&mut o, "usage", Value::Object(um));
    Ok(Value::Object(o))
}

/// `x || 0` for a raw prop Option.
fn or_zero_prop(v: Option<&Value>) -> Value {
    match v {
        Some(x) if js_truthy(x) => x.clone(),
        _ => json!(0),
    }
}

/// Gemini/Antigravity/Vertex non-streaming branch
/// (nonStreamingHandler.js:110-168).
fn translate_gemini_non_streaming(response_body: Value) -> Result<Value, String> {
    // const response = responseBody.response || responseBody;
    let response = truthy_or(
        js_prop_read(&response_body, "response")?,
        response_body.clone(),
    );
    // if (!response?.candidates?.[0]) return responseBody;
    let cand = if loose_nullish(&response) {
        None
    } else {
        match opt_chain_read(&response, "candidates")? {
            Some(c) => opt_index0(c)?,
            None => None,
        }
    };
    let Some(candidate) = cand.filter(js_truthy) else {
        return Ok(response_body);
    };

    let content = js_prop_read(&candidate, "content")?.cloned();
    // const usage = response.usageMetadata || responseBody.usageMetadata;
    let usage = {
        let a = js_prop_read(&response, "usageMetadata")?.cloned();
        match a {
            Some(x) if js_truthy(&x) => x,
            _ => js_prop_read(&response_body, "usageMetadata")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined),
        }
    };

    let mut text_units: Vec<u16> = Vec::new();
    let mut reasoning_units: Vec<u16> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();

    // if (content?.parts) { for (const part of content.parts) { ... } }
    let parts_src = match &content {
        Some(c) => opt_chain_read(c, "parts")?.cloned(),
        None => None,
    };
    if let Some(p) = &parts_src
        && js_truthy(p)
    {
        for part in for_of(p, "content.parts")? {
            // if (part.thought === true && part.text) reasoningContent += part.text;
            // else if (part.text !== undefined) textContent += part.text;
            let thought_true = matches!(
                js_prop_read(&part, "thought")?,
                Some(v) if v == &Value::Bool(true)
            );
            let ptext = js_prop_read(&part, "text")?.cloned();
            if thought_true && matches!(&ptext, Some(v) if js_truthy(v)) {
                reasoning_units.extend(js_to_string(ptext.as_ref().unwrap())?);
            } else if let Some(t) = &ptext
                && !is_undef(t)
            {
                text_units.extend(js_to_string(t)?);
            }
            // if (part.functionCall) { toolCalls.push({...}) }
            if let Some(fc) = js_prop_read(&part, "functionCall")?
                && js_truthy(fc)
            {
                // id: `call_${part.functionCall.name}_${Date.now()}_${toolCalls.length}`
                let fname = js_prop_read(fc, "name")?
                    .cloned()
                    .unwrap_or_else(js_values::js::undefined);
                let fargs = truthy_or(js_prop_read(fc, "args")?, json!({}));
                let args_str = js_stringify_value(&fargs)?;
                let id_str = format!(
                    "call_{}_{}_{}",
                    tpl(&fname)?,
                    now_ms_string(),
                    tool_calls.len()
                );
                let mut fobj = Map::new();
                js_set(&mut fobj, "name", fname);
                js_set(&mut fobj, "arguments", args_str);
                let mut tc = Map::new();
                js_set(&mut tc, "id", val_of_str(&id_str));
                js_set(&mut tc, "type", val_of_str("function"));
                js_set(&mut tc, "function", Value::Object(fobj));
                tool_calls.push(Value::Object(tc));
            }
            // const inlineData = part.inlineData || part.inline_data;
            // if (inlineData?.data) { ... }
            let inline = {
                let a = js_prop_read(&part, "inlineData")?.cloned();
                match a {
                    Some(x) if js_truthy(&x) => Some(x),
                    _ => js_prop_read(&part, "inline_data")?.cloned(),
                }
            };
            if let Some(idata) = &inline
                && let Some(d) = opt_chain_read(idata, "data")?
                && js_truthy(d)
            {
                // const mimeType = inlineData.mimeType || inlineData.mime_type || "image/png";
                let mime = {
                    let m1 = js_prop_read(idata, "mimeType")?.cloned();
                    match m1 {
                        Some(x) if js_truthy(&x) => x,
                        _ => {
                            let m2 = js_prop_read(idata, "mime_type")?.cloned();
                            match m2 {
                                Some(x) if js_truthy(&x) => x,
                                _ => json!("image/png"),
                            }
                        }
                    }
                };
                // textContent += `\n![image](data:${mimeType};base64,${inlineData.data})\n`;
                let frag = format!("\n![image](data:{};base64,{})\n", tpl(&mime)?, tpl(d)?);
                text_units.extend(frag.encode_utf16());
            }
        }
    }

    // message assembly (role first; conditional keys in assignment order)
    let tool_calls_len = tool_calls.len();
    let mut message = Map::new();
    js_set(&mut message, "role", val_of_str("assistant"));
    let mut has_content = false;
    let mut has_tools = false;
    if !text_units.is_empty() {
        js_set(&mut message, "content", val_of(&text_units));
        has_content = true;
    }
    if !reasoning_units.is_empty() {
        js_set(&mut message, "reasoning_content", val_of(&reasoning_units));
    }
    if !tool_calls.is_empty() {
        js_set(&mut message, "tool_calls", Value::Array(tool_calls));
        has_tools = true;
    }
    if !has_content && !has_tools {
        js_set(&mut message, "content", val_of_str(""));
    }

    // let finishReason = (candidate.finishReason || "stop").toLowerCase();
    let fr0 = truthy_or(
        js_prop_read(&candidate, "finishReason")?,
        val_of_str("stop"),
    );
    let fr_lower = match js_typeof(&fr0) {
        "string" => val_of_str(&units_str(&string_units_of(&fr0)).to_lowercase()),
        _ => return Err("TypeError: (intermediate value).toLowerCase is not a function".into()),
    };
    let finish_reason = if fmt_is(&fr_lower, "stop") && tool_calls_len > 0 {
        val_of_str("tool_calls")
    } else {
        fr_lower
    };

    // id: `chatcmpl-${response.responseId || Date.now()}`
    let rid = truthy_or(js_prop_read(&response, "responseId")?, now_ms_value());
    let id_str = format!("chatcmpl-{}", tpl(&rid)?);
    // created: Math.floor(new Date(response.createTime || Date.now()).getTime() / 1000)
    let ct = truthy_or(js_prop_read(&response, "createTime")?, now_ms_value());
    let created = created_seconds_from_ms(js_new_date_ms(&ct)?);
    // model: response.modelVersion || "gemini"
    let model = truthy_or(js_prop_read(&response, "modelVersion")?, json!("gemini"));

    let mut choice_obj = Map::new();
    js_set(&mut choice_obj, "index", js_values::js::number(0.0));
    js_set(&mut choice_obj, "message", Value::Object(message));
    js_set(&mut choice_obj, "finish_reason", finish_reason);

    let mut result = Map::new();
    js_set(&mut result, "id", val_of_str(&id_str));
    js_set(&mut result, "object", val_of_str("chat.completion"));
    js_set(&mut result, "created", created);
    js_set(&mut result, "model", model);
    js_set(&mut result, "choices", json!([Value::Object(choice_obj)]));

    // if (usage) { result.usage = {...} }
    if js_truthy(&usage) {
        let prompt_tokens = js_add(
            &or_zero_prop(js_prop_read(&usage, "promptTokenCount")?),
            &or_zero_prop(js_prop_read(&usage, "thoughtsTokenCount")?),
        )?;
        let completion_tokens = or_zero_prop(js_prop_read(&usage, "candidatesTokenCount")?);
        let total_tokens = or_zero_prop(js_prop_read(&usage, "totalTokenCount")?);
        let mut um = Map::new();
        js_set(&mut um, "prompt_tokens", prompt_tokens);
        js_set(&mut um, "completion_tokens", completion_tokens);
        js_set(&mut um, "total_tokens", total_tokens);
        // if (usage.thoughtsTokenCount > 0) result.usage.completion_tokens_details = {...}
        let thoughts_pos = match js_prop_read(&usage, "thoughtsTokenCount")? {
            Some(v) => js_to_number(v) > 0.0,
            None => false,
        };
        if thoughts_pos {
            let thoughts = js_prop_read(&usage, "thoughtsTokenCount")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let mut cd = Map::new();
            js_set(&mut cd, "reasoning_tokens", thoughts);
            js_set(&mut um, "completion_tokens_details", Value::Object(cd));
        }
        js_set(&mut result, "usage", Value::Object(um));
    }
    Ok(Value::Object(result))
}

/// Claude non-streaming branch (nonStreamingHandler.js:171-224).
fn translate_claude_non_streaming(response_body: Value) -> Result<Value, String> {
    // Early return if already OpenAI-shaped or content is a non-array value.
    if matches!(js_prop_read(&response_body, "choices")?, Some(v) if js_truthy(v)) {
        return Ok(response_body);
    }
    let content_prop = js_prop_read(&response_body, "content")?;
    if let Some(c) = content_prop
        && js_truthy(c)
        && !matches!(c, Value::Array(_))
    {
        return Ok(response_body);
    }

    // for (const block of (responseBody.content || []))
    let iter_src = match content_prop {
        Some(v) if js_truthy(v) => v.clone(),
        _ => json!([]),
    };
    let mut text_units: Vec<u16> = Vec::new();
    let mut thinking_units: Vec<u16> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();

    for block in for_of(&iter_src, "(intermediate value)")? {
        let btype = js_prop_read(&block, "type")?.cloned();
        if matches!(&btype, Some(v) if fmt_is(v, "text")) {
            // const raw = block.text ?? "";
            let raw = match nn_prop(&block, "text")? {
                Some(v) => v.clone(),
                None => val_of_str(""),
            };
            // raw.replace(/^\s*```\s*json\s*\n?/i, "").replace(/\n?\s*```\s*$/i, "")
            let stripped = strip_json_fence(&raw)?;
            text_units.extend(js_to_string(&stripped)?);
        } else if matches!(&btype, Some(v) if fmt_is(v, "thinking")) {
            // thinkingContent += block.thinking || ""
            let t = truthy_or(js_prop_read(&block, "thinking")?, val_of_str(""));
            thinking_units.extend(js_to_string(&t)?);
        } else if matches!(&btype, Some(v) if fmt_is(v, "tool_use")) {
            // { id: block.id, type: "function",
            //   function: { name: block.name, arguments: JSON.stringify(block.input || {}) } }
            let id = js_prop_read(&block, "id")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let name = js_prop_read(&block, "name")?
                .cloned()
                .unwrap_or_else(js_values::js::undefined);
            let input = truthy_or(js_prop_read(&block, "input")?, json!({}));
            let args_str = js_stringify_value(&input)?;
            let mut fobj = Map::new();
            js_set(&mut fobj, "name", name);
            js_set(&mut fobj, "arguments", args_str);
            let mut tc = Map::new();
            js_set(&mut tc, "id", id);
            js_set(&mut tc, "type", val_of_str("function"));
            js_set(&mut tc, "function", Value::Object(fobj));
            tool_calls.push(Value::Object(tc));
        }
    }

    let mut message = Map::new();
    js_set(&mut message, "role", val_of_str("assistant"));
    let mut has_content = false;
    let mut has_tools = false;
    if !text_units.is_empty() {
        js_set(&mut message, "content", val_of(&text_units));
        has_content = true;
    }
    if !thinking_units.is_empty() {
        js_set(&mut message, "reasoning_content", val_of(&thinking_units));
    }
    if !tool_calls.is_empty() {
        js_set(&mut message, "tool_calls", Value::Array(tool_calls));
        has_tools = true;
    }
    if !has_content && !has_tools {
        js_set(&mut message, "content", val_of_str(""));
    }

    // let finishReason = responseBody.stop_reason || "stop";
    // end_turn → stop ; tool_use → tool_calls
    let fr = truthy_or(
        js_prop_read(&response_body, "stop_reason")?,
        val_of_str("stop"),
    );
    let finish_reason = if strict_eq(&fr, &val_of_str("end_turn")) {
        val_of_str("stop")
    } else if strict_eq(&fr, &val_of_str("tool_use")) {
        val_of_str("tool_calls")
    } else {
        fr
    };

    // id: `chatcmpl-${responseBody.id || Date.now()}`
    let idv = truthy_or(js_prop_read(&response_body, "id")?, now_ms_value());
    let id_str = format!("chatcmpl-{}", tpl(&idv)?);
    let created = now_sec_value();
    let model = truthy_or(js_prop_read(&response_body, "model")?, json!("claude"));

    let mut choice_obj = Map::new();
    js_set(&mut choice_obj, "index", js_values::js::number(0.0));
    js_set(&mut choice_obj, "message", Value::Object(message));
    js_set(&mut choice_obj, "finish_reason", finish_reason);

    let mut result = Map::new();
    js_set(&mut result, "id", val_of_str(&id_str));
    js_set(&mut result, "object", val_of_str("chat.completion"));
    js_set(&mut result, "created", created);
    js_set(&mut result, "model", model);
    js_set(&mut result, "choices", json!([Value::Object(choice_obj)]));

    // if (responseBody.usage) { result.usage = {...} }
    let usage = js_prop_read(&response_body, "usage")?.cloned();
    if let Some(u) = &usage
        && js_truthy(u)
    {
        let p = or_zero_prop(js_prop_read(u, "input_tokens")?);
        let c = or_zero_prop(js_prop_read(u, "output_tokens")?);
        let total = js_add(&p, &c)?;
        let mut um = Map::new();
        js_set(&mut um, "prompt_tokens", p);
        js_set(&mut um, "completion_tokens", c);
        js_set(&mut um, "total_tokens", total);
        js_set(&mut result, "usage", Value::Object(um));
    }
    Ok(Value::Object(result))
}

/// `/^\s*```\s*json\s*\n?/i` then `/\n?\s*```\s*$/i` — markdown code-fence strip.
fn strip_json_fence(raw: &Value) -> Result<Value, String> {
    // raw.replace(...) — raw must be a string (block.text ?? "" is `??`, so a
    // truthy non-string like 0 survives and `.replace` throws).
    if js_typeof(raw) != "string" {
        return Err("TypeError: raw.replace is not a function".into());
    }
    let s = units_str(&string_units_of(raw));
    use std::sync::OnceLock;
    static RE_HEAD: OnceLock<regex::Regex> = OnceLock::new();
    static RE_TAIL: OnceLock<regex::Regex> = OnceLock::new();
    let head = RE_HEAD
        .get_or_init(|| regex::Regex::new(r"(?i)^\s*```\s*json\s*\n?").expect("valid regex"));
    let tail =
        RE_TAIL.get_or_init(|| regex::Regex::new(r"(?i)\n?\s*```\s*$").expect("valid regex"));
    let s2 = head.replace(&s, "");
    let s3 = tail.replace(&s2, "");
    Ok(val_of_str(&s3))
}

/// `custom_tool_names` is `Option` — JS default
/// is `null`; `None` maps to null (falsy → never "custom").
pub fn translate_non_streaming_response_value(
    response_body: Value,
    target_format: Value,
    source_format: Value,
    custom_tool_names: Option<Value>,
) -> Result<Value, String> {
    // if (targetFormat === sourceFormat) return responseBody;
    if strict_eq(&target_format, &source_format) {
        return Ok(response_body);
    }
    let ctn = custom_tool_names.unwrap_or(Value::Null);
    // target OPENAI && source OPENAI_RESPONSES → Responses shape
    if fmt_is(&target_format, "openai") && fmt_is(&source_format, "openai-responses") {
        return openai_completion_to_responses(&response_body, &ctn);
    }
    // target OPENAI && source CLAUDE → openAICompletionToClaudeMessage (translate concerns_engine)
    if fmt_is(&target_format, "openai") && fmt_is(&source_format, "claude") {
        return openproxy_translate::shared::concerns_engine::open_ai_completion_to_claude_message(
            response_body,
        );
    }
    if fmt_is(&target_format, "openai") {
        return Ok(response_body);
    }
    // Gemini / Antigravity / Gemini-CLI / Vertex
    if ["gemini", "antigravity", "gemini-cli", "vertex"]
        .iter()
        .any(|f| fmt_is(&target_format, f))
    {
        return translate_gemini_non_streaming(response_body);
    }
    if fmt_is(&target_format, "claude") {
        return translate_claude_non_streaming(response_body);
    }
    // Ollama → ollamaBodyToOpenAI (ollama-to-openai crate; entropy.now = Date.now())
    if fmt_is(&target_format, "ollama") {
        let now = now_ms_value();
        return oc_ollama_body_to_open_ai(&response_body, &now);
    }
    Ok(response_body)
}

// ---------------------------------------------------------------------------
// ollamaBodyToOpenAI — inlined from rust/ollama-to-openai/src/port.rs
// (`inner_body` + its private helpers). Inlined rather than path-depended:
// feature). `now` = pinned Date.now() replaces the staged entropy arg.
// ---------------------------------------------------------------------------

/// Template-literal `${now}` → JS ToString of the raw value.
fn oc_now_string(now: &Value) -> Result<String, String> {
    Ok(units_str(&js_to_string(now)?))
}

fn oc_chatcmpl_id(now: &Value) -> Result<Value, String> {
    Ok(val_of_str(&format!("chatcmpl-{}", oc_now_string(now)?)))
}

/// `Math.floor(now / 1000)` — ToNumber(now) then floor.
fn oc_created_seconds(now: &Value) -> Value {
    js_values::js::number((js_to_number(now) / 1000.0).floor())
}

/// `n(v)` from concerns/usage.js: `typeof v === "number" ? v : 0`.
fn oc_usage_n(v: Option<&Value>) -> f64 {
    match v {
        Some(x) if js_typeof(x) == "number" => js_values::js::as_number(x).unwrap_or(0.0),
        _ => 0.0,
    }
}

/// concerns `prop()`: own-prop read on plain objects only (arrays/primitives
/// yield absent; `$undefined`-valued props count as absent).
fn oc_usage_prop<'a>(raw: &'a Value, key: &str) -> Option<&'a Value> {
    match raw {
        Value::Object(m) => m.get(key).filter(|x| !js_values::js::is_undefined(x)),
        _ => None,
    }
}

fn oc_f64_json(f: f64) -> Value {
    serde_json::Number::from_f64(f)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

/// `toOpenAIUsage(raw, "ollama")` — the only kind this unit uses.
/// Guard: `!raw || typeof raw !== "object"` → null (arrays count as objects).
fn oc_to_open_ai_usage_ollama(raw: &Value) -> Value {
    if !js_truthy(raw) || !matches!(raw, Value::Object(_) | Value::Array(_)) {
        return Value::Null;
    }
    let input = oc_usage_n(oc_usage_prop(raw, "prompt_eval_count"));
    let output = oc_usage_n(oc_usage_prop(raw, "eval_count"));
    let cached = oc_usage_n(oc_usage_prop(raw, "prompt_eval_cached_count"));
    // buildUsage({promptTokens,completionTokens,totalTokens,cachedTokens})
    // with cacheCreation/reasoning absent → 0.
    let mut usage = Map::new();
    usage.insert("prompt_tokens".to_string(), oc_f64_json(input));
    usage.insert("completion_tokens".to_string(), oc_f64_json(output));
    usage.insert("total_tokens".to_string(), oc_f64_json(input + output));
    if cached > 0.0 {
        let mut details = Map::new();
        details.insert("cached_tokens".to_string(), oc_f64_json(cached));
        usage.insert("prompt_tokens_details".to_string(), Value::Object(details));
    }
    Value::Object(usage)
}

/// `typeof v === "string"` value → its text (plain or `$utf16`).
fn oc_js_string_text(v: &Value) -> Option<String> {
    if js_typeof(v) != "string" {
        return None;
    }
    Some(String::from_utf16_lossy(&string_units_of(v)))
}

/// `toOpenAIFinish(reason, "ollama")`: tool_calls/tool_use→tool_calls,
/// length/max_tokens→length, everything else→stop.
fn oc_to_open_ai_finish_ollama(reason: Option<&Value>) -> &'static str {
    match reason.and_then(oc_js_string_text).as_deref() {
        Some("tool_calls") | Some("tool_use") => "tool_calls",
        Some("length") | Some("max_tokens") => "length",
        _ => "stop",
    }
}

/// `fallbackToolCallId(i)` — always called with the map index here:
/// `call_${i}_${Date.now()}`.
fn oc_fallback_tool_call_id(i: usize, now: &Value) -> Result<Value, String> {
    Ok(val_of_str(&format!("call_{}_{}", i, oc_now_string(now)?)))
}

/// `convertToolCalls(toolCalls)` — faithful to the JS map, including the
/// throw on `tc.function` when `tc` is null/undefined.
fn oc_convert_tool_calls(tool_calls: &[Value], now: &Value) -> Result<Value, String> {
    let mut out = Vec::with_capacity(tool_calls.len());
    for (i, tc) in tool_calls.iter().enumerate() {
        // index: tc.function?.index ?? i
        let func = js_prop_read(tc, "function")?;
        let index_val = match func {
            Some(f) => opt_chain_read(f, "index")?,
            None => None,
        };
        let index_owned;
        let index = match index_val {
            Some(v) if !loose_nullish(v) => v,
            _ => {
                index_owned = js_values::js::number(i as f64);
                &index_owned
            }
        };
        // id: tc.id || fallbackToolCallId(i)
        let id_val = js_prop_read(tc, "id")?;
        let id_owned;
        let id = match id_val {
            Some(v) if js_truthy(v) => v,
            _ => {
                id_owned = oc_fallback_tool_call_id(i, now)?;
                &id_owned
            }
        };
        // function.name: tc.function?.name || ""
        let name_val = match func {
            Some(f) => opt_chain_read(f, "name")?,
            None => None,
        };
        let name_owned;
        let name = match name_val {
            Some(v) if js_truthy(v) => v,
            _ => {
                name_owned = val_of_str("");
                &name_owned
            }
        };
        // arguments: typeof tc.function?.arguments === "string" ? it
        //   : JSON.stringify(tc.function?.arguments || {})
        let arg_val = match func {
            Some(f) => opt_chain_read(f, "arguments")?,
            None => None,
        };
        let arguments = match arg_val {
            Some(v) if js_typeof(v) == "string" => v.clone(),
            other => {
                // `other || {}` — falsy (incl. absent) → {}
                let target: &Value = match other {
                    Some(v) if js_truthy(v) => v,
                    _ => &Value::Object(Map::new()),
                };
                let units = js_json_stringify(target)?
                    .ok_or("TypeError: JSON.stringify failed".to_string())?;
                val_of(&units)
            }
        };
        let mut fobj = Map::new();
        js_set(&mut fobj, "name", name.clone());
        js_set(&mut fobj, "arguments", arguments);
        let mut tc_obj = Map::new();
        js_set(&mut tc_obj, "index", index.clone());
        js_set(&mut tc_obj, "id", id.clone());
        js_set(&mut tc_obj, "type", val_of_str("function"));
        js_set(&mut tc_obj, "function", Value::Object(fobj));
        out.push(Value::Object(tc_obj));
    }
    Ok(Value::Array(out))
}

/// `ollamaBodyToOpenAI` body conversion — `inner_body` from
/// rust/ollama-to-openai/src/port.rs:1734, `now` = pinned Date.now().
fn oc_ollama_body_to_open_ai(body: &Value, now: &Value) -> Result<Value, String> {
    // const msg = body.message || {}
    let msg_raw = js_prop_read(body, "message")?.cloned();
    let msg: Value = match msg_raw {
        Some(v) if js_truthy(&v) => v,
        _ => Value::Object(Map::new()),
    };
    // content/thinking: `|| ""` — NO typeof check; truthy values pass through.
    let content = match opt_chain_read(&msg, "content")?.cloned() {
        Some(v) if js_truthy(&v) => v,
        _ => val_of_str(""),
    };
    let thinking = match opt_chain_read(&msg, "thinking")?.cloned() {
        Some(v) if js_truthy(&v) => v,
        _ => val_of_str(""),
    };
    let tool_calls_raw = opt_chain_read(&msg, "tool_calls")?.cloned();
    let tool_calls: Vec<Value> = match tool_calls_raw {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    };

    let mut message = Map::new();
    js_set(&mut message, "role", val_of_str("assistant"));
    let mut has_content = false;
    let mut has_tools = false;
    if js_truthy(&content) {
        js_set(&mut message, "content", content.clone());
        has_content = true;
    }
    if js_truthy(&thinking) {
        js_set(&mut message, "reasoning_content", thinking);
    }
    if !tool_calls.is_empty() {
        let converted = oc_convert_tool_calls(&tool_calls, now)?;
        js_set(&mut message, "tool_calls", converted);
        has_tools = true;
    }
    if !has_content && !has_tools {
        js_set(&mut message, "content", val_of_str(""));
    }

    let done_reason = js_prop_read(body, "done_reason")?;
    let mut finish = oc_to_open_ai_finish_ollama(done_reason);
    if !tool_calls.is_empty() {
        finish = "tool_calls";
    }
    let model_raw = js_prop_read(body, "model")?.cloned();
    let model = match model_raw {
        Some(v) if js_truthy(&v) => v,
        _ => val_of_str("ollama"),
    };
    let usage = oc_to_open_ai_usage_ollama(body);

    let mut choice = Map::new();
    js_set(&mut choice, "index", js_values::js::number(0.0));
    js_set(&mut choice, "message", Value::Object(message));
    js_set(&mut choice, "finish_reason", val_of_str(finish));

    let mut o = Map::new();
    js_set(&mut o, "id", oc_chatcmpl_id(now)?);
    js_set(&mut o, "object", val_of_str("chat.completion"));
    js_set(&mut o, "created", oc_created_seconds(now));
    js_set(&mut o, "model", model);
    js_set(&mut o, "choices", Value::Array(vec![Value::Object(choice)]));
    js_set(&mut o, "usage", usage);
    Ok(Value::Object(o))
}

// ---- typed wrappers (from former lib.rs) ----
// JS-semantics scaffold. Typed API delegates to the graduated
// plain dependency (`port.rs` uses `crate::js` helpers).
// `saveUsageStats` writes to a stdout sink and has no recorded

/// `extractRequestConfig(body, stream)`.
pub fn extract_request_config(body: &Value, stream: &Value) -> Result<Value, String> {
    extract_request_config_value(body.clone(), stream.clone())
}

/// `extractUsageFromResponse(responseBody)`.
pub fn extract_usage_from_response(response_body: &Value) -> Result<Value, String> {
    extract_usage_from_response_value(response_body.clone())
}

/// `buildRequestDetail(base, overrides?)`.
pub fn build_request_detail(base: &Value, overrides: Option<&Value>) -> Result<Value, String> {
    build_request_detail_value(base.clone(), overrides.cloned())
}

/// `formatDoneLine(arg0)`.
pub fn format_done_line(arg0: &Value) -> Result<Value, String> {
    format_done_line_value(arg0.clone())
}

/// `parseSSEToOpenAIResponse(rawSse, fallbackModel)`.
pub fn parse_sse_to_open_ai_response(
    raw_sse: &Value,
    fallback_model: &Value,
) -> Result<Value, String> {
    parse_sse_to_open_ai_response_value(raw_sse.clone(), fallback_model.clone())
}

/// `translateNonStreamingResponse(responseBody, targetFormat, sourceFormat, customToolNames?)`.
pub fn translate_non_streaming_response(
    response_body: &Value,
    target_format: &Value,
    source_format: &Value,
    custom_tool_names: Option<&Value>,
) -> Result<Value, String> {
    translate_non_streaming_response_value(
        response_body.clone(),
        target_format.clone(),
        source_format.clone(),
        custom_tool_names.cloned(),
    )
}
