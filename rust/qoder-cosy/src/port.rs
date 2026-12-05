//! Port of `open-sse/shared/qoder/cosy.js` — Qoder COSY request signing.
//!
//! All 3 exports are ported. Nondeterminism (`crypto.randomUUID`/`Date.now`/
//! RSA PKCS#1 v1.5 padding) is injected: every export takes an optional
//! trailing `entropy` argument `{"now": <epoch ms>, "uuids": [<uuid>, ...],
//! "rsaBytes": [<u8>, ...]}` consumed in the same order the JS consumes
//! `randomUUID()`/`Date.now()`/OpenSSL padding. When absent, OS entropy is
//! used (`getrandom` + `SystemTime`), which is what the JS adapter relies on.
//!
//! Consumption order inside `buildCosyHeaders`: uuid#1 (AES key) → RSA pad
//! bytes → uuid#2 (requestId) → uuid#3 (machineId, only when `creds.machineId`
//! is falsy) → uuid#4 (X-Request-Id). `now` is read once for `Cosy-Date`.
//!
//! Wire-level divergences (documented in the behavioral spec): callable
//! `toString`/`valueOf`/`Symbol.toPrimitive` cannot cross the wire; `Date`
//! args degrade to marker shapes.

#![forbid(unsafe_code)]

use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use rsa::pkcs8::DecodePublicKey;
use rsa::rand_core::{CryptoRng, OsRng, RngCore};
use rsa::{Pkcs1v15Encrypt, RsaPublicKey};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

// ---- shared JS-semantics helpers (same conventions as sibling crates) ---------

fn is_undef(v: &Value) -> bool {
    crate::js::is_undefined(v)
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
            if crate::js::string_units(v).is_some() {
                "string"
            } else if crate::js::as_number(v).is_some() {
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
        "number" => crate::js::as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .is_some_and(|s| s != "0"),
        "string" => crate::js::string_units(v).is_some_and(|u| !u.is_empty()),
        _ => false,
    }
}

/// `obj.key` read that never throws: nullish/primitive → miss.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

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
            if let Some(units) = crate::js::string_units(v) {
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
        "number" => Ok(
            crate::js::number_to_string(crate::js::as_number(v).unwrap_or(f64::NAN))
                .encode_utf16()
                .collect(),
        ),
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            "true"
        } else {
            "false"
        }
        .encode_utf16()
        .collect()),
        "string" => Ok(crate::js::string_units(v).unwrap_or_default()),
        "bigint" => Ok(marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .unwrap_or_default()
            .encode_utf16()
            .collect()),
        _ => Ok(Vec::new()),
    }
}

fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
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
            if let Some(n) = crate::js::as_number(v) {
                return Ok(n);
            }
            if marker(v, "$date").is_some() {
                return Ok(date_ms(v).unwrap_or(f64::NAN));
            }
            if marker(v, "$bigint").is_some() {
                return Err("TypeError: Cannot convert a BigInt value to a number".into());
            }
            if let Some(units) = crate::js::string_units(v) {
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
        "number" => Ok(crate::js::as_number(v).unwrap_or(f64::NAN)),
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            1.0
        } else {
            0.0
        }),
        "string" => Ok(js_str_to_number(&String::from_utf16_lossy(
            &crate::js::string_units(v).unwrap_or_default(),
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
                    crate::js::as_number(b)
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
        crate::js::number_to_string(n)
    }
}

/// `String(v) === s` for plain or `$utf16` strings.
fn js_str_eq(v: &Value, s: &str) -> bool {
    crate::js::string_units(v).is_some_and(|u| u == s.encode_utf16().collect::<Vec<u16>>())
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
            num_desc(crate::js::as_number(v).unwrap_or(f64::NAN))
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

/// `Buffer.from(value)` bytes — mirrors lib/buffer.js `Buffer.from`.
/// Strings take the UTF-8 path here; `buildCosyHeaders`' string branch uses
/// `Buffer.from(s, "latin1")` instead (see `latin1_bytes`).
fn buffer_from(v: &Value) -> Result<Vec<u8>, String> {
    match js_typeof(v) {
        "string" => {
            let units = crate::js::string_units(v).unwrap_or_default();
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

/// `Buffer.from({length: n, 0: .., ...})` → `fromArrayLike`: non-number
/// lengths already returned earlier; here `length` is a JS number.
/// `length <= 0` or NaN → empty; huge lengths fail the real allocation
/// (`RangeError: Array buffer allocation failed`); fractional lengths
/// truncate. Elements coerce like array items.
fn array_like_bytes(o: &Map<String, Value>, len_v: &Value) -> Result<Vec<u8>, String> {
    let len = if js_typeof(len_v) == "number" {
        let n = crate::js::as_number(len_v).unwrap_or(f64::NAN);
        if n.is_nan() {
            0.0
        } else {
            n.trunc().clamp(0.0, 9_007_199_254_740_991.0)
        }
    } else {
        0.0
    };
    if len <= 0.0 {
        return Ok(Vec::new());
    }
    // Node attempts a real allocation; anything beyond a sane buffer fails.
    if len > 2_147_483_647.0 {
        return Err("RangeError: Array buffer allocation failed".into());
    }
    let mut out = Vec::with_capacity((len as usize).min(1 << 20));
    for i in 0..len as usize {
        let b = match o.get(&i.to_string()) {
            Some(v) => byte_of(v)?,
            None => 0,
        };
        out.push(b);
    }
    Ok(out)
}

/// `Buffer.from(str, "latin1")`: each UTF-16 code unit → `unit & 0xFF`.
fn latin1_bytes(v: &Value) -> Vec<u8> {
    crate::js::string_units(v)
        .unwrap_or_default()
        .iter()
        .map(|u| (*u & 0xff) as u8)
        .collect()
}

// ---- JSON.stringify ----------------------------------------------------------

/// `JSON.stringify(v)` — compact engine covering the shapes `cosy.js`
/// stringifies: the fixed `userInfo`/`payload` objects and arbitrary `creds`
/// values. Lone surrogates escape as `\uXXXX`; valid pairs emit the char.
fn js_json_stringify(v: &Value) -> Result<String, String> {
    let mut out = String::new();
    js_json_write(v, &mut out)?;
    Ok(out)
}

fn js_json_escape_into(out: &mut String, units: &[u16]) {
    out.push('"');
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        match u {
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            0x0a => out.push_str("\\n"),
            0x0d => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0x00..=0x1f => out.push_str(&format!("\\u{:04x}", u)),
            0xd800..=0xdbff => {
                // High surrogate: pair with a following low surrogate emits
                // the astral char; a lone one escapes as \uXXXX.
                if i + 1 < units.len() && (0xdc00..=0xdfff).contains(&units[i + 1]) {
                    let cp =
                        0x10000 + (((u as u32) - 0xd800) << 10) + (units[i + 1] as u32 - 0xdc00);
                    if let Some(c) = char::from_u32(cp) {
                        out.push(c);
                    }
                    i += 1;
                } else {
                    out.push_str(&format!("\\u{:04x}", u));
                }
            }
            0xdc00..=0xdfff => out.push_str(&format!("\\u{:04x}", u)),
            _ => {
                if let Some(c) = char::from_u32(u as u32) {
                    out.push(c);
                }
            }
        }
        i += 1;
    }
    out.push('"');
}

fn js_json_write(v: &Value, out: &mut String) -> Result<(), String> {
    match js_typeof(v) {
        "undefined" => Err("__undefined__".into()), // sentinel: caller decides
        "object" => {
            if v.is_null() {
                out.push_str("null");
                return Ok(());
            }
            if let Some(d) = marker(v, "$date") {
                // Date#toJSON → ISO string, or null for Invalid Date.
                return match d.as_str() {
                    Some("Invalid") | None => {
                        out.push_str("null");
                        Ok(())
                    }
                    Some(s) => js_json_write(&Value::String(s.to_string()), out),
                };
            }
            if marker(v, "$bigint").is_some() {
                return Err("TypeError: Do not know how to serialize a BigInt".into());
            }
            if let Some(b) = marker(v, "$buffer") {
                // Buffer#toJSON → {"type":"Buffer","data":[...]}.
                let bytes = marker_bytes(b);
                out.push_str("{\"type\":\"Buffer\",\"data\":[");
                for (i, byte) in bytes.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&byte.to_string());
                }
                out.push_str("]}");
                return Ok(());
            }
            if let Some(bytes) = marker(v, "$bytes") {
                // Uint8Array → {"0":b0,"1":b1,...}.
                out.push('{');
                if let Some(arr) = bytes.as_array() {
                    for (i, b) in arr.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        out.push_str(&format!("\"{}\":", i));
                        let n = crate::js::as_number(b).unwrap_or(f64::NAN);
                        if n.is_finite() {
                            out.push_str(&crate::js::number_to_string(n));
                        } else {
                            out.push_str("null");
                        }
                    }
                }
                out.push('}');
                return Ok(());
            }
            if marker(v, "$map").is_some() || marker(v, "$set").is_some() {
                out.push_str("{}");
                return Ok(());
            }
            match v {
                Value::Array(items) => {
                    out.push('[');
                    for (i, x) in items.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        match js_json_write(x, out) {
                            Ok(()) => {}
                            Err(e) if e == "__undefined__" => out.push_str("null"),
                            Err(e) => return Err(e),
                        }
                    }
                    out.push(']');
                    Ok(())
                }
                Value::Object(o) => {
                    out.push('{');
                    let mut first = true;
                    for (k, x) in o {
                        // Skip `undefined` values (and $undefined markers).
                        if is_undef(x) {
                            continue;
                        }
                        if !first {
                            out.push(',');
                        }
                        first = false;
                        js_json_escape_into(out, &k.encode_utf16().collect::<Vec<u16>>());
                        out.push(':');
                        js_json_write(x, out)?;
                    }
                    out.push('}');
                    Ok(())
                }
                _ => unreachable!("js_typeof object covers all remaining values"),
            }
        }
        "number" => {
            let n = crate::js::as_number(v).unwrap_or(f64::NAN);
            if n.is_finite() {
                out.push_str(&crate::js::number_to_string(n));
            } else {
                out.push_str("null");
            }
            Ok(())
        }
        "boolean" => {
            out.push_str(if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            });
            Ok(())
        }
        "string" => {
            js_json_escape_into(out, &crate::js::string_units(v).unwrap_or_default());
            Ok(())
        }
        "bigint" => Err("TypeError: Do not know how to serialize a BigInt".into()),
        _ => Err("__undefined__".into()),
    }
}

// ---- entropy -----------------------------------------------------------------

/// Injected-or-OS randomness, consumed in JS call order. `uuids` are taken
/// verbatim (they are already uuid strings); `rsaBytes` feeds the RSA
/// PKCS#1 v1.5 padding RNG; `now` is epoch milliseconds.
struct Entropy {
    uuids: std::collections::VecDeque<String>,
    rsa_bytes: Vec<u8>,
    now: Option<f64>,
}

impl Entropy {
    fn new(entropy: Option<&Value>) -> Self {
        let mut e = Entropy {
            uuids: std::collections::VecDeque::new(),
            rsa_bytes: Vec::new(),
            now: None,
        };
        if let Some(ent) = entropy
            && let Some(o) = ent.as_object()
        {
            if let Some(u) = o.get("uuids").and_then(|u| u.as_array()) {
                for s in u {
                    if let Some(st) = crate::js::string_units(s) {
                        e.uuids.push_back(String::from_utf16_lossy(&st));
                    }
                }
            }
            if let Some(b) = o.get("rsaBytes").and_then(|b| b.as_array()) {
                e.rsa_bytes = b
                    .iter()
                    .map(|x| {
                        crate::js::as_number(x)
                            .map(|n| {
                                if n.is_finite() {
                                    n.trunc().rem_euclid(256.0) as u8
                                } else {
                                    0
                                }
                            })
                            .unwrap_or(0)
                    })
                    .collect();
            }
            if let Some(n) = o.get("now").and_then(crate::js::as_number) {
                e.now = Some(n);
            }
        }
        e
    }

    /// `crypto.randomUUID()` (via uuid@13 v4 → node:crypto.randomUUID).
    fn uuid(&mut self) -> String {
        if let Some(u) = self.uuids.pop_front() {
            return u;
        }
        os_uuid_v4()
    }

    /// `Date.now()` epoch ms.
    fn now_ms(&mut self) -> f64 {
        self.now.unwrap_or_else(os_now_ms)
    }

    /// RSA PKCS#1 v1.5 padding RNG: injected bytes first, OS entropy past the
    /// end of the pool (the `rsa` crate resamples zero bytes itself).
    fn rsa_rng(&self) -> PoolRng {
        PoolRng {
            pool: self.rsa_bytes.clone(),
            pos: 0,
        }
    }
}

fn os_now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// RFC 4122 v4 from 16 OS-random bytes (uuid@13 `native.randomUUID`).
fn uuid_v4_from_bytes(b: &mut [u8; 16]) -> String {
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

fn os_uuid_v4() -> String {
    let mut b = [0u8; 16];
    OsRng.fill_bytes(&mut b);
    uuid_v4_from_bytes(&mut b)
}

/// `RngCore` over an injected byte pool; falls back to `OsRng` when the pool
/// is exhausted so padding generation can never stall on zeros.
struct PoolRng {
    pool: Vec<u8>,
    pos: usize,
}

impl RngCore for PoolRng {
    fn next_u32(&mut self) -> u32 {
        let mut b = [0u8; 4];
        self.fill_bytes(&mut b);
        u32::from_le_bytes(b)
    }
    fn next_u64(&mut self) -> u64 {
        let mut b = [0u8; 8];
        self.fill_bytes(&mut b);
        u64::from_le_bytes(b)
    }
    fn fill_bytes(&mut self, dst: &mut [u8]) {
        for b in dst.iter_mut() {
            if self.pos < self.pool.len() {
                *b = self.pool[self.pos];
                self.pos += 1;
            } else {
                OsRng.fill_bytes(core::slice::from_mut(b));
            }
        }
    }
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), rsa::rand_core::Error> {
        self.fill_bytes(dst);
        Ok(())
    }
}

impl CryptoRng for PoolRng {}

// ---- crypto ------------------------------------------------------------------

const QODER_IDE_VERSION: &str = "1.0.0";
const QODER_CLIENT_TYPE: &str = "5";
const QODER_DATA_POLICY: &str = "disagree";
const QODER_LOGIN_VERSION: &str = "v2";
const QODER_MACHINE_OS: &str = "x86_64_windows";
const QODER_MACHINE_TYPE: &str = "5";

// Same PEM as `QODER_RSA_PUBLIC_KEY` in `open-sse/shared/qoder/constants.js`
// (constants stay JS-side; the signer needs the key material itself).
const QODER_RSA_PUBLIC_KEY: &str = "-----BEGIN PUBLIC KEY-----\n\
MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDA8iMH5c02LilrsERw9t6Pv5Nc\n\
4k6Pz1EaDicBMpdpxKduSZu5OANqUq8er4GM95omAGIOPOh+Nx0spthYA2BqGz+l\n\
6HRkPJ7S236FZz73In/KVuLnwI8JJ2CbuJap8kvheCCZpmAWpb/cPx/3Vr/J6I17\n\
XcW+ML9FoCI6AOvOzwIDAQAB\n\
-----END PUBLIC KEY-----\n";

/// `Buffer.from(plaintext, "utf8")` for the AES path: the JS passes a
/// `JSON.stringify` result, so the input is already valid UTF-8 text.
fn aes_encrypt_cbc_base64(plaintext: &[u8], key_str: &str) -> Result<String, String> {
    let key_bytes = key_str.as_bytes();
    if key_bytes.len() != 16 {
        return Err(format!("aes key must be 16 bytes, got {}", key_bytes.len()));
    }
    // Manual PKCS#7 (Node setAutoPadding(false) + pkcs7Pad).
    let pad = 16 - (plaintext.len() % 16);
    let mut data = Vec::with_capacity(plaintext.len() + pad);
    data.extend_from_slice(plaintext);
    data.resize(plaintext.len() + pad, pad as u8);

    let cipher = Aes128::new(GenericArray::from_slice(key_bytes));
    // CBC with iv = key bytes; encrypt each block in place after XOR.
    let mut prev = key_bytes.to_vec();
    for chunk in data.as_chunks_mut::<16>().0 {
        for i in 0..16 {
            chunk[i] ^= prev[i];
        }
        cipher.encrypt_block(GenericArray::from_mut_slice(chunk));
        prev.copy_from_slice(&chunk[..]);
    }
    Ok(B64.encode(&data))
}

fn rsa_encrypt_base64(data: &[u8], mut rng: PoolRng) -> Result<String, String> {
    let key = RsaPublicKey::from_public_key_pem(QODER_RSA_PUBLIC_KEY)
        .map_err(|e| format!("cosy: RSA public key failed to parse: {e}"))?;
    let ct = key
        .encrypt(&mut rng, Pkcs1v15Encrypt, data)
        .map_err(|e| format!("cosy: RSA encrypt failed: {e}"))?;
    Ok(B64.encode(&ct))
}

fn md5_hex(bytes: &[u8]) -> String {
    let mut h = md5::Md5::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

// ---- ported exports ------------------------------------------------------------

/// Port of `generateMachineId` (`open-sse/shared/qoder/cosy.js:98`).
pub fn generate_machine_id(entropy: Option<Value>) -> Result<Value, String> {
    let mut ent = Entropy::new(entropy.as_ref());
    Ok(Value::String(ent.uuid()))
}

/// Port of `deriveMachineId` (`open-sse/shared/qoder/cosy.js:113`).
pub fn derive_machine_id(seed: Value, entropy: Option<Value>) -> Result<Value, String> {
    if !js_truthy(&seed) {
        return generate_machine_id(entropy);
    }
    // `` `qoder-machine\0${seed}` `` — ToString, then UTF-8 for createHash.
    let units = js_str_units(&seed)?;
    let seed_str = String::from_utf16_lossy(&units);
    let input = format!("qoder-machine\0{seed_str}");
    let h = sha256_hex(input.as_bytes());
    // h[0:8]-h[8:12]-"5"+h[13:16]-"a"+h[17:20]-h[20:32]
    Ok(Value::String(format!(
        "{}-{}-5{}-a{}-{}",
        &h[0..8],
        &h[8..12],
        &h[13..16],
        &h[17..20],
        &h[20..32]
    )))
}

/// `computeSigPath`: `new URL(requestUrl).pathname`, `/algo` prefix stripped;
/// any URL parse failure → "".
fn compute_sig_path(request_url: &Value) -> Result<String, String> {
    // `new URL(requestUrl)` coerces via ToString *inside* the try — a
    // ToPrimitive TypeError is caught and yields "".
    let units = match js_str_units(request_url) {
        Ok(u) => u,
        Err(_) => return Ok(String::new()),
    };
    let raw = String::from_utf16_lossy(&units);
    let Ok(u) = url::Url::parse(&raw) else {
        return Ok(String::new());
    };
    let path = u.path();
    Ok(path.strip_prefix("/algo").unwrap_or(path).to_string())
}

/// Port of `buildCosyHeaders` (`open-sse/shared/qoder/cosy.js:140`).
pub fn build_cosy_headers(
    body: Value,
    request_url: Value,
    creds: Value,
    entropy: Option<Value>,
) -> Result<Value, String> {
    let mut ent = Entropy::new(entropy.as_ref());

    // `if (!creds?.userId) throw` / `if (!creds?.authToken) throw`.
    let user_id = safe_prop(&creds, "userId");
    if !user_id.is_some_and(js_truthy) {
        return Err("cosy: user id is empty".into());
    }
    let auth_token = safe_prop(&creds, "authToken");
    if !auth_token.is_some_and(js_truthy) {
        return Err("cosy: auth token is empty".into());
    }

    // `bodyBuf`: Buffer → itself; string → latin1 bytes; else Buffer.from(body || []).
    let body_buf: Vec<u8> = if let Some(b) = marker(&body, "$buffer") {
        marker_bytes(b)
    } else if js_typeof(&body) == "string" {
        latin1_bytes(&body)
    } else {
        // `body || []`
        let empty = Value::Array(Vec::new());
        let arg = if js_truthy(&body) { &body } else { &empty };
        buffer_from(arg)?
    };

    // `encryptUserInfo({uid, security_oauth_token, name||"", aid:"", email||""})`.
    let or_empty = |key: &str| -> Value {
        match safe_prop(&creds, key) {
            Some(v) if js_truthy(v) => v.clone(),
            _ => Value::String(String::new()),
        }
    };
    let user_info = json!({
        "uid": user_id.cloned().unwrap_or(Value::Null),
        "security_oauth_token": auth_token.cloned().unwrap_or(Value::Null),
        "name": or_empty("name"),
        "aid": "",
        "email": or_empty("email"),
    });
    let plaintext = js_json_stringify(&user_info)?;

    // uuid#1 → aesKey = uuid.slice(0,16) (UTF-16 units, like JS slice).
    let uuid1 = ent.uuid();
    let units: Vec<u16> = uuid1.encode_utf16().take(16).collect();
    let aes_key = String::from_utf16_lossy(&units);
    let info_b64 = aes_encrypt_cbc_base64(plaintext.as_bytes(), &aes_key)?;
    let cosy_key_b64 = rsa_encrypt_base64(aes_key.as_bytes(), ent.rsa_rng())?;

    // `String(Math.floor(Date.now() / 1000))`.
    let timestamp = crate::js::number_to_string((ent.now_ms() / 1000.0).floor());

    // uuid#2 → requestId.
    let request_id = ent.uuid();
    let payload_json = js_json_stringify(&json!({
        "version": "v1",
        "requestId": request_id,
        "info": info_b64,
        "cosyVersion": QODER_IDE_VERSION,
        "ideVersion": "",
    }))?;
    let payload_b64 = B64.encode(payload_json.as_bytes());

    let sig_path = compute_sig_path(&request_url)?;
    // sigInput latin1 bytes: payloadB64\ncosyKey\ntimestamp\n<body latin1>\nsigPath
    // (every component is already ≤U+00FF-safe: b64/ASCII + raw body bytes +
    // percent-encoded path).
    let mut sig_input: Vec<u8> = Vec::new();
    sig_input.extend_from_slice(payload_b64.as_bytes());
    sig_input.push(b'\n');
    sig_input.extend_from_slice(cosy_key_b64.as_bytes());
    sig_input.push(b'\n');
    sig_input.extend_from_slice(timestamp.as_bytes());
    sig_input.push(b'\n');
    sig_input.extend_from_slice(&body_buf);
    sig_input.push(b'\n');
    sig_input.extend_from_slice(sig_path.as_bytes());
    let sig = md5_hex(&sig_input);

    // `creds.machineId || generateMachineId()` — raw value passthrough.
    let machine_id = match safe_prop(&creds, "machineId") {
        Some(v) if js_truthy(v) => v.clone(),
        _ => Value::String(ent.uuid()), // uuid#3
    };
    // uuid#4 → X-Request-Id.
    let x_request_id = ent.uuid();

    let body_hash = md5_hex(&body_buf);
    let body_length = crate::js::number_to_string(body_buf.len() as f64);

    let mut out = Map::new();
    out.insert(
        "Authorization".into(),
        Value::String(format!("Bearer COSY.{payload_b64}.{sig}")),
    );
    out.insert("Cosy-Key".into(), Value::String(cosy_key_b64));
    out.insert("Cosy-User".into(), user_id.cloned().unwrap_or(Value::Null));
    out.insert("Cosy-Date".into(), Value::String(timestamp));
    out.insert(
        "Cosy-Version".into(),
        Value::String(QODER_IDE_VERSION.into()),
    );
    out.insert("Cosy-Machineid".into(), machine_id.clone());
    out.insert("Cosy-Machinetoken".into(), machine_id);
    out.insert(
        "Cosy-Machinetype".into(),
        Value::String(QODER_MACHINE_TYPE.into()),
    );
    out.insert(
        "Cosy-Machineos".into(),
        Value::String(QODER_MACHINE_OS.into()),
    );
    out.insert(
        "Cosy-Clienttype".into(),
        Value::String(QODER_CLIENT_TYPE.into()),
    );
    out.insert("Cosy-Clientip".into(), Value::String("127.0.0.1".into()));
    out.insert("Cosy-Bodyhash".into(), Value::String(body_hash));
    out.insert("Cosy-Bodylength".into(), Value::String(body_length));
    out.insert("Cosy-Sigpath".into(), Value::String(sig_path));
    out.insert(
        "Cosy-Data-Policy".into(),
        Value::String(QODER_DATA_POLICY.into()),
    );
    out.insert("Cosy-Organization-Id".into(), Value::String(String::new()));
    out.insert(
        "Cosy-Organization-Tags".into(),
        Value::String(String::new()),
    );
    out.insert(
        "Login-Version".into(),
        Value::String(QODER_LOGIN_VERSION.into()),
    );
    out.insert("X-Request-Id".into(), Value::String(x_request_id));
    Ok(Value::Object(out))
}
