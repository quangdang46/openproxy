#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

const PRIVATE_KEY_PREFIX: &str = "zed-rsa-pkcs1:";

// ---- shared JS-semantics helpers (same conventions as sibling crates) ---------

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if js_values::js::string_units(v).is_some() {
                "string"
            } else if js_values::js::as_number(v).is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if marker(v, "$undefined").is_some() {
                "undefined"
            } else {
                "object"
            }
        }
    }
}

fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match js_typeof(v) {
        "undefined" => false,
        "object" => !v.is_null(),
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => js_values::js::as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .is_some_and(|s| s != "0"),
        "string" => js_values::js::string_units(v).is_some_and(|u| !u.is_empty()),
        _ => false,
    }
}

fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

/// `obj.key` read that never throws: nullish/primitive → miss.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// Whether a plain object has an own `toString` property. Over the wire every
/// value is non-callable, so `String(v)`/`Number(v)` hit
/// `TypeError: Cannot convert object to primitive value` (the own property
/// shadows `Object.prototype.toString`; `valueOf` alone cannot save it).
fn has_own_to_string(v: &Value) -> bool {
    matches!(v, Value::Object(o) if o.contains_key("toString"))
}

const TO_PRIMITIVE_ERR: &str = "TypeError: Cannot convert object to primitive value";

/// `String(v)` preserving UTF-16 units (lone surrogates).
fn js_str_units(v: &Value) -> Result<Vec<u16>, String> {
    match js_typeof(v) {
        "undefined" => Ok("undefined".encode_utf16().collect()),
        "object" => {
            if v.is_null() {
                return Ok("null".encode_utf16().collect());
            }
            if let Some(units) = js_values::js::string_units(v) {
                return Ok(units);
            }
            if marker(v, "$date").is_some() {
                // Date#toString is locale/TZ dependent; only reachable on
                // inputs the wire cannot carry faithfully.
                return Ok("Invalid Date".encode_utf16().collect());
            }
            if marker(v, "$map").is_some() {
                return Ok("[object Map]".encode_utf16().collect());
            }
            if marker(v, "$set").is_some() {
                return Ok("[object Set]".encode_utf16().collect());
            }
            if marker(v, "$bigint").is_some() {
                return Ok(marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .unwrap_or_default()
                    .encode_utf16()
                    .collect());
            }
            if let Some(buf) = marker(v, "$buffer") {
                // Buffer#toString() is UTF-8 decode (with U+FFFD on invalid
                // sequences), unlike Uint8Array's join(",").
                let bytes = marker_bytes(buf);
                return Ok(String::from_utf8_lossy(&bytes).encode_utf16().collect());
            }
            if let Some(bytes) = marker(v, "$bytes") {
                // Uint8Array#toString = join(",") of the byte values.
                let mut parts = Vec::new();
                for b in bytes.as_array().into_iter().flatten() {
                    let s = js_str_units(b)?;
                    parts.push(String::from_utf16_lossy(&s));
                }
                return Ok(parts.join(",").encode_utf16().collect());
            }
            match v {
                Value::Array(items) => {
                    // Array#toString = join(",") — null/undefined → "".
                    let mut out: Vec<u16> = Vec::new();
                    for (i, x) in items.iter().enumerate() {
                        if i > 0 {
                            out.push(b',' as u16);
                        }
                        if !is_nullish(x) {
                            out.extend(js_str_units(x)?);
                        }
                    }
                    Ok(out)
                }
                Value::Object(_) => {
                    if has_own_to_string(v) {
                        Err(TO_PRIMITIVE_ERR.to_string())
                    } else {
                        Ok("[object Object]".encode_utf16().collect())
                    }
                }
                _ => unreachable!("js_typeof object covers all remaining values"),
            }
        }
        "number" => Ok(js_values::js::number_to_string(
            js_values::js::as_number(v).unwrap_or(f64::NAN),
        )
        .encode_utf16()
        .collect()),
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            "true"
        } else {
            "false"
        }
        .encode_utf16()
        .collect()),
        "string" => Ok(js_values::js::string_units(v).unwrap_or_default()),
        "bigint" => Ok(marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .encode_utf16()
            .collect()),
        _ => Ok(Vec::new()),
    }
}

fn js_string(v: &Value) -> Result<Value, String> {
    Ok(js_values::js::utf16_string(&js_str_units(v)?))
}

/// `ToNumber(v)` for the `Buffer.from` byte/length coercions. BigInt throws;
/// objects go through ToPrimitive (own `toString` → TypeError, else
/// "[object Object]" → NaN).
fn js_to_number(v: &Value) -> Result<f64, String> {
    match js_typeof(v) {
        "undefined" => Ok(f64::NAN),
        "object" => {
            if v.is_null() {
                return Ok(0.0);
            }
            if let Some(n) = js_values::js::as_number(v) {
                return Ok(n);
            }
            if marker(v, "$date").is_some() {
                return Ok(date_ms(v).unwrap_or(f64::NAN));
            }
            if marker(v, "$bigint").is_some() {
                return Err("TypeError: Cannot convert a BigInt value to a number".into());
            }
            if let Some(units) = js_values::js::string_units(v) {
                return Ok(js_str_to_number(&String::from_utf16_lossy(&units)));
            }
            if let Some(buf) = marker(v, "$buffer") {
                // Buffer → ToPrimitive → toString (utf8) → ToNumber → NaN.
                let bytes = marker_bytes(buf);
                return Ok(js_str_to_number(&String::from_utf8_lossy(&bytes)));
            }
            if marker(v, "$bytes").is_some()
                || marker(v, "$map").is_some()
                || marker(v, "$set").is_some()
            {
                return Ok(js_str_to_number(
                    &js_str_units(v)
                        .map(|u| String::from_utf16_lossy(&u))
                        .unwrap_or_default(),
                ));
            }
            let s = js_str_units(v)?;
            Ok(js_str_to_number(&String::from_utf16_lossy(&s)))
        }
        "number" => Ok(js_values::js::as_number(v).unwrap_or(f64::NAN)),
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            1.0
        } else {
            0.0
        }),
        "string" => Ok(js_str_to_number(&String::from_utf16_lossy(
            &js_values::js::string_units(v).unwrap_or_default(),
        ))),
        "bigint" => Err("TypeError: Cannot convert a BigInt value to a number".into()),
        _ => Ok(f64::NAN),
    }
}

/// `$date` marker → epoch milliseconds (ISO text or 'Invalid').
fn date_ms(v: &Value) -> Option<f64> {
    let s = marker(v, "$date")?.as_str()?;
    if s == "Invalid" || s.is_empty() {
        return Some(f64::NAN);
    }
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
    let y = if mo <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 86_400 + h * 3_600 + mi * 60 + sec) * 1_000 + ms) as f64)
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

/// JS decimal literal grammar for ToNumber.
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

/// One `Buffer.from` byte: `ToInt32(ToNumber(v)) & 0xFF`.
fn byte_of(v: &Value) -> Result<u8, String> {
    let n = js_to_number(v)?;
    if !n.is_finite() {
        return Ok(0);
    }
    Ok(n.trunc().rem_euclid(256.0) as u8)
}

/// Byte list inside a `$buffer`/`$bytes` marker.
fn marker_bytes(v: &Value) -> Vec<u8> {
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|b| {
                    js_values::js::as_number(b)
                        .map(|n| {
                            if !n.is_finite() {
                                0u8
                            } else {
                                n.trunc().rem_euclid(256.0) as u8
                            }
                        })
                        .unwrap_or(0)
                })
                .collect()
        })
        .unwrap_or_default()
}

const BUFFER_FROM_ERR: &str = "TypeError: The first argument must be of type string or an instance of Buffer, ArrayBuffer, or Array or an Array-like Object. Received ";

/// `inspect`-style number inside `type number (X)`: Node prints `-0`, `NaN`,
/// `Infinity` where `String(n)` would print `0`.
fn num_desc(n: f64) -> String {
    if n == 0.0 && n.is_sign_negative() {
        "-0".into()
    } else {
        js_values::js::number_to_string(n)
    }
}

/// `String(v) === s` for plain or `$utf16` strings.
fn js_str_eq(v: &Value, s: &str) -> bool {
    js_values::js::string_units(v).is_some_and(|u| u == s.encode_utf16().collect::<Vec<u16>>())
}

/// The "Received X" half of `ERR_INVALID_ARG_TYPE` (lib/buffer.js →
/// internal/errors): primitives get `type X (v)`; objects resolve
/// `value.constructor`, require it truthy, then `'name' in ctor`.
fn received_desc(v: &Value) -> Result<String, String> {
    match js_typeof(v) {
        "undefined" => Ok("undefined".into()),
        "object" => {
            if v.is_null() {
                return Ok("null".into());
            }
            if marker(v, "$map").is_some() {
                return Ok("an instance of Map".into());
            }
            if marker(v, "$set").is_some() {
                return Ok("an instance of Set".into());
            }
            if marker(v, "$date").is_some() {
                return Ok("an instance of Date".into());
            }
            let ctor = match safe_prop(v, "constructor") {
                Some(c) => c,
                // Object.prototype.constructor === Object → name "Object".
                None => return Ok("an instance of Object".into()),
            };
            if !js_truthy(ctor) {
                return Ok("[Object]".into());
            }
            match js_typeof(ctor) {
                // `'name' in ctor`: only own props exist over the wire.
                "object" => match ctor {
                    Value::Object(o) => match o.get("name") {
                        Some(name) => {
                            let units = js_str_units(name)?;
                            Ok(format!(
                                "an instance of {}",
                                String::from_utf16_lossy(&units)
                            ))
                        }
                        None => Ok("[Object]".into()),
                    },
                    _ => Ok("[Object]".into()),
                },
                // `'name' in <primitive>` throws before the Buffer error.
                _ => {
                    let units = js_str_units(ctor)?;
                    Err(format!(
                        "TypeError: Cannot use 'in' operator to search for 'name' in {}",
                        String::from_utf16_lossy(&units)
                    ))
                }
            }
        }
        "number" => Ok(format!(
            "type number ({})",
            num_desc(js_values::js::as_number(v).unwrap_or(f64::NAN))
        )),
        "boolean" => Ok(format!(
            "type boolean ({})",
            if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            }
        )),
        "bigint" => Ok(format!(
            "type bigint ({}n)",
            marker(v, "$bigint")
                .and_then(|b| b.as_str())
                .unwrap_or_default()
        )),
        _ => Ok("an instance of Object".into()),
    }
}

/// `Buffer.from(value)` bytes — mirrors lib/buffer.js `Buffer.from`:
/// `value.valueOf && value.valueOf()` runs before `fromObject`, a string or
/// object `valueOf` result recurses through `from`, `fromObject` handles
/// `length`/`type:'Buffer'+data`, and anything else hits
/// `ERR_INVALID_ARG_TYPE`.
fn buffer_from(v: &Value) -> Result<Vec<u8>, String> {
    match js_typeof(v) {
        "string" => {
            let units = js_values::js::string_units(v).unwrap_or_default();
            Ok(String::from_utf16_lossy(&units).as_bytes().to_vec())
        }
        "object" => {
            if v.is_null() {
                return Err(format!("{BUFFER_FROM_ERR}{}", received_desc(v)?));
            }
            if let Some(b) = marker(v, "$buffer") {
                return Ok(marker_bytes(b));
            }
            if let Some(b) = marker(v, "$bytes") {
                return Ok(marker_bytes(b));
            }
            if marker(v, "$map").is_some() {
                return Err(format!("{BUFFER_FROM_ERR}{}", received_desc(v)?));
            }
            if marker(v, "$set").is_some() {
                return Err(format!("{BUFFER_FROM_ERR}{}", received_desc(v)?));
            }
            if let Some(d) = marker(v, "$date") {
                // `Date.prototype[Symbol.toPrimitive]('string')` yields
                // `Date#toString` bytes. 'Invalid' is locale-independent;
                // valid dates embed the local TZ name and cannot cross the
                // wire faithfully (documented divergence).
                return match d.as_str() {
                    Some("Invalid") => Ok(b"Invalid Date".to_vec()),
                    _ => Err(format!("{BUFFER_FROM_ERR}{}", received_desc(v)?)),
                };
            }
            match v {
                Value::Array(items) => items.iter().map(byte_of).collect(),
                Value::Object(o) => {
                    // `value.valueOf && value.valueOf()`: a truthy non-callable
                    // own valueOf throws; a falsy string '' recurses to
                    // `from('')` → empty; other falsy values fall through.
                    if let Some(vo) = o.get("valueOf") {
                        if js_truthy(vo) {
                            return Err("TypeError: value.valueOf is not a function".into());
                        }
                        if !is_nullish(vo) && js_typeof(vo) == "string" {
                            return Ok(Vec::new());
                        }
                    }
                    // `fromObject`: `obj.length !== undefined` (a real
                    // ArrayBuffer `obj.buffer` cannot cross the wire).
                    match o.get("length") {
                        Some(lv) if !is_undef(lv) => {
                            // `typeof obj.length !== 'number'` → empty buffer.
                            if js_typeof(lv) != "number" {
                                return Ok(Vec::new());
                            }
                            array_like_bytes(o, lv)
                        }
                        _ => {
                            // `obj.type === 'Buffer' && ArrayIsArray(obj.data)`.
                            let is_buf = o.get("type").is_some_and(|t| {
                                js_typeof(t) == "string" && js_str_eq(t, "Buffer")
                            });
                            if is_buf && let Some(Value::Array(data)) = o.get("data") {
                                return data.iter().map(byte_of).collect();
                            }
                            Err(format!("{BUFFER_FROM_ERR}{}", received_desc(v)?))
                        }
                    }
                }
                _ => unreachable!("js_typeof object covers all remaining values"),
            }
        }
        _ => Err(format!("{BUFFER_FROM_ERR}{}", received_desc(v)?)),
    }
}

/// `Buffer.from({length: n, 0: .., ...})`: length must be a JS number
/// (anything else → 0 bytes); elements coerce like array items.
fn array_like_bytes(o: &Map<String, Value>, len_v: &Value) -> Result<Vec<u8>, String> {
    let len = if js_typeof(len_v) == "number" {
        let n = js_values::js::as_number(len_v).unwrap_or(f64::NAN);
        if n.is_nan() {
            0.0
        } else {
            n.trunc().clamp(0.0, 9_007_199_254_740_991.0)
        }
    } else {
        0.0
    };
    // Node attempts a real allocation; anything beyond a sane buffer fails.
    if len > 2_147_483_647.0 {
        return Err("RangeError: Array buffer allocation failed".into());
    }
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len as usize {
        let elem = o.get(&i.to_string());
        out.push(match elem {
            Some(e) => byte_of(e)?,
            None => 0,
        });
    }
    Ok(out)
}

/// base64url without padding.
fn b64url_encode(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(T[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(T[n as usize & 63] as char);
        }
    }
    out
}

/// Node's forgiving base64/base64url decode: union alphabet
/// (`+`/`-` → 62, `/`/`_` → 63), every other byte skipped, continuous
/// MSB-first bitstream, trailing <8 bits dropped.
fn b64url_decode_lenient(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3 + 3);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for &b in bytes {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            // Node's base64 decoder treats '=' as a hard stop: everything
            // after the first padding char is discarded ("QUJD=REVG" → "ABC").
            b'=' => break,
            _ => continue,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    out
}

// ---- ported exports ------------------------------------------------------------

/// Port of `encodeZedPrivateKeyVerifier` (`open-sse/shared/zedAuth.js:60`).
pub fn encode_zed_private_key_verifier(private_key_pem: Value) -> Result<Value, String> {
    let bytes = buffer_from(&private_key_pem)?;
    Ok(Value::String(format!(
        "{PRIVATE_KEY_PREFIX}{}",
        b64url_encode(&bytes)
    )))
}

/// Port of `decodeZedPrivateKeyVerifier` (`open-sse/shared/zedAuth.js:64`).
pub fn decode_zed_private_key_verifier(verifier: Value) -> Result<Value, String> {
    // `const value = String(verifier || "")`
    let raw = if js_truthy(&verifier) {
        js_str_units(&verifier)?
    } else {
        Vec::new()
    };
    let prefix_units: Vec<u16> = PRIVATE_KEY_PREFIX.encode_utf16().collect();
    if raw.len() < prefix_units.len() || raw[..prefix_units.len()] != prefix_units[..] {
        return Err("Missing Zed private key verifier; restart the login flow".into());
    }
    let payload = &raw[prefix_units.len()..];
    let payload_str = String::from_utf16_lossy(payload);
    let bytes = b64url_decode_lenient(payload_str.as_bytes());
    let text = String::from_utf8_lossy(&bytes);
    Ok(js_values::js::utf16_string(
        &text.encode_utf16().collect::<Vec<u16>>(),
    ))
}

/// JS `trim()`: Unicode whitespace plus U+FEFF (ZWNBSP), which Rust's
/// `char::is_whitespace` does not cover.
fn js_trim_units(units: &[u16]) -> &[u16] {
    const JS_WS: &[u16] = &[
        0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x20, 0xa0, 0x1680, 0x2000, 0x2001, 0x2002, 0x2003, 0x2004,
        0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200a, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000,
        0xfeff,
    ];
    let is_ws = |u: u16| JS_WS.contains(&u);
    let start = units.iter().position(|u| !is_ws(*u)).unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|u| !is_ws(*u))
        .map(|i| i + 1)
        .unwrap_or(start);
    &units[start..end.max(start)]
}

/// `JSON.parse` — serde_json first; on failure a small hand-rolled parser
/// that additionally accepts lone `\uD800`-`\uDFFF` escapes (which
/// `JSON.parse` allows and serde_json rejects), emitting `$utf16` markers so
/// the surrogates survive to the output.
fn js_json_parse(text: &str) -> Result<Value, String> {
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        return Ok(v);
    }
    JsonParser::new(text)
        .parse()
        .map_err(|_| "invalid JSON".to_string())
}

struct JsonParser<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self { s, i: 0 }
    }

    fn byte(&self) -> Option<u8> {
        self.s.as_bytes().get(self.i).copied()
    }

    fn ws(&mut self) {
        while matches!(self.byte(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn ch(&mut self) -> Option<char> {
        let c = self.s.get(self.i..)?.chars().next()?;
        self.i += c.len_utf8();
        Some(c)
    }

    fn peek_ch(&self) -> Option<char> {
        self.s.get(self.i..)?.chars().next()
    }

    fn parse(mut self) -> Result<Value, ()> {
        self.ws();
        let v = self.value(0)?;
        self.ws();
        if self.i == self.s.len() {
            Ok(v)
        } else {
            Err(())
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, ()> {
        if depth > 512 {
            return Err(());
        }
        self.ws();
        match self.byte().ok_or(())? {
            b'{' => self.object(depth),
            b'[' => self.array(depth),
            b'"' => Ok(self.string_value()?),
            b't' => self.lit("true", Value::Bool(true)),
            b'f' => self.lit("false", Value::Bool(false)),
            b'n' => self.lit("null", Value::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(()),
        }
    }

    fn lit(&mut self, word: &str, v: Value) -> Result<Value, ()> {
        if self.s[self.i..].starts_with(word) {
            self.i += word.len();
            Ok(v)
        } else {
            Err(())
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, ()> {
        self.i += 1; // '{'
        let mut map = Map::new();
        self.ws();
        if self.byte() == Some(b'}') {
            self.i += 1;
            return Ok(Value::Object(map));
        }
        loop {
            self.ws();
            if self.byte() != Some(b'"') {
                return Err(());
            }
            let key_units = self.string_units()?;
            let key: String = String::from_utf16_lossy(&key_units);
            self.ws();
            if self.byte() != Some(b':') {
                return Err(());
            }
            self.i += 1;
            let val = self.value(depth + 1)?;
            map.insert(key, val);
            self.ws();
            match self.byte() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(Value::Object(map));
                }
                _ => return Err(()),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Value, ()> {
        self.i += 1; // '['
        let mut items = Vec::new();
        self.ws();
        if self.byte() == Some(b']') {
            self.i += 1;
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            self.ws();
            match self.byte() {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(Value::Array(items));
                }
                _ => return Err(()),
            }
        }
    }

    /// JSON string → `Value::String`, or a `$utf16` marker when the units
    /// contain lone surrogates.
    fn string_value(&mut self) -> Result<Value, ()> {
        let units = self.string_units()?;
        Ok(js_values::js::utf16_string(&units))
    }

    /// `"..."` → UTF-16 units, with `\uXXXX` surrogate handling matching
    /// `JSON.parse` (pairs combine; lone halves are kept).
    fn string_units(&mut self) -> Result<Vec<u16>, ()> {
        if self.byte() != Some(b'"') {
            return Err(());
        }
        self.i += 1;
        let mut units = Vec::new();
        loop {
            let c = self.ch().ok_or(())?;
            match c {
                '"' => return Ok(units),
                '\\' => {
                    let e = self.ch().ok_or(())?;
                    match e {
                        '"' => units.push(0x22),
                        '\\' => units.push(0x5c),
                        '/' => units.push(0x2f),
                        'b' => units.push(0x08),
                        'f' => units.push(0x0c),
                        'n' => units.push(0x0a),
                        'r' => units.push(0x0d),
                        't' => units.push(0x09),
                        'u' => {
                            let h1 = self.hex4()?;
                            if (0xd800..0xdc00).contains(&h1) {
                                // High surrogate: pair only with a following
                                // low surrogate; otherwise it stays lone.
                                let save = self.i;
                                if self.peek_ch() == Some('\\') {
                                    self.i += 1;
                                    if self.peek_ch() == Some('u') {
                                        self.i += 1;
                                        let h2 = self.hex4()?;
                                        if (0xdc00..0xe000).contains(&h2) {
                                            units.push(h1);
                                            units.push(h2);
                                            continue;
                                        }
                                    }
                                }
                                self.i = save;
                                units.push(h1);
                            } else {
                                units.push(h1);
                            }
                        }
                        _ => return Err(()),
                    }
                }
                c if (c as u32) < 0x20 => return Err(()),
                c => {
                    let mut buf = [0u16; 2];
                    let encoded = c.encode_utf16(&mut buf);
                    units.extend_from_slice(encoded);
                }
            }
        }
    }

    fn hex4(&mut self) -> Result<u16, ()> {
        let mut v: u16 = 0;
        for _ in 0..4 {
            let c = self.ch().ok_or(())?;
            let d = c.to_digit(16).ok_or(())?;
            v = v * 16 + d as u16;
        }
        Ok(v)
    }

    /// JSON number → f64; non-finite results cross as `$num` markers.
    fn number(&mut self) -> Result<Value, ()> {
        let start = self.i;
        if self.byte() == Some(b'-') {
            self.i += 1;
        }
        match self.byte() {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.byte(), Some(b'0'..=b'9')) {
                    self.i += 1;
                }
            }
            _ => return Err(()),
        }
        if self.byte() == Some(b'.') {
            self.i += 1;
            let ds = self.i;
            while matches!(self.byte(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
            if self.i == ds {
                return Err(());
            }
        }
        if matches!(self.byte(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.byte(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            let ds = self.i;
            while matches!(self.byte(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
            if self.i == ds {
                return Err(());
            }
        }
        let text = &self.s[start..self.i];
        // Grammar guarantees a valid literal; "01"-style input already failed
        // above because a leading 0 consumes only itself.
        let n: f64 = text.parse().map_err(|_| ())?;
        if n.is_finite() {
            serde_json::Number::from_f64(n).map(Value::Number).ok_or(())
        } else {
            Ok(js_values::js::number(n))
        }
    }
}

/// `new URL(raw)` (WHATWG) → `(query, cannot-fail)`; Err where the JS throws.
fn url_parse(raw: &str) -> Result<url::Url, String> {
    url::Url::parse(raw).map_err(|e| format!("TypeError: {e}"))
}

/// `url.searchParams` pairs, decoded like `URLSearchParams.forEach`.
fn url_pairs(u: &url::Url) -> Vec<(String, String)> {
    u.query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// `data.user_id || data.userId` style reads on a plain JSON value.
/// `data` is never null here (checked by caller); primitives read as undefined.
fn data_prop<'a>(data: &'a Value, key: &str) -> Option<&'a Value> {
    safe_prop(data, key)
}

/// Port of `parseZedCallbackPayload` (`open-sse/shared/zedAuth.js:102`).
pub fn parse_zed_callback_payload(input: Value) -> Result<Value, String> {
    // `const raw = String(input || "").trim()`
    let raw_units = if js_truthy(&input) {
        js_str_units(&input)?
    } else {
        Vec::new()
    };
    let raw = js_trim_units(&raw_units);
    if raw.is_empty() {
        return Err("Missing Zed callback URL".into());
    }
    let raw_str = String::from_utf16_lossy(raw);

    let data = match js_json_parse(&raw_str) {
        Ok(v) => v,
        Err(_) => {
            // Not JSON → URL / bare-query path.
            let url = match url_parse(&raw_str) {
                Ok(u) => u,
                Err(_) => {
                    // Accept pathname+query, a bare query, or a lone query
                    // string — only the part after the FIRST '?' is parsed.
                    let query = if let Some(i) = raw_str.find('?') {
                        &raw_str[i + 1..]
                    } else {
                        raw_str.strip_prefix('?').unwrap_or(&raw_str)
                    };
                    let fallback = format!("http://127.0.0.1/?{query}");
                    url_parse(&fallback).map_err(|_| "Invalid Zed callback URL".to_string())?
                }
            };
            let mut map = Map::new();
            for (k, v) in url_pairs(&url) {
                map.insert(k, Value::String(v));
            }
            Value::Object(map)
        }
    };

    // `data.user_id` throws on a null JSON payload before the friendly error.
    if data.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'user_id')".to_string());
    }

    // `data.user_id || data.userId` — first truthy, else last candidate.
    let or_chain = |keys: &[&str]| -> Option<&Value> {
        let mut last = None;
        for k in keys {
            if let Some(v) = data_prop(&data, k) {
                last = Some(v);
                if js_truthy(v) {
                    return Some(v);
                }
            }
        }
        last
    };
    let user_id = or_chain(&["user_id", "userId"]);
    let access_token = or_chain(&["access_token", "accessToken", "token"]);

    let (Some(user_id), Some(access_token)) = (user_id, access_token) else {
        return Err("Zed callback must include user_id and access_token".into());
    };
    if !js_truthy(user_id) || !js_truthy(access_token) {
        return Err("Zed callback must include user_id and access_token".into());
    }
    let mut out = Map::new();
    out.insert("userId".into(), js_string(user_id)?);
    out.insert("encryptedAccessToken".into(), js_string(access_token)?);
    Ok(Value::Object(out))
}

/// Port of `buildZedUserAuthHeader` (`open-sse/shared/zedAuth.js:176`).
pub fn build_zed_user_auth_header(credentials: Value) -> Result<Value, String> {
    let empty = json!({});
    let psd_raw = safe_prop(&credentials, "providerSpecificData");
    let psd = match psd_raw {
        Some(v) if js_truthy(v) => v,
        _ => &empty,
    };
    // `psd.userId || credentials?.userId` / `credentials?.accessToken || credentials?.apiKey`
    let user_id = match safe_prop(psd, "userId") {
        Some(v) if js_truthy(v) => v,
        _ => safe_prop(&credentials, "userId").unwrap_or(&Value::Null),
    };
    let access_token = match safe_prop(&credentials, "accessToken") {
        Some(v) if js_truthy(v) => v,
        _ => safe_prop(&credentials, "apiKey").unwrap_or(&Value::Null),
    };
    if !js_truthy(user_id) || !js_truthy(access_token) {
        return Err("Zed credential is missing userId or accessToken".into());
    }
    let mut units = js_str_units(user_id)?;
    units.push(b' ' as u16);
    units.extend(js_str_units(access_token)?);
    Ok(js_values::js::utf16_string(&units))
}

/// `normalizeOrganizationId` / `normalizeZedModelId` — identical shape:
/// falsy → "", string → itself, object → `[0]`/`id` string else `String(v)`.
fn normalize_id_like(v: &Value) -> Result<Value, String> {
    if !js_truthy(v) {
        return Ok(Value::String(String::new()));
    }
    match js_typeof(v) {
        "string" => Ok(js_values::js::utf16_string(
            &js_values::js::string_units(v).unwrap_or_default(),
        )),
        "object" => {
            // `value[0]` when it's a string (arrays index; typed arrays and
            // Maps never yield a string here).
            let first = match v {
                Value::Array(a) => a.first(),
                Value::Object(o) => o.get("0"),
                _ => None,
            };
            if let Some(f) = first
                && js_typeof(f) == "string"
            {
                return Ok(js_values::js::utf16_string(
                    &js_values::js::string_units(f).unwrap_or_default(),
                ));
            }
            if let Some(id) = safe_prop(v, "id")
                && js_typeof(id) == "string"
            {
                return Ok(js_values::js::utf16_string(
                    &js_values::js::string_units(id).unwrap_or_default(),
                ));
            }
            js_string(v)
        }
        _ => js_string(v),
    }
}

/// Port of `resolveZedOrganizationId` (`open-sse/shared/zedAuth.js:244`).
pub fn resolve_zed_organization_id(
    credentials: Value,
    user_info: Option<Value>,
) -> Result<Value, String> {
    let empty = json!({});
    let psd_raw = safe_prop(&credentials, "providerSpecificData");
    let psd = match psd_raw {
        Some(v) if js_truthy(v) => v,
        _ => &empty,
    };
    // `psd.organizationId || psd.defaultOrganizationId`
    let explicit_raw = match safe_prop(psd, "organizationId") {
        Some(v) if js_truthy(v) => v,
        _ => safe_prop(psd, "defaultOrganizationId").unwrap_or(&Value::Null),
    };
    let explicit = normalize_id_like(explicit_raw)?;
    if js_truthy(&explicit) {
        return Ok(explicit);
    }

    let user_info = user_info.unwrap_or(Value::Null);
    // `userInfo?.default_organization_id || userInfo?.defaultOrganizationId`
    let from_user_raw = match safe_prop(&user_info, "default_organization_id") {
        Some(v) if js_truthy(v) => v,
        _ => safe_prop(&user_info, "defaultOrganizationId").unwrap_or(&Value::Null),
    };
    let from_user = normalize_id_like(from_user_raw)?;
    if js_truthy(&from_user) {
        return Ok(from_user);
    }

    // `const orgs = userInfo?.organizations || []`
    let orgs_raw = safe_prop(&user_info, "organizations");
    let orgs: Option<&Value> = match orgs_raw {
        Some(v) if js_truthy(v) => Some(v),
        _ => None, // falsy → []
    };
    let org: Option<&Value> = match orgs {
        None => None, // [] → orgs[0] === undefined
        Some(Value::Array(items)) => {
            let found = items
                .iter()
                .find(|item| safe_prop(item, "is_personal").is_some_and(js_truthy));
            match found {
                Some(f) => Some(f),
                None => items.first(),
            }
        }
        // Uint8Array/Buffer have `.find` (inherited); elements are numbers so
        // `is_personal` never matches and `org?.id` is undefined → "".
        Some(v) if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() => {
            let _ = v;
            return Ok(Value::String(String::new()));
        }
        Some(_) => return Err("TypeError: orgs.find is not a function".into()),
    };
    // `normalizeOrganizationId(org?.id)`
    let org_id = org.and_then(|o| safe_prop(o, "id")).unwrap_or(&Value::Null);
    normalize_id_like(org_id)
}

/// Port of `mapZedModel` (`open-sse/shared/zedAuth.js:349`).
pub fn map_zed_model(model: Value) -> Result<Value, String> {
    let id_raw = safe_prop(&model, "id").unwrap_or(&Value::Null);
    let id = normalize_id_like(id_raw)?;
    // `id` is always a string here; keep UTF-16 units (lone surrogates).
    if js_values::js::string_units(&id).is_none_or(|u| u.is_empty()) {
        return Ok(Value::Null);
    }
    let id_value = id;

    let prop = |k: &str| safe_prop(&model, k);
    // `a ?? b` — nullish (null/undefined/missing) falls through.
    let coalesce = |keys: &[&str]| -> Option<&Value> {
        for k in keys {
            if let Some(v) = prop(k)
                && !is_nullish(v)
            {
                return Some(v);
            }
        }
        None
    };
    let mut name = id_value.clone();
    for k in ["display_name", "displayName"] {
        if let Some(v) = prop(k)
            && js_truthy(v)
        {
            name = v.clone();
            break;
        }
    }

    let bool_of = |k: &str| Value::Bool(prop(k).is_some_and(js_truthy));
    let undef = js_values::js::undefined();

    let mut out = Map::new();
    out.insert("id".into(), id_value);
    out.insert("name".into(), name);
    out.insert(
        "provider".into(),
        prop("provider").cloned().unwrap_or_else(|| undef.clone()),
    );
    out.insert("isLatest".into(), bool_of("is_latest"));
    out.insert(
        "contextLength".into(),
        coalesce(&["max_token_count", "maxTokenCount"])
            .cloned()
            .unwrap_or_else(|| undef.clone()),
    );
    out.insert(
        "contextLengthInMaxMode".into(),
        coalesce(&["max_token_count_in_max_mode", "maxTokenCountInMaxMode"])
            .cloned()
            .unwrap_or_else(|| undef.clone()),
    );
    out.insert(
        "maxOutputTokens".into(),
        coalesce(&["max_output_tokens", "maxOutputTokens"])
            .cloned()
            .unwrap_or_else(|| undef.clone()),
    );
    out.insert("supportsTools".into(), bool_of("supports_tools"));
    out.insert("supportsImages".into(), bool_of("supports_images"));
    out.insert("supportsThinking".into(), bool_of("supports_thinking"));
    out.insert(
        "supportsDisablingThinking".into(),
        bool_of("supports_disabling_thinking"),
    );
    out.insert("supportsFastMode".into(), bool_of("supports_fast_mode"));
    out.insert(
        "supportsServerSideCompaction".into(),
        bool_of("supports_server_side_compaction"),
    );
    out.insert(
        "supportedEffortLevels".into(),
        coalesce(&["supported_effort_levels", "supportedEffortLevels"])
            .cloned()
            .unwrap_or_else(|| json!([])),
    );
    out.insert(
        "supportsStreamingTools".into(),
        bool_of("supports_streaming_tools"),
    );
    out.insert(
        "supportsParallelToolCalls".into(),
        bool_of("supports_parallel_tool_calls"),
    );
    out.insert("isDisabled".into(), bool_of("is_disabled"));
    out.insert(
        "disabledReason".into(),
        coalesce(&["disabled_reason"])
            .cloned()
            .unwrap_or(Value::Null),
    );
    Ok(Value::Object(out))
}
