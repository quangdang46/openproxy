//! Cursor checksum/session utilities — real-Rust port of the pure slice
//! of 9router `open-sse/utils/cursorChecksum.js`, migrated off the
//! rust-anything JS-semantics scaffold.
//!
//! Ported exports:
//! - [`generate_hashed_64_hex`] — `generateHashed64Hex(input, salt)` →
//!   SHA-256 hex of the JS `input + salt` concatenation.
//! - [`generate_session_id`] — `generateSessionId(name)` → UUID v5
//!   (DNS namespace) of the name bytes.
//! - [`generate_cursor_checksum`] — `generateCursorChecksum(machineId,
//!   now)` → the Jyh-cipher checksum string; `now` is epoch ms injected
//!   by the caller (`Date.now()` in JS).
//!
//! `buildCursorHeaders` stays JS-side (randomUUID / timezone / process
//! env) and is not part of this crate.
//!
//! Recorded-case verification: `tests/recorded.rs` replays the
//! rust-anything `cases.jsonl` corpus (678 in-scope cases) through the
//! typed API; `tests/unit.rs` covers domain semantics.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Plain-JSON domain.** Wire-marker objects (`{"$undefined":…}`,
//!   `{"$num":…}`, `{"$utf16":…}`, `{"$bigint":…}`, `{"$bytes":…}`,
//!   `{"$buffer":…}`, `{"$date":…}`, `{"$map":…}`, `{"$set":…}`) are a
//!   rust-anything transport artifact; the typed API treats them as
//!   ordinary objects. Recorded cases containing markers are skipped
//!   and counted. Consequences: BigInt operands/`+` mixing, `undefined`
//!   inputs, lone-surrogate strings, Date/Map/Set/Uint8Array/Buffer
//!   coercions are unrepresentable — marker cases are skipped.
//! - **`generate_session_id` accepts `&Value`** because the JS `name`
//!   argument genuinely is "string | byte array | array-like object".
//!   `generate_hashed_64_hex` accepts `&Value` because JS `+` coerces
//!   arbitrary operands. `generate_cursor_checksum` takes `now_ms:
//!   f64` — the JS injection point is always `Date.now()`; non-number
//!   recorded `now` args map to `NaN` (JS `as_number` → `NaN`), which
//!   the cipher reduces to timestamp 0.
//! - **Lone surrogates** cannot appear in `&str`/`String`; outputs that
//!   would contain them are unreachable through plain JSON.
//!
//! ## Transition artifacts
//!
//! `src/{js,utf16,port}.rs` + `src/napi.rs` are the rust-anything
//! port-format scaffold, compiled only under the non-default
//! `napi-compat` feature so `index.cjs` /
//! `js/9router/open-sse/utils/cursorChecksum.js` keep working during
//! the JS→Rust transition. The scaffold is slated for deletion — see the
//! feature comment in `Cargo.toml`.

// The real API above is `unsafe`-free. The `napi-compat` transition
// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::Value;
use sha2::{Digest, Sha256};

// ---- JS-semantics helpers (plain JSON only) -----------------------------------

/// `String(v)` / template `${v}` for the plain-JSON subset. Returns
/// UTF-16 units (all representable strings are well-formed, so the
/// result always converts back losslessly).
fn js_to_string_units(v: &Value) -> Option<Vec<u16>> {
    match v {
        Value::Null => Some("null".encode_utf16().collect()),
        Value::Bool(b) => Some(
            if *b { "true" } else { "false" }
                .encode_utf16()
                .collect(),
        ),
        Value::Number(n) => Some(
            js_bridge::js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
                .encode_utf16()
                .collect(),
        ),
        Value::String(s) => Some(s.encode_utf16().collect()),
        Value::Array(items) => {
            // Array#toString = join(",") — null elements → "".
            let mut out = Vec::new();
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',' as u16);
                }
                if !x.is_null() {
                    out.extend(js_to_string_units(x)?);
                }
            }
            Some(out)
        }
        Value::Object(_) => Some("[object Object]".encode_utf16().collect()),
    }
}

/// JS `ToNumber` for the plain-JSON subset (bool/null/number/string;
/// objects → NaN except arrays which join then parse).
fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => js_str_to_number(&s.encode_utf16().collect::<Vec<_>>()),
        Value::Array(_) => {
            let units = js_to_string_units(v).unwrap_or_default();
            js_str_to_number(&units)
        }
        Value::Object(_) => f64::NAN,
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

/// JS `a + b` for the plain-JSON subset → string concat when either side
/// ToPrimitive→string (string or non-null object), numeric add otherwise.
enum Plus {
    Str(Vec<u16>),
    Num(f64),
}

/// Does `v`'s ToPrimitive yield a string? Strings pass through; every
/// non-null object/array ToPrimitive→toString→string; `null` is primitive.
fn forces_string_concat(v: &Value) -> bool {
    match v {
        Value::String(_) => true,
        Value::Array(_) | Value::Object(_) => !v.is_null(),
        _ => false,
    }
}

fn js_add(a: &Value, b: &Value) -> Plus {
    if forces_string_concat(a) || forces_string_concat(b) {
        let mut units = js_to_string_units(a).unwrap_or_default();
        units.extend(js_to_string_units(b).unwrap_or_default());
        return Plus::Str(units);
    }
    Plus::Num(js_to_number(a) + js_to_number(b))
}

/// UTF-16 units → UTF-8 bytes (all representable units are well-formed).
fn units_to_utf8(units: &[u16]) -> Vec<u8> {
    String::from_utf16_lossy(units).into_bytes()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let digest = h.finalize();
    let mut s = String::with_capacity(digest.len() * 2);
    for b in digest {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Node `util.inspect` for the numbers `+` can produce (JS ToString except
/// `-0` inspects as `-0`).
fn inspect_number(n: f64) -> String {
    if n == 0.0 && n.is_sign_negative() {
        "-0".into()
    } else {
        js_bridge::js::number_to_string(n)
    }
}

fn update_arg_error(ty: &str, inspected: &str) -> String {
    format!(
        "TypeError: The \"data\" argument must be of type string or an instance of Buffer, TypedArray, or DataView. Received type {} ({})",
        ty, inspected
    )
}

// ---- exports -------------------------------------------------------------------

/// `crypto.createHash("sha256").update(input + salt).digest("hex")`.
/// `salt` is `None` for JS `undefined` (the `salt = ""` default); `Some`
/// passes the value through JS `+` semantics.
pub fn generate_hashed_64_hex(input: &Value, salt: Option<&Value>) -> Result<String, String> {
    let empty = Value::String(String::new());
    let salt_v = salt.unwrap_or(&empty);
    match js_add(input, salt_v) {
        Plus::Str(units) => Ok(sha256_hex(&units_to_utf8(&units))),
        Plus::Num(n) => Err(update_arg_error("number", &inspect_number(n))),
    }
}

/// JS `ToUint8` for `TypedArray.set` elements: ToNumber → modulo 256,
/// NaN → 0.
fn to_uint8_element(v: &Value) -> u8 {
    let n = js_to_number(v);
    if n.is_nan() {
        return 0;
    }
    (n.trunc().rem_euclid(256.0)) as u8
}

/// `new Uint8Array(16 + valueBytes.length)` length coercion: `16 + len`
/// uses JS `+`, then ToIndex semantics.
fn typed_array_len(len_val: Option<&Value>) -> Result<usize, String> {
    let plus = match len_val {
        None => Plus::Num(f64::NAN),
        Some(v) => js_add(&Value::from(16u64), v),
    };
    let n = match plus {
        Plus::Str(units) => js_str_to_number(&units),
        Plus::Num(n) => n,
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

/// `uuidv5(name, uuidv5.DNS)` — `name` is a string (UTF-8 bytes), a byte
/// array, or an array-like object (`{length, 0..n}`); everything else
/// hits the `offset is out of bounds` RangeError.
pub fn generate_session_id(name: &Value) -> Result<String, String> {
    let name_bytes: Vec<u8> = match name {
        Value::String(s) => s.as_bytes().to_vec(),
        Value::Null => {
            return Err("TypeError: Cannot read properties of null (reading 'length')".into());
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for x in items {
                out.push(to_uint8_element(x));
            }
            out
        }
        Value::Object(o) => {
            // Array-like object: `new Uint8Array(16 + .length)` sizes the
            // buffer via JS `+` (string length concatenates!); `set()`
            // then copies ToLength(.length) elements — the rest stay 0.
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
                    Some(v) => to_uint8_element(v),
                    None => 0,
                };
            }
            out
        }
        // number / boolean primitives: `.length` → undefined →
        // Uint8Array(NaN)=0 bytes → namespace set overflows.
        _ => return Err("RangeError: offset is out of bounds".into()),
    };
    let id = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, &name_bytes);
    Ok(id.hyphenated().to_string())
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

/// `generateCursorChecksum(machineId)` with `Date.now()` injected as
/// `now_ms` (epoch milliseconds). `machine_id` is template-ToString'd —
/// pass the raw JSON value.
pub fn generate_cursor_checksum(machine_id: &Value, now_ms: f64) -> Result<String, String> {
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
    // Plain-JSON inputs always produce well-formed UTF-16; the lossy
    // fallback covers the (unreachable) lone-surrogate edge.
    Ok(String::from_utf16_lossy(&units))
}

// ---- transition-only NAPI bridge (feature `napi-compat`) --------------------

#[cfg(feature = "napi-compat")]
pub mod js;
#[cfg(feature = "napi-compat")]
mod napi;
#[cfg(feature = "napi-compat")]
pub mod port;
#[cfg(feature = "napi-compat")]
pub mod utf16;
