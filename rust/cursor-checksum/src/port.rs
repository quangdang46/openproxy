//! Port of `open-sse/utils/cursorChecksum.js` — the pure slice:
//! `generateHashed64Hex` (sha256 hex), `generateSessionId` (UUID v5 DNS),
//! `generateCursorChecksum` (Jyh cipher, `Date.now` injected as `now`).
//! `buildCursorHeaders` stays JS-side (randomUUID / timezone / process env).
//!
//! Fidelity notes:
//! - `input + salt` uses real JS `+` semantics: string-concat when either
//!   side is a string, numeric add otherwise, BigInt mixing throws.
//! - `crypto.update(str)` UTF-8-encodes with lone surrogates → U+FFFD
//!   (V8/Node behavior); non-string `+` results (number/bigint) hit Node's
//!   `ERR_INVALID_ARG_TYPE` TypeError.
//! - `>>` in the Jyh cipher is JS semantics: ToInt32 then shift-count `& 31`.
//! - `${machineId}` is template ToString — lone surrogates preserved via
//!   `$utf16` output marker.

use serde_json::Value;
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

/// `String(v)` / template `${v}` for the JSON-representable subset.
/// Returns UTF-16 units so lone surrogates survive.
fn js_to_string_units(v: &Value) -> Option<Vec<u16>> {
    match js_typeof(v) {
        "undefined" => Some("undefined".encode_utf16().collect()),
        "object" => {
            if v.is_null() {
                Some("null".encode_utf16().collect())
            } else if let Some(units) = crate::js::string_units(v) {
                Some(units)
            } else if marker(v, "$date").is_some() {
                // Date#toString embeds the host TZ name — unrepresentable;
                // callers pass token strings. Approximate with ISO.
                match marker(v, "$date").and_then(|d| d.as_str()) {
                    Some("Invalid") | None => Some("Invalid Date".encode_utf16().collect()),
                    Some(iso) => Some(iso.encode_utf16().collect()),
                }
            } else if marker(v, "$map").is_some() {
                Some("[object Map]".encode_utf16().collect())
            } else if marker(v, "$set").is_some() {
                Some("[object Set]".encode_utf16().collect())
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .map(|s| s.encode_utf16().collect())
            } else if marker(v, "$bytes").is_some() {
                // Uint8Array#toString → Array#join(",")
                let bytes = marker(v, "$bytes")
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                Some(
                    bytes
                        .iter()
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
                                .to_string()
                        })
                        .collect::<Vec<_>>()
                        .join(",")
                        .encode_utf16()
                        .collect(),
                )
            } else if marker(v, "$buffer").is_some() {
                // Buffer#toString() → UTF-8 decode (invalid → U+FFFD)
                let bytes = marker(v, "$buffer")
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                let raw: Vec<u8> = bytes
                    .iter()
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
                    .collect();
                Some(String::from_utf8_lossy(&raw).encode_utf16().collect())
            } else {
                match v {
                    Value::Array(items) => {
                        // Array#toString = join(",") — null/undefined → "".
                        let mut out = Vec::new();
                        for (i, x) in items.iter().enumerate() {
                            if i > 0 {
                                out.push(b',' as u16);
                            }
                            if !x.is_null() && !is_undef(x) {
                                out.extend(js_to_string_units(x)?);
                            }
                        }
                        Some(out)
                    }
                    Value::Object(_) => Some("[object Object]".encode_utf16().collect()),
                    _ => None,
                }
            }
        }
        "number" => Some(
            crate::js::number_to_string(crate::js::as_number(v).unwrap_or(f64::NAN))
                .encode_utf16()
                .collect(),
        ),
        "boolean" => Some(
            if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            }
            .encode_utf16()
            .collect(),
        ),
        "string" => Some(crate::js::string_units(v).unwrap_or_default()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(|s| s.encode_utf16().collect()),
        _ => None,
    }
}

/// JS `ToNumber` for the JSON-representable subset (bool/null/undefined/
/// string/number; objects → NaN except arrays which join then parse).
fn js_to_number(v: &Value) -> f64 {
    match js_typeof(v) {
        "undefined" => f64::NAN,
        "object" => {
            if v.is_null() {
                0.0
            } else if let Some(n) = crate::js::as_number(v) {
                n
            } else if let Some(units) = js_to_string_units(v) {
                js_str_to_number(&units)
            } else {
                f64::NAN
            }
        }
        "boolean" => {
            if matches!(v, Value::Bool(true)) {
                1.0
            } else {
                0.0
            }
        }
        "number" => crate::js::as_number(v).unwrap_or(f64::NAN),
        "string" => js_str_to_number(&crate::js::string_units(v).unwrap_or_default()),
        "bigint" => f64::NAN, // Number(bigint) throws in JS; `+` path throws earlier
        _ => f64::NAN,
    }
}

/// `Number(str)` / unary `+str` — trim JS whitespace, "" → 0, Infinity,
/// hex/octal/binary literals, decimal/exponent.
fn js_str_to_number(units: &[u16]) -> f64 {
    let s = String::from_utf16_lossy(units);
    let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if t.is_empty() {
        return 0.0;
    }
    let lower = t.to_ascii_lowercase();
    if lower == "infinity" || lower == "+infinity" {
        return f64::INFINITY;
    }
    if lower == "-infinity" {
        return f64::NEG_INFINITY;
    }
    let (sign, rest) = if let Some(r) = lower.strip_prefix('-') {
        (-1.0, r)
    } else if let Some(r) = lower.strip_prefix('+') {
        (1.0, r)
    } else {
        (1.0, lower.as_str())
    };
    let body = if let Some(r) = rest.strip_prefix("0x") {
        return sign
            * u64::from_str_radix(r, 16)
                .map(|n| n as f64)
                .unwrap_or(f64::NAN);
    } else if let Some(r) = rest.strip_prefix("0o") {
        return sign
            * u64::from_str_radix(r, 8)
                .map(|n| n as f64)
                .unwrap_or(f64::NAN);
    } else if let Some(r) = rest.strip_prefix("0b") {
        return sign
            * u64::from_str_radix(r, 2)
                .map(|n| n as f64)
                .unwrap_or(f64::NAN);
    } else {
        rest
    };
    // Strict decimal: [0-9]* ('.' [0-9]*)? ([eE][+-]?[0-9]+)? — trailing junk → NaN.
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let int_part = &body[..i];
    let mut frac_part = "";
    if i < bytes.len() && bytes[i] == b'.' {
        let start = i + 1;
        let mut j = start;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        frac_part = &body[start..j];
        i = j;
    }
    if int_part.is_empty() && frac_part.is_empty() {
        return f64::NAN;
    }
    let mut exp_part = "";
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let start = i + 1;
        let mut j = start;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let dstart = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j == dstart {
            return f64::NAN; // exponent marker with no digits
        }
        exp_part = &body[start..j];
        i = j;
    }
    if i != bytes.len() {
        return f64::NAN;
    }
    let mantissa = if frac_part.is_empty() {
        int_part.to_string()
    } else {
        format!("{}.{}", int_part, frac_part)
    };
    let full = if exp_part.is_empty() {
        mantissa
    } else {
        format!("{}e{}", mantissa, exp_part)
    };
    full.parse::<f64>().map(|n| sign * n).unwrap_or(f64::NAN)
}

/// JS `a + b` for the JSON-representable subset → a tagged result:
/// `Ok(Plus::Str(units))` | `Ok(Plus::Num(f64))` | `Ok(Plus::Big)` |
/// `Err(msg)` for the BigInt-mix TypeError.
enum Plus {
    Str(Vec<u16>),
    Num(f64),
    Big(String),
}

/// Does `v`'s ToPrimitive yield a string? Primitives pass through; every
/// object/array in the JSON subset ToPrimitive→toString→string (valueOf
/// returns the object, toString produces the string). `null` is primitive.
fn forces_string_concat(v: &Value) -> bool {
    match js_typeof(v) {
        "string" => true,
        "object" => !v.is_null(),
        _ => false,
    }
}

fn js_add(a: &Value, b: &Value) -> Result<Plus, String> {
    if forces_string_concat(a) || forces_string_concat(b) {
        let mut units = js_to_string_units(a).unwrap_or_default();
        units.extend(js_to_string_units(b).unwrap_or_default());
        return Ok(Plus::Str(units));
    }
    let ta = js_typeof(a);
    let tb = js_typeof(b);
    if ta == "bigint" || tb == "bigint" {
        if ta == "bigint" && tb == "bigint" {
            let sa = marker(a, "$bigint").and_then(|b| b.as_str()).unwrap_or("0");
            let sb = marker(b, "$bigint").and_then(|b| b.as_str()).unwrap_or("0");
            return Ok(Plus::Big(add_bigint_strings(sa, sb)));
        }
        return Err(
            "TypeError: Cannot mix BigInt and other types, use explicit conversions".into(),
        );
    }
    Ok(Plus::Num(js_to_number(a) + js_to_number(b)))
}

/// UTF-16 units → UTF-8 bytes; lone surrogates → U+FFFD (V8 utf8 encoding).
fn units_to_utf8(units: &[u16]) -> Vec<u8> {
    let s = String::from_utf16_lossy(units);
    s.into_bytes()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex_lower(&h.finalize())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

/// Node `crypto.update(v)` accepts string/Buffer/TypedArray/DataView only.
/// Node `util.inspect` for the numbers `+` can produce (JS ToString except
/// `-0` inspects as `-0`).
fn inspect_number(n: f64) -> String {
    if n == 0.0 && n.is_sign_negative() {
        "-0".into()
    } else {
        crate::js::number_to_string(n)
    }
}

fn update_arg_error(ty: &str, inspected: &str) -> String {
    format!(
        "TypeError: The \"data\" argument must be of type string or an instance of Buffer, TypedArray, or DataView. Received type {} ({})",
        ty, inspected
    )
}

/// Decimal-string signed addition for `$bigint` operands (schoolbook).
fn add_bigint_strings(a: &str, b: &str) -> String {
    fn parts(s: &str) -> (bool, Vec<u8>) {
        // returns (negative, little-endian digit bytes)
        let neg = s.starts_with('-');
        let digits: String = s
            .trim_start_matches('-')
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect();
        let d = if digits.is_empty() {
            vec![0u8]
        } else {
            digits.bytes().rev().map(|c| c - b'0').collect()
        };
        (neg, d)
    }
    fn cmp_mag(x: &[u8], y: &[u8]) -> std::cmp::Ordering {
        // strip leading zeros (which are trailing in LE)
        let xn = x.iter().rposition(|&d| d != 0).map(|i| i + 1).unwrap_or(1);
        let yn = y.iter().rposition(|&d| d != 0).map(|i| i + 1).unwrap_or(1);
        xn.cmp(&yn).then_with(|| {
            for i in (0..xn.max(yn)).rev() {
                let a = if i < xn { x[i] } else { 0 };
                let b = if i < yn { y[i] } else { 0 };
                if a != b {
                    return a.cmp(&b);
                }
            }
            std::cmp::Ordering::Equal
        })
    }
    fn add_mag(x: &[u8], y: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(x.len().max(y.len()) + 1);
        let mut carry = 0u8;
        for i in 0..x.len().max(y.len()) {
            let a = if i < x.len() { x[i] } else { 0 };
            let b = if i < y.len() { y[i] } else { 0 };
            let s = a + b + carry;
            out.push(s % 10);
            carry = s / 10;
        }
        if carry > 0 {
            out.push(carry);
        }
        out
    }
    fn sub_mag(x: &[u8], y: &[u8]) -> Vec<u8> {
        // requires x >= y
        let mut out = Vec::with_capacity(x.len());
        let mut borrow = 0i8;
        for i in 0..x.len() {
            let a = x[i] as i8;
            let b = if i < y.len() { y[i] as i8 } else { 0 };
            let mut d = a - b - borrow;
            if d < 0 {
                d += 10;
                borrow = 1;
            } else {
                borrow = 0;
            }
            out.push(d as u8);
        }
        out
    }
    fn to_string_le(d: &[u8], neg: bool) -> String {
        let mut s: String = d.iter().rev().map(|d| (b'0' + d) as char).collect();
        while s.len() > 1 && s.starts_with('0') {
            s.remove(0);
        }
        if s == "0" {
            return "0".into();
        }
        if neg { format!("-{}", s) } else { s }
    }
    let (na, da) = parts(a);
    let (nb, db) = parts(b);
    if na == nb {
        to_string_le(&add_mag(&da, &db), na)
    } else {
        match cmp_mag(&da, &db) {
            std::cmp::Ordering::Greater => to_string_le(&sub_mag(&da, &db), na),
            std::cmp::Ordering::Less => to_string_le(&sub_mag(&db, &da), nb),
            std::cmp::Ordering::Equal => "0".into(),
        }
    }
}

/// `crypto.createHash("sha256").update(input + salt).digest("hex")`
pub fn generate_hashed_64_hex(input: &Value, salt: &Value) -> Result<Value, String> {
    // `salt = ""` default applies only for `undefined`.
    let salt_v = if is_undef(salt) {
        Value::String(String::new())
    } else {
        salt.clone()
    };
    match js_add(input, &salt_v)? {
        Plus::Str(units) => Ok(Value::String(sha256_hex(&units_to_utf8(&units)))),
        Plus::Num(n) => Err(update_arg_error("number", &inspect_number(n))),
        Plus::Big(d) => Err(update_arg_error("bigint", &format!("{}n", d))),
    }
}

/// JS `ToUint8` for `TypedArray.set` elements: ToNumber → modulo 256,
/// NaN → 0. BigInt elements throw `TypeError: Cannot convert a BigInt
/// value to a number`.
fn to_uint8_element(v: &Value) -> Result<u8, String> {
    if js_typeof(v) == "bigint" {
        return Err("TypeError: Cannot convert a BigInt value to a number".into());
    }
    let n = js_to_number(v);
    if n.is_nan() {
        return Ok(0);
    }
    Ok((n.trunc().rem_euclid(256.0)) as u8)
}

/// `new Uint8Array(16 + valueBytes.length)` length coercion: `16 + len`
/// uses JS `+` (string length → concat!), then ToIndex semantics.
fn typed_array_len(len_val: Option<&Value>) -> Result<usize, String> {
    // `16 + valueBytes.length` — length may be string/number/undefined.
    let plus = match len_val {
        None => Plus::Num(f64::NAN),
        Some(v) => js_add(&Value::from(16u64), v)?,
    };
    let n = match plus {
        Plus::Str(units) => js_str_to_number(&units),
        Plus::Num(n) => n,
        Plus::Big(_) => return Err("RangeError: offset is out of bounds".into()),
    };
    // ToIndex: NaN → 0, truncate, range-check.
    if n.is_nan() {
        return Ok(0);
    }
    if n < 0.0 || n > 9007199254740991.0 {
        return Err("RangeError: Invalid typed array length".into());
    }
    Ok(n.trunc() as usize)
}

/// JS `ToLength`: ToIntegerOrInfinity clamped to [0, 2^53-1]; NaN/negative → 0.
fn to_length_js(v: Option<&Value>) -> usize {
    let n = match v {
        None => f64::NAN,
        Some(v) => js_to_number(v),
    };
    if n.is_nan() || n <= 0.0 {
        return 0;
    }
    n.trunc().min(9007199254740991.0) as usize
}

/// `uuidv5(name, uuidv5.DNS)` — uuid@13 `v35`: `name` is used as raw
/// `valueBytes` unless it's a string (then `stringToBytes` = UTF-8 with
/// `URIError` on lone surrogates). Arrays and `{length, 0..n}` array-likes
/// supply bytes via `ToUint8`; everything else hits the
/// `offset is out of bounds` RangeError.
pub fn generate_session_id(name: &Value) -> Result<Value, String> {
    let name_bytes: Vec<u8> = match js_typeof(name) {
        "string" => {
            let units = crate::js::string_units(name).unwrap_or_default();
            // encodeURIComponent throws URIError on any lone surrogate.
            match String::from_utf16(&units) {
                Ok(s) => s.into_bytes(),
                Err(_) => {
                    // Paired surrogates are fine; find if any *lone* one.
                    let mut i = 0;
                    let lone = loop {
                        if i >= units.len() {
                            break false;
                        }
                        let u = units[i];
                        if (0xD800..0xDC00).contains(&u) {
                            if i + 1 < units.len() && (0xDC00..0xE000).contains(&units[i + 1]) {
                                i += 2;
                                continue;
                            }
                            break true;
                        }
                        if (0xDC00..0xE000).contains(&u) {
                            break true;
                        }
                        i += 1;
                    };
                    if lone {
                        return Err("URIError: URI malformed".into());
                    }
                    // from_utf16 failed only via lone surrogate — unreachable.
                    String::from_utf16_lossy(&units).into_bytes()
                }
            }
        }
        "object" => {
            if name.is_null() {
                return Err("TypeError: Cannot read properties of null (reading 'length')".into());
            }
            if let Some(b) = marker(name, "$bytes").or_else(|| marker(name, "$buffer")) {
                b.as_array()
                    .map(|a| {
                        a.iter()
                            .map(|x| {
                                crate::js::as_number(x)
                                    .map(|n| {
                                        if n.is_nan() {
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
            } else if let Value::Array(items) = name {
                let mut out = Vec::with_capacity(items.len());
                for x in items {
                    out.push(to_uint8_element(x)?);
                }
                out
            } else {
                // Array-like object: `new Uint8Array(16 + .length)` sizes the
                // buffer via JS `+` (string length concatenates!); `set()`
                // then copies ToLength(.length) elements — the rest stay 0.
                let o = name
                    .as_object()
                    .ok_or("RangeError: offset is out of bounds")?;
                let len_val = o.get("length");
                let buffer_len = typed_array_len(len_val)?;
                if buffer_len < 16 {
                    return Err("RangeError: offset is out of bounds".into());
                }
                let region = buffer_len - 16;
                let copy_len = to_length_js(len_val);
                if copy_len > region {
                    return Err("RangeError: offset is out of bounds".into());
                }
                let mut out = vec![0u8; region];
                for (i, slot) in out.iter_mut().enumerate().take(copy_len) {
                    *slot = match o.get(&i.to_string()) {
                        Some(v) => to_uint8_element(v)?,
                        None => 0,
                    };
                }
                out
            }
        }
        "undefined" => {
            return Err("TypeError: Cannot read properties of undefined (reading 'length')".into());
        }
        // number / boolean / bigint primitives: `.length` → undefined →
        // Uint8Array(NaN)=0 bytes → namespace set overflows.
        _ => return Err("RangeError: offset is out of bounds".into()),
    };
    let id = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, &name_bytes);
    Ok(Value::String(id.hyphenated().to_string()))
}

/// JS `ToInt32` for the `>>` operator.
fn to_int32_js(x: f64) -> i32 {
    if !x.is_finite() {
        return 0;
    }
    let t = x.trunc();
    let m = t.rem_euclid(4294967296.0);
    if m >= 2147483648.0 {
        (m - 4294967296.0) as i32
    } else {
        m as i32
    }
}

/// `generateCursorChecksum(machineId)` with `Date.now()` injected as `now`.
pub fn generate_cursor_checksum(machine_id: &Value, now: &Value) -> Result<Value, String> {
    let now_ms = crate::js::as_number(now).unwrap_or(f64::NAN);
    // Math.floor(Date.now() / 1e6)
    let timestamp = (now_ms / 1_000_000.0).floor();
    let t32 = to_int32_js(timestamp);
    // `x >> n` in JS masks the shift count to 5 bits.
    let shifts = [40usize, 32, 24, 16, 8, 0];
    let mut byte_array: Vec<u8> = shifts
        .iter()
        .map(|&s| ((t32 >> (s & 31)) & 0xFF) as u8)
        .collect();

    // Jyh cipher obfuscation.
    let mut t: u16 = 165;
    for (i, b) in byte_array.iter_mut().enumerate() {
        *b = ((*b as u16 ^ t).wrapping_add((i % 256) as u16) & 0xFF) as u8;
        t = *b as u16;
    }

    // URL-safe base64 encode (without padding) — custom alphabet loop.
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut encoded = String::new();
    let len = byte_array.len();
    let mut i = 0;
    while i < len {
        let a = byte_array[i] as usize;
        let b = if i + 1 < len {
            byte_array[i + 1] as usize
        } else {
            0
        };
        let c = if i + 2 < len {
            byte_array[i + 2] as usize
        } else {
            0
        };
        encoded.push(ALPHABET[a >> 2] as char);
        encoded.push(ALPHABET[((a & 3) << 4) | (b >> 4)] as char);
        if i + 1 < len {
            encoded.push(ALPHABET[((b & 15) << 2) | (c >> 6)] as char);
        }
        if i + 2 < len {
            encoded.push(ALPHABET[c & 63] as char);
        }
        i += 3;
    }

    // `${encoded}${machineId}` — template ToString on machineId.
    let mut units: Vec<u16> = encoded.encode_utf16().collect();
    units.extend(js_to_string_units(machine_id).unwrap_or_default());
    Ok(crate::js::utf16_string(&units))
}
