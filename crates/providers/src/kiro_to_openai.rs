#![forbid(unsafe_code)]

use serde_json::{Map, Value};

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

// ── domain helpers ───────────────────────────────────────────────────────────

/// UTF-16 units → Rust String (lossy for lone surrogates — the wire cannot
/// carry them in object keys anyway).
fn units_str(u: &[u16]) -> String {
    String::from_utf16_lossy(u)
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

// ── property access helpers ──────────────────────────────────────────────────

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

fn created_seconds(now: &Value) -> Value {
    js_values::js::number((js_to_number(now) / 1000.0).floor())
}

/// `n(v)` from concerns/usage.js: `typeof v === "number" ? v : 0`.
fn usage_n(v: Option<&Value>) -> f64 {
    match v {
        Some(x) if js_typeof(x) == "number" => js_values::js::as_number(x).unwrap_or(0.0),
        _ => 0.0,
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
} // ── kiro domain ─────────────────────────────────────────────────────────────

// `x?.[key]` — null/undefined → undefined; primitives box (named props absent)
fn kiro_opt_read(v: &Value, key: &str) -> Result<Value, String> {
    if v.is_null() || js_values::js::is_undefined(v) {
        return Ok(js_values::js::undefined());
    }
    Ok(js_prop_read(v, key)?
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

fn kiro_read(v: &Value, key: &str) -> Result<Value, String> {
    Ok(js_prop_read(v, key)?
        .cloned()
        .unwrap_or_else(js_values::js::undefined))
}

// `a || b` — returns b (even falsy) when a is falsy
fn kiro_or(a: Value, b: Value) -> Value {
    if js_truthy(&a) { a } else { b }
}

fn kiro_trim_units(units: &[u16]) -> Vec<u16> {
    // String.prototype.trim — JS whitespace set
    fn is_ws(c: u16) -> bool {
        matches!(
            c,
            0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x20 | 0xA0 | 0x1680 | 0x2000
                ..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
        )
    }
    let mut s = 0usize;
    let mut e = units.len();
    while s < e && is_ws(units[s]) {
        s += 1;
    }
    while e > s && is_ws(units[e - 1]) {
        e -= 1;
    }
    units[s..e].to_vec()
}

fn kiro_str_eq(a: &Value, b: &str) -> bool {
    js_typeof(a) == "string" && string_units_of(a) == b.encode_utf16().collect::<Vec<u16>>()
}

// `state.chunkIndex === 0` — strict eq: only number 0 (±0) qualifies
fn kiro_strict_eq_zero(v: &Value) -> bool {
    js_typeof(v) == "number" && js_values::js::as_number(v) == Some(0.0)
}

// `state?.toolNameMap?.size` — Map/Set expose `.size`; else prop read
fn kiro_mapish_size(v: &Value) -> Result<Value, String> {
    if is_marker(v, "$map")
        && let Some(Value::Array(entries)) = v.get("$map")
    {
        return Ok(js_values::js::number(entries.len() as f64));
    }
    if is_marker(v, "$set")
        && let Some(Value::Array(items)) = v.get("$set")
    {
        return Ok(js_values::js::number(items.len() as f64));
    }
    kiro_opt_read(v, "size")
}

fn kiro_same_value_zero(a: &Value, b: &Value) -> bool {
    if js_values::js::is_undefined(a) && js_values::js::is_undefined(b) {
        return true;
    }
    match (a, b) {
        // f64 == already treats +0/-0 equal; NaN cannot appear as Number
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Null, Value::Null) => true,
        _ => false,
    }
}

fn is_marker(v: &Value, key: &str) -> bool {
    matches!(marker(v), Some((m, _)) if m == key)
}

fn kiro_map_get<'a>(map: &'a Value, key: &Value) -> Result<Option<&'a Value>, String> {
    if let Some(Value::Array(entries)) = map.get("$map") {
        for pair in entries {
            if let Value::Array(p) = pair
                && p.len() == 2
                && kiro_same_value_zero(&p[0], key)
            {
                return Ok(Some(&p[1]));
            }
        }
        return Ok(None);
    }
    Err("TypeError: map.get is not a function".into())
}

// restoreToolName(state, name): `name || ""`; Map.get via SameValueZero
fn kiro_restore_tool_name(state: &Value, name: &Value) -> Result<Value, String> {
    let raw = kiro_or(name.clone(), val_of_str(""));
    let map = kiro_opt_read(state, "toolNameMap")?;
    if !js_truthy(&map) {
        return Ok(raw);
    }
    // typeof map.get === "function" — only real Maps qualify over the wire
    if !is_marker(&map, "$map") {
        return Ok(raw);
    }
    match kiro_map_get(&map, &raw)? {
        Some(v) => Ok(v.clone()),
        None => Ok(raw),
    }
}

// reasoningDelta(text, withRole)
fn kiro_reasoning_delta(text: &Value, with_role: bool) -> Value {
    let mut d = Map::new();
    if with_role {
        js_set(&mut d, "role", val_of_str("assistant"));
    }
    js_set(&mut d, "reasoning_content", text.clone());
    Value::Object(d)
}

// state.chunkIndex++ — postfix result unused; store ToNumber(old)+1
fn kiro_chunk_index_inc(state: &mut Value) -> Result<(), String> {
    let cur = kiro_read(state, "chunkIndex")?;
    state_assign(
        state,
        "chunkIndex",
        js_values::js::number(js_to_number(&cur) + 1.0),
    )
}

// `{id: state.responseId, created: state.created, model: state.model || "kiro"}`
fn kiro_chunk_meta(state: &Value) -> Result<(Value, Value, Value), String> {
    let id = kiro_read(state, "responseId")?;
    let created = kiro_read(state, "created")?;
    let model = kiro_or(kiro_read(state, "model")?, val_of_str("kiro"));
    Ok((id, created, model))
}

// concerns/usage.js toOpenAIUsage — kiro extractor only (faithful to oracle).
fn kiro_usage(raw: &Value) -> Result<Value, String> {
    // if (!raw || typeof raw !== "object") return null — arrays pass typeof
    if !js_truthy(raw) || js_typeof(raw) != "object" {
        return Ok(Value::Null);
    }
    let n_at = |k: &str| -> Result<f64, String> {
        let v = kiro_read(raw, k)?;
        Ok(usage_n(Some(&v)))
    };
    let input = n_at("inputTokens")?;
    let output = n_at("outputTokens")?;
    // pick: first truthyNum else xs[2]
    let xs = [
        n_at("cache_read_input_tokens")?,
        n_at("cachedTokens")?,
        n_at("cached_tokens")?,
    ];
    let cached = xs
        .iter()
        .copied()
        .find(|x| *x != 0.0 && !x.is_nan())
        .unwrap_or(xs[2]);
    let cache_create = n_at("cache_creation_input_tokens")?;
    let mut u = Map::new();
    js_set(&mut u, "prompt_tokens", f64_json(input));
    js_set(&mut u, "completion_tokens", f64_json(output));
    js_set(&mut u, "total_tokens", f64_json(input + output));
    if cached > 0.0 || cache_create > 0.0 {
        let mut d = Map::new();
        if cached > 0.0 {
            js_set(&mut d, "cached_tokens", f64_json(cached));
        }
        if cache_create > 0.0 {
            js_set(&mut d, "cache_creation_tokens", f64_json(cache_create));
        }
        js_set(&mut u, "prompt_tokens_details", Value::Object(d));
    }
    Ok(Value::Object(u))
}

// concerns/finishReason.js toOpenAIFinish — kiro branch
fn kiro_finish(reason: &Value) -> Value {
    let s = match js_to_string(reason) {
        Ok(u) => units_str(&u),
        Err(_) => String::new(),
    };
    let mapped = match s.as_str() {
        "tool_calls" | "tool_use" => "tool_calls",
        "length" | "max_tokens" => "length",
        _ => "stop",
    };
    val_of_str(mapped)
}

// SSE parse → (eventType units, eventData units); last-write-wins per line
fn kiro_parse_sse(chunk: &Value) -> (Vec<u16>, Vec<u16>) {
    let units = string_units_of(chunk);
    let mut event_type: Vec<u16> = Vec::new();
    let mut event_data: Vec<u16> = Vec::new();
    let mut lines: Vec<Vec<u16>> = Vec::new();
    let mut cur: Vec<u16> = Vec::new();
    for &u in &units {
        if u == 0x0A {
            lines.push(std::mem::take(&mut cur));
        } else {
            cur.push(u);
        }
    }
    lines.push(cur);
    for line in &lines {
        let ls = units_str(line);
        // `line.slice(N).trim()` — strip the prefix, then trim the rest
        let field = |n: usize| kiro_trim_units(&line[n.min(line.len())..]);
        if ls.starts_with("event:") {
            event_type = field(6);
        } else if ls.starts_with(":event-type:") {
            event_type = field(12);
        } else if ls.starts_with("data:") {
            event_data = field(5);
        } else if ls.starts_with(":content-type:") {
            // skip content-type header
        } else {
            let trimmed = kiro_trim_units(line);
            if !trimmed.is_empty() && !ls.starts_with(':') {
                event_data = trimmed;
            }
        }
    }
    (event_type, event_data)
}

fn kiro_parse_json_with_event_type(event_data: &[u16], event_type: &[u16]) -> Value {
    // try { data = JSON.parse(eventData); data._eventType = eventType } catch { fallback }
    let fallback = || {
        let mut o = Map::new();
        js_set(&mut o, "text", val_of(event_data));
        js_set(&mut o, "_eventType", val_of(event_type));
        Value::Object(o)
    };
    // JSON.parse input is a JS string; lone surrogates can't cross &str —
    // lossy conversion only diverges on surrogate-bearing JSON text.
    let text = String::from_utf16_lossy(event_data);
    let mut data = match js_json_parse(&text) {
        Ok(v) => v,
        Err(_) => return fallback(),
    };
    match index_write(&mut data, "_eventType", val_of(event_type)) {
        Ok(()) => data,
        Err(_) => fallback(),
    }
}

// `{...obj, key: val}` — indexmap insert preserves existing-key position
fn kiro_spread_set(obj: &Value, key: &str, val: Value) -> Value {
    match obj {
        Value::Object(m) => {
            let mut out = m.clone();
            js_set(&mut out, key, val);
            Value::Object(out)
        }
        // `{...null}` / `{...undefined}` → {}; primitives unreachable here
        _ => {
            let mut out = Map::new();
            js_set(&mut out, key, val);
            Value::Object(out)
        }
    }
}

// JS arrays accept named props (`state.responseId = …`) invisible to JSON;
// normalize internally and denormalize on return (commandcode precedent).
fn kiro_inner(chunk: &Value, state: &mut Value, now: &Value) -> Result<Value, String> {
    if !js_truthy(chunk) {
        return Ok(Value::Null);
    }

    // Already-OpenAI chunk pass-through with tool-name restore
    let obj = kiro_read(chunk, "object")?;
    if kiro_str_eq(&obj, "chat.completion.chunk") {
        let choices = kiro_read(chunk, "choices")?;
        if js_truthy(&choices) {
            // !state?.toolNameMap?.size → return chunk unchanged
            let tnm = kiro_opt_read(state, "toolNameMap")?;
            let size = if tnm.is_null() || js_values::js::is_undefined(&tnm) {
                js_values::js::undefined()
            } else {
                kiro_mapish_size(&tnm)?
            };
            if !js_truthy(&size) {
                return Ok(chunk.clone());
            }
            // choices.map — non-array throws like JS
            let Value::Array(choices_arr) = &choices else {
                return Err("TypeError: chunk.choices.map is not a function".into());
            };
            let mut mapped_choices = Vec::with_capacity(choices_arr.len());
            for choice in choices_arr {
                let calls = kiro_opt_read(&kiro_opt_read(choice, "delta")?, "tool_calls")?;
                if !matches!(calls, Value::Array(_)) {
                    mapped_choices.push(choice.clone());
                    continue;
                }
                let Value::Array(calls_arr) = &calls else {
                    unreachable!()
                };
                let mut mapped_calls = Vec::with_capacity(calls_arr.len());
                for tc in calls_arr {
                    let func = kiro_opt_read(tc, "function")?;
                    let name = kiro_opt_read(&func, "name")?;
                    if !js_truthy(&name) {
                        mapped_calls.push(tc.clone());
                        continue;
                    }
                    let restored = kiro_restore_tool_name(state, &name)?;
                    let new_func = kiro_spread_set(&func, "name", restored);
                    mapped_calls.push(kiro_spread_set(tc, "function", new_func));
                }
                let delta = kiro_opt_read(choice, "delta")?;
                let new_delta = kiro_spread_set(&delta, "tool_calls", Value::Array(mapped_calls));
                mapped_choices.push(kiro_spread_set(choice, "delta", new_delta));
            }
            return Ok(kiro_spread_set(
                chunk,
                "choices",
                Value::Array(mapped_choices),
            ));
        }
    }

    // String chunk → SSE parse
    let data = if js_typeof(chunk) == "string" {
        let (et, ed) = kiro_parse_sse(chunk);
        if ed.is_empty() {
            return Ok(Value::Null);
        }
        kiro_parse_json_with_event_type(&ed, &et)
    } else {
        chunk.clone()
    };

    // Initialize state if needed
    let rid = kiro_read(state, "responseId")?;
    if !js_truthy(&rid) {
        state_assign(
            state,
            "responseId",
            val_of_str(&format!("chatcmpl-{}", now_string(now)?)),
        )?;
        state_assign(state, "created", created_seconds(now))?;
        state_assign(state, "chunkIndex", js_values::js::number(0.0))?;
    }

    let event_type = kiro_or(
        kiro_or(kiro_read(&data, "_eventType")?, kiro_read(&data, "event")?),
        val_of_str(""),
    );
    let chunk_index_zero = kiro_strict_eq_zero(&kiro_read(state, "chunkIndex")?);

    // assistantResponseEvent
    if kiro_str_eq(&event_type, "assistantResponseEvent")
        || js_truthy(&kiro_read(&data, "assistantResponseEvent")?)
    {
        let are = kiro_opt_read(&data, "assistantResponseEvent")?;
        let content = kiro_or(
            kiro_or(
                kiro_opt_read(&are, "content")?,
                kiro_read(&data, "content")?,
            ),
            val_of_str(""),
        );
        if !js_truthy(&content) {
            return Ok(Value::Null);
        }
        let (id, created, model) = kiro_chunk_meta(state)?;
        let mut delta = Map::new();
        if chunk_index_zero {
            js_set(&mut delta, "role", val_of_str("assistant"));
        }
        js_set(&mut delta, "content", content);
        let out = build_chunk(&id, &created, &model, Value::Object(delta), Value::Null);
        kiro_chunk_index_inc(state)?;
        return Ok(out);
    }

    // reasoningContentEvent
    if kiro_str_eq(&event_type, "reasoningContentEvent")
        || js_truthy(&kiro_read(&data, "reasoningContentEvent")?)
    {
        let reasoning = kiro_or(kiro_read(&data, "reasoningContentEvent")?, data.clone());
        let content = if js_typeof(&reasoning) == "string" {
            reasoning.clone()
        } else {
            kiro_or(
                kiro_or(
                    kiro_or(
                        kiro_read(&reasoning, "text")?,
                        kiro_read(&reasoning, "content")?,
                    ),
                    kiro_read(&data, "content")?,
                ),
                val_of_str(""),
            )
        };
        if !js_truthy(&content) {
            return Ok(Value::Null);
        }
        let (id, created, model) = kiro_chunk_meta(state)?;
        let out = build_chunk(
            &id,
            &created,
            &model,
            kiro_reasoning_delta(&content, chunk_index_zero),
            Value::Null,
        );
        kiro_chunk_index_inc(state)?;
        return Ok(out);
    }

    // toolUseEvent
    if kiro_str_eq(&event_type, "toolUseEvent") || js_truthy(&kiro_read(&data, "toolUseEvent")?) {
        state_assign(state, "hadToolUse", Value::Bool(true))?;
        let tool_use = kiro_or(kiro_read(&data, "toolUseEvent")?, data.clone());
        let tool_call_id = kiro_or(
            kiro_read(&tool_use, "toolUseId")?,
            val_of_str(&format!("call_{}", now_string(now)?)),
        );
        let tool_name = kiro_restore_tool_name(state, &kiro_read(&tool_use, "name")?)?;
        let tool_input = kiro_or(kiro_read(&tool_use, "input")?, Value::Object(Map::new()));
        let args = match js_json_stringify(&tool_input)? {
            Some(units) => val_of(&units),
            None => js_values::js::undefined(),
        };
        let (id, created, model) = kiro_chunk_meta(state)?;
        let mut func = Map::new();
        js_set(&mut func, "name", tool_name);
        js_set(&mut func, "arguments", args);
        let mut tc = Map::new();
        js_set(&mut tc, "index", js_values::js::number(0.0));
        js_set(&mut tc, "id", tool_call_id);
        js_set(&mut tc, "type", val_of_str("function"));
        js_set(&mut tc, "function", Value::Object(func));
        let mut delta = Map::new();
        if chunk_index_zero {
            js_set(&mut delta, "role", val_of_str("assistant"));
        }
        js_set(
            &mut delta,
            "tool_calls",
            Value::Array(vec![Value::Object(tc)]),
        );
        let out = build_chunk(&id, &created, &model, Value::Object(delta), Value::Null);
        kiro_chunk_index_inc(state)?;
        return Ok(out);
    }

    // messageStopEvent / done
    if kiro_str_eq(&event_type, "messageStopEvent")
        || kiro_str_eq(&event_type, "done")
        || js_truthy(&kiro_read(&data, "messageStopEvent")?)
    {
        let had = kiro_read(state, "hadToolUse")?;
        let reason_in = if js_truthy(&had) {
            val_of_str("tool_use")
        } else {
            val_of_str("stop")
        };
        let finish = kiro_finish(&reason_in);
        state_assign(state, "finishReason", finish.clone())?;
        let (id, created, model) = kiro_chunk_meta(state)?;
        let mut out = build_chunk(&id, &created, &model, Value::Object(Map::new()), finish);
        let usage = kiro_read(state, "usage")?;
        if js_truthy(&usage) && js_typeof(&usage) == "object" {
            index_write(&mut out, "usage", usage)?;
        }
        return Ok(out);
    }

    // usageEvent
    if kiro_str_eq(&event_type, "usageEvent") || js_truthy(&kiro_read(&data, "usageEvent")?) {
        let raw = kiro_or(kiro_read(&data, "usageEvent")?, data.clone());
        let usage = kiro_usage(&raw)?;
        if js_truthy(&usage) {
            state_assign(state, "usage", usage)?;
        }
        return Ok(Value::Null);
    }

    Ok(Value::Null)
}

/// Staged contract: `(chunk, state, { now }) -> { response, state }`.
pub fn kiro_to_open_ai_response(
    chunk: Value,
    state: Value,
    entropy: Value,
) -> Result<Value, String> {
    // `entropy.now` evaluated eagerly by the oracle wrapper.
    let now = entropy_now(&entropy)?;
    let was_array = matches!(state, Value::Array(_));
    let mut st = if was_array {
        array_state_to_object(state)
    } else {
        state
    };
    let response = kiro_inner(&chunk, &mut st, &now)?;
    let st_out = if was_array {
        object_state_to_array(std::mem::take(&mut st))
    } else {
        st
    };
    Ok(serde_json::json!({ "response": response, "state": st_out }))
}
