#![forbid(unsafe_code)]

//! AWS EventStream binary framing — CRC32 and single-frame encoding.
//!
//! Real-Rust port of the codec half of 9router
//! `open-sse/utils/awsEventStream.js` (`crc32` + `encodeEventFrame`),
//!
//! Frame layout:
//! `[totalLength u32][headersLength u32][preludeCrc u32][headers][payload][messageCrc u32]`
//!
//! (`parse_event_frame`, `src/port.rs`) — the `instanceof
//! Uint8Array` guard is expressible there because `Uint8Array` crosses
//! as the `{"$bytes": …}` marker. It has no typed-API equivalent yet.
//!
//!
//! Documented divergences from the JS original (`INTENTIONAL_CHANGE`
//! candidates — see docs/migration/real-crate-migration.md):
//! - **`crc32` takes `&[u8]`.** JS iterates any iterable applying
//!   `ToInt32` per element (strings yield chars → `NaN` → 0, nested
//!   arrays join, Maps/Sets iterate). Only byte slices are
//!   representable; corpus cases with non-array/non-`$bytes` receivers
//!   or non-numeric elements are skipped.
//! - **`encode_event_frame` takes plain `serde_json::Value`.** JS
//!   `Object.entries`/`String()`/`JSON.stringify` semantics are
//!   reproduced for plain JSON (integer-like keys sort first, `String()`
//!   coercion, V8-exact number formatting via `js-bridge`). Wire-marker
//!   objects other than `{"$undefined":true}` — which the typed API
//!   honors as JS `undefined` — are treated as ordinary objects
//!   (`$num`/`$utf16`/`$bytes`/`$map`/`$set` cannot appear in a plain
//!   `Value`; the corpus contains none in argument position).
//! - **Header values are `String()`-coerced**, not restricted to
//!   strings — matching the JS original (type-7 string headers).
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/open-sse/utils/awsEventStream.js` keep working during
//! the JS→Rust transition. They are slated for deletion — see the
//! feature comment in `Cargo.toml`.

// The real API above is `unsafe`-free at the library level. The
// the scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

use js_values::js::{is_undefined, number_to_string};
use serde_json::{Map, Value};
use std::sync::LazyLock;

static CRC32_TABLE: LazyLock<[u32; 256]> = LazyLock::new(|| {
    let mut t = [0u32; 256];
    for (i, slot) in t.iter_mut().enumerate() {
        let mut v = i as u32;
        for _ in 0..8 {
            v = (v >> 1) ^ if v & 1 != 0 { 0xedb8_8320 } else { 0 };
        }
        *slot = v;
    }
    t
});

fn crc32_bytes(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc = CRC32_TABLE[((crc ^ b as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

/// CRC-32 (IEEE, reflected — the same polynomial Node's `zlib.crc32`
/// and the AWS EventStream prelude/message CRCs use) over raw bytes.
///
/// Port of `crc32` (`open-sse/utils/awsEventStream.js:23`) restricted
/// to the byte-slice domain — see the module docs for the JS
/// iterable/`ToInt32` divergence.
pub fn crc32(bytes: &[u8]) -> u32 {
    crc32_bytes(bytes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeError {
    /// `headers` was `null` (or `undefined` reaching `Object.entries`,
    /// which the typed `Option` maps to the `{}` default instead).
    NullHeaders,
}

impl std::fmt::Display for EncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NullHeaders => f.write_str("Cannot convert undefined or null to object"),
        }
    }
}

impl std::error::Error for EncodeError {}

/// `Object.entries(obj)` key order: canonical array-index keys
/// ascending, then remaining string keys in insertion order.
fn entries_ordered(map: &Map<String, Value>) -> Vec<(String, Value)> {
    let mut index_keys: Vec<(u64, String, Value)> = Vec::new();
    let mut rest: Vec<(String, Value)> = Vec::new();
    for (k, v) in map {
        // JS array index: canonical numeric string, 0 <= i < 2^32-1
        if !k.is_empty()
            && k.len() <= 10
            && k.chars().all(|c| c.is_ascii_digit())
            && (k == "0" || !k.starts_with('0'))
            && k.parse::<u64>().is_ok_and(|n| n < 4_294_967_295)
        {
            let n = k.parse::<u64>().unwrap_or(0);
            index_keys.push((n, k.clone(), v.clone()));
            continue;
        }
        rest.push((k.clone(), v.clone()));
    }
    index_keys.sort_by_key(|(n, _, _)| *n);
    index_keys
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(rest)
        .collect()
}

/// JS `String(v)` for plain JSON values (`{"$undefined":true}` →
/// `"undefined"`; other marker objects → `"[object Object]"` — the
/// documented divergence).
fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if is_undefined(x) || x.is_null() {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => {
            if is_undefined(v) {
                "undefined".to_string()
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

/// JS `JSON.stringify` for a plain JSON value — V8-exact number
/// formatting via `js-bridge`; `{"$undefined":true}` members are
/// dropped (objects) or emitted as `null` (arrays), matching JS
/// `undefined` semantics.
fn js_json_stringify(v: &Value) -> String {
    let mut out = String::new();
    write_json(v, &mut out);
    out
}

fn write_json(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::String(s) => out.push_str(&serde_json::to_string(s).unwrap_or_default()),
        Value::Number(n) => {
            // serde_json `Value` cannot hold NaN/±Infinity.
            out.push_str(&number_to_string(n.as_f64().unwrap_or(0.0)));
        }
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if is_undefined(item) {
                    out.push_str("null");
                } else {
                    write_json(item, out);
                }
            }
            out.push(']');
        }
        Value::Object(o) => {
            if is_undefined(v) {
                // JSON.stringify(undefined) → undefined; only reachable
                // for a top-level marker, which callers filter first.
                out.push_str("null");
                return;
            }
            out.push('{');
            let mut first = true;
            for (k, val) in entries_ordered(o) {
                if is_undefined(&val) {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                out.push_str(&serde_json::to_string(&k).unwrap_or_default());
                out.push(':');
                write_json(&val, out);
            }
            out.push('}');
        }
    }
}

/// `encodeEventFrame(headers, payload)` → the frame bytes.
///
/// Port of `encodeEventFrame` (`open-sse/utils/awsEventStream.js:147`)
/// restricted to the JSON domain:
///
/// - `headers`: `None` or `{"$undefined":true}` models the JS `= {}`
///   default parameter (applies only to `undefined`); `Some(Value::Null)`
///   reproduces the `Object.entries(null)` TypeError as
///   [`EncodeError::NullHeaders`]. Objects go through `Object.entries`
///   ordering; strings index UTF-16 code units; arrays index elements;
///   numbers/booleans have no enumerable own properties → no headers.
/// - `payload`: `None`, `Some(Value::Null)` or `{"$undefined":true}` →
///   empty payload; anything else → `JSON.stringify` → UTF-8.
///
/// Header entries are written as `[nameLen u8][name utf8][type=7]
/// [valueLen u16 BE][value utf8]` with `String(value)` coercion.
pub fn encode_event_frame(
    headers: Option<&Value>,
    payload: Option<&Value>,
) -> Result<Vec<u8>, EncodeError> {
    let empty_headers = Value::Object(Map::new());
    let headers = match headers {
        // `headers = {}` default parameter: only `undefined` triggers it.
        None => &empty_headers,
        Some(v) if is_undefined(v) => &empty_headers,
        Some(v) => v,
    };
    if headers.is_null() {
        return Err(EncodeError::NullHeaders);
    }

    // Object.entries semantics per input kind.
    let entries: Vec<(String, Value)> = match headers {
        Value::Object(o) => entries_ordered(o),
        // Object.entries on a string indexes UTF-16 code UNITS.
        Value::String(s) => s
            .encode_utf16()
            .enumerate()
            .map(|(i, u)| (i.to_string(), Value::String(String::from_utf16_lossy(&[u]))))
            .collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        // number/bool → no enumerable own props → []
        _ => Vec::new(),
    };

    // Build header chunks: [nameLen u8][name utf8][type=7][valueLen u16][value utf8]
    let mut header_bytes = Vec::new();
    for (name, value) in &entries {
        let name_bytes = name.as_bytes();
        let value_str = js_to_string(value);
        let value_bytes = value_str.as_bytes();
        header_bytes.push((name_bytes.len() & 0xff) as u8);
        header_bytes.extend_from_slice(name_bytes);
        header_bytes.push(7); // string type
        let vlen = (value_bytes.len() & 0xffff) as u16;
        header_bytes.extend_from_slice(&vlen.to_be_bytes());
        header_bytes.extend_from_slice(value_bytes);
    }
    let headers_length = header_bytes.len() as u32;

    // payload: default null; undefined/null → empty.
    let payload_bytes: Vec<u8> = match payload {
        None => Vec::new(),
        Some(v) if v.is_null() || is_undefined(v) => Vec::new(),
        Some(v) => js_json_stringify(v).into_bytes(),
    };

    let total_length = 16u32 + headers_length + payload_bytes.len() as u32;
    let mut frame = vec![0u8; total_length as usize];
    frame[0..4].copy_from_slice(&total_length.to_be_bytes());
    frame[4..8].copy_from_slice(&headers_length.to_be_bytes());
    let prelude_crc = crc32_bytes(&frame[0..8]);
    frame[8..12].copy_from_slice(&prelude_crc.to_be_bytes());
    let mut offset = 12usize;
    frame[offset..offset + header_bytes.len()].copy_from_slice(&header_bytes);
    offset += header_bytes.len();
    frame[offset..offset + payload_bytes.len()].copy_from_slice(&payload_bytes);
    let msg_crc = crc32_bytes(&frame[..total_length as usize - 4]);
    frame[total_length as usize - 4..].copy_from_slice(&msg_crc.to_be_bytes());

    Ok(frame)
}

// The Rust port of `open-sse/utils/awsEventStream.js` (codec half).
//
// `crc32` + `encodeEventFrame` + `parseEventFrame`.
//
// `Uint8Array` (marker revival applied to the wire decoder).

fn crc32_bytes_value(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc = CRC32_TABLE[((crc ^ b as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

/// Marker unwrap: `{"$bytes": [u8…]}` → bytes (Uint8Array across the
/// wire). `{"$buffer": …}` is accepted too — `Buffer` is a `Uint8Array`
/// subclass, so `instanceof Uint8Array` is true for it in JS.
fn as_bytes(v: &Value) -> Option<Vec<u8>> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    let arr = o.get("$bytes").or_else(|| o.get("$buffer"))?.as_array()?;
    arr.iter()
        .map(|n| n.as_u64().and_then(|u| u8::try_from(u).ok()))
        .collect()
}

/// JS `Number(str)` — needed for `crc ^ byte` ToInt32 coercion of strings.
fn js_str_to_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    let (sign, rest) = match t.strip_prefix('-') {
        Some(r) => (-1.0f64, r),
        None => (1.0, t.strip_prefix('+').unwrap_or(t)),
    };
    if (rest.starts_with("0x") || rest.starts_with("0X")) && !t.starts_with(['-', '+']) {
        let h = &rest[2..];
        if !h.is_empty() && h.chars().all(|c| c.is_ascii_hexdigit()) {
            return u128::from_str_radix(h, 16)
                .map(|v| v as f64)
                .unwrap_or(f64::INFINITY);
        }
        return f64::NAN;
    }
    if rest == "Infinity" {
        return sign * f64::INFINITY;
    }
    // Full JS whitespace set is approximated by trim() plus common extras.
    sign * rest.parse::<f64>().unwrap_or_else(|_| {
        // try again after trimming not-wired whitespace chars Rust misses
        let t2 = s.trim_matches(|c: char| {
            matches!(
                c,
                '\u{a0}' | '\u{1680}' | '\u{2000}'
                    ..='\u{200a}'
                        | '\u{2028}'
                        | '\u{2029}'
                        | '\u{202f}'
                        | '\u{205f}'
                        | '\u{3000}'
                        | '\u{feff}'
            )
        });
        t2.parse::<f64>().unwrap_or(f64::NAN)
    })
}

/// JS `ToNumber` for one iterable byte element.
fn to_number(v: &Value) -> f64 {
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
        Value::String(s) => js_str_to_number(s),
        Value::Array(items) => {
            // Array→String→join(",") then ToNumber
            let joined = items
                .iter()
                .map(|x| match x {
                    Value::Null => String::new(),
                    Value::Bool(b) => b.to_string(),
                    Value::Number(n) => {
                        js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
                    }
                    Value::String(s) => s.clone(),
                    _ => String::new(),
                })
                .collect::<Vec<_>>()
                .join(",");
            js_str_to_number(&joined)
        }
        Value::Object(o) => {
            if let Some(n) = js_values::js::as_number(v) {
                n
            } else if let Some(units) = js_values::js::string_units(v) {
                js_str_to_number(&String::from_utf16_lossy(&units))
            } else if o.contains_key("$bytes") {
                // Uint8Array → "1,2,3" join
                let joined = as_bytes(v)
                    .unwrap_or_default()
                    .iter()
                    .map(|b| b.to_string())
                    .collect::<Vec<_>>()
                    .join(",");
                js_str_to_number(&joined)
            } else {
                f64::NAN
            }
        }
    }
}

/// `for (const byte of bytes)` element stream, or the V8 TypeError.
fn iter_bytes(v: &Value) -> Result<Vec<Value>, String> {
    match v {
        Value::String(s) => {
            // for-of yields code points; each ToInt32(char) via ToNumber
            Ok(s.chars().map(|c| Value::String(c.to_string())).collect())
        }
        Value::Array(items) => Ok(items.clone()),
        Value::Object(o) => {
            if let Some(b) = as_bytes(v) {
                return Ok(b.into_iter().map(Value::from).collect());
            }
            if let Some(units) = js_values::js::string_units(v) {
                let s = String::from_utf16_lossy(&units);
                return Ok(s.chars().map(|c| Value::String(c.to_string())).collect());
            }
            if o.contains_key("$map") {
                // Map yields [k,v] pairs → ToInt32([k,v]) → NaN→0 unless "k,v" numeric
                let pairs = o
                    .get("$map")
                    .and_then(|m| m.as_array())
                    .cloned()
                    .unwrap_or_default();
                return Ok(pairs
                    .into_iter()
                    .map(|p| match p {
                        Value::Array(kv) => Value::Array(kv),
                        other => other,
                    })
                    .collect());
            }
            if o.contains_key("$set") {
                return Ok(o
                    .get("$set")
                    .and_then(|s| s.as_array())
                    .cloned()
                    .unwrap_or_default());
            }
            if js_values::js::as_number(v).is_some() {
                return Err("TypeError: bytes is not iterable".to_string());
            }
            Err("TypeError: bytes is not iterable".to_string())
        }
        _ => Err("TypeError: bytes is not iterable".to_string()),
    }
}

/// JS `ToInt32(ToNumber(v))` as u32 bit pattern.
fn to_int32(v: &Value) -> u32 {
    let n = to_number(v);
    if !n.is_finite() {
        return 0;
    }
    // truncate toward zero, mod 2^32
    let t = n.trunc();
    let m = t.rem_euclid(4294967296.0);
    if m >= 2147483648.0 {
        (m - 4294967296.0) as i32 as u32
    } else {
        m as i32 as u32
    }
}

/// Port of `crc32` (`open-sse/utils/awsEventStream.js:23`).
pub fn crc32_value(bytes: Value) -> Result<Value, String> {
    let items = iter_bytes(&bytes)?;
    let mut crc = 0xffff_ffffu32;
    for item in &items {
        let b = to_int32(item);
        crc = CRC32_TABLE[((crc ^ b) & 0xff) as usize] ^ (crc >> 8);
    }
    Ok(Value::from(crc ^ 0xffff_ffff))
}

/// JS `String(v)` coercion for header values.
fn js_to_string_value(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if is_undef(x) || matches!(x, Value::Null) {
                    String::new()
                } else {
                    js_to_string_value(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => {
            if let Some(n) = js_values::js::as_number(v) {
                js_values::js::number_to_string(n)
            } else if let Some(units) = js_values::js::string_units(v) {
                String::from_utf16_lossy(&units).to_string()
            } else if let Some(b) = as_bytes(v) {
                b.iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            } else if let Some(m) = v.as_object().and_then(|o| o.get("$map")) {
                let _ = m;
                "[object Map]".to_string()
            } else if v.as_object().is_some_and(|o| o.contains_key("$set")) {
                "[object Set]".to_string()
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

/// `Object.entries(obj)` key order: canonical array-index keys ascending,
/// then remaining string keys in insertion order.
fn entries_ordered_value(map: &serde_json::Map<String, Value>) -> Vec<(String, Value)> {
    let mut index_keys: Vec<(u64, String, Value)> = Vec::new();
    let mut rest: Vec<(String, Value)> = Vec::new();
    for (k, v) in map {
        // JS array index: canonical numeric string, 0 <= i < 2^32-1
        if !k.is_empty()
            && k.len() <= 10
            && k.chars().all(|c| c.is_ascii_digit())
            && (k == "0" || !k.starts_with('0'))
            && k.parse::<u64>().is_ok_and(|n| n < 4_294_967_295)
        {
            let n = k.parse::<u64>().unwrap_or(0);
            index_keys.push((n, k.clone(), v.clone()));
            continue;
        }
        rest.push((k.clone(), v.clone()));
    }
    index_keys.sort_by_key(|(n, _, _)| *n);
    index_keys
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(rest)
        .collect()
}

/// JS `JSON.stringify` for a wire value (markers included).
fn js_json_stringify_value(v: &Value) -> Option<String> {
    let mut out = String::new();
    write_json_value(v, &mut out);
    Some(out)
}

fn write_json_value(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::String(s) => out.push_str(&serde_json::to_string(s).unwrap_or_default()),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_finite() {
                out.push_str(&js_values::js::number_to_string(f));
            } else {
                out.push_str("null");
            }
        }
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if is_undef(item) {
                    out.push_str("null");
                } else {
                    write_json_value(item, out);
                }
            }
            out.push(']');
        }
        Value::Object(o) => {
            // Uint8Array payload → {"0":b0,"1":b1,...}
            if let Some(b) = as_bytes(v) {
                out.push('{');
                for (i, byte) in b.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&format!("\"{i}\":{byte}"));
                }
                out.push('}');
                return;
            }
            if o.len() == 1 {
                if let Some(n) = js_values::js::as_number(v) {
                    if n.is_finite() {
                        out.push_str(&js_values::js::number_to_string(n));
                    } else {
                        out.push_str("null");
                    }
                    return;
                }
                if let Some(s) = js_values::js::string_units(v) {
                    out.push_str(
                        &serde_json::to_string(&String::from_utf16_lossy(&s)).unwrap_or_default(),
                    );
                    return;
                }
                if is_undef(v) {
                    // top-level undefined → JSON.stringify returns undefined;
                    // handled by caller, unreachable here for object members
                    out.push_str("null");
                    return;
                }
            }
            out.push('{');
            let mut first = true;
            for (k, val) in o {
                if is_undef(val) {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                write_json_value(val, out);
            }
            out.push('}');
        }
    }
}

/// Port of `encodeEventFrame` (`open-sse/utils/awsEventStream.js:147`).
pub fn encode_event_frame_value(headers: Value, payload: Value) -> Result<Value, String> {
    // headers default {} applies only to undefined; null throws in Object.entries.
    let headers = if is_undef(&headers) {
        Value::Object(serde_json::Map::new())
    } else {
        headers
    };
    if matches!(headers, Value::Null) {
        return Err("TypeError: Cannot convert undefined or null to object".to_string());
    }

    // Object.entries semantics per input kind.
    let entries: Vec<(String, Value)> = match &headers {
        Value::Object(o) => {
            if let Some(b) = as_bytes(&headers) {
                // Uint8Array → indexed entries with byte values
                b.iter()
                    .enumerate()
                    .map(|(i, byte)| (i.to_string(), Value::from(*byte)))
                    .collect()
            } else {
                entries_ordered_value(o)
            }
        }
        // Object.entries on a string indexes UTF-16 code UNITS.
        Value::String(s) => s
            .encode_utf16()
            .enumerate()
            .map(|(i, u)| (i.to_string(), Value::String(String::from_utf16_lossy(&[u]))))
            .collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        // number/bool → no enumerable own props → []
        _ => Vec::new(),
    };

    // Build header chunks: [nameLen u8][name utf8][type=7][valueLen u16][value utf8]
    let mut header_bytes = Vec::new();
    for (name, value) in &entries {
        let name_bytes = name.as_bytes().to_vec(); // keys are already valid UTF-8 Rust strings
        let value_str = js_to_string_value(value);
        let value_bytes = utf8_encode_lossy(&value_str);
        header_bytes.push((name_bytes.len() & 0xff) as u8);
        header_bytes.extend_from_slice(&name_bytes);
        header_bytes.push(7); // string type
        let vlen = (value_bytes.len() & 0xffff) as u16;
        header_bytes.extend_from_slice(&vlen.to_be_bytes());
        header_bytes.extend_from_slice(&value_bytes);
    }
    let headers_length = header_bytes.len() as u32;

    // payload: default null; undefined marker → null → empty.
    let payload_bytes: Vec<u8> = if is_undef(&payload) || matches!(payload, Value::Null) {
        Vec::new()
    } else {
        match js_json_stringify_value(&payload) {
            Some(s) => utf8_encode_lossy(&s),
            None => Vec::new(),
        }
    };

    let total_length = 16u32 + headers_length + payload_bytes.len() as u32;
    let mut frame = vec![0u8; total_length as usize];
    frame[0..4].copy_from_slice(&total_length.to_be_bytes());
    frame[4..8].copy_from_slice(&headers_length.to_be_bytes());
    let prelude_crc = crc32_bytes_value(&frame[0..8]);
    frame[8..12].copy_from_slice(&prelude_crc.to_be_bytes());
    let mut offset = 12usize;
    frame[offset..offset + header_bytes.len()].copy_from_slice(&header_bytes);
    offset += header_bytes.len();
    frame[offset..offset + payload_bytes.len()].copy_from_slice(&payload_bytes);
    let msg_crc = crc32_bytes_value(&frame[..total_length as usize - 4]);
    frame[total_length as usize - 4..].copy_from_slice(&msg_crc.to_be_bytes());

    Ok(serde_json::json!({ "$bytes": frame }))
}

/// TextEncoder.encode equivalent: UTF-8 with lone-surrogate → U+FFFD.
/// Rust Strings are already valid UTF-8 (lossy-decoded at the wire), so this
/// is identity for well-formed input.
fn utf8_encode_lossy(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

// ============================ parseEventFrame ============================
//
// Port of `parseEventFrame` (`open-sse/utils/awsEventStream.js:29`). The
// `instanceof Uint8Array` guard is expressible on the wire: a JS Uint8Array
// same "shorter than 16 bytes" error the original raises for non-Uint8Array.
//
// The payload goes through `JSON.parse`; its V8 diagnostics are reproduced
// by `v8_json_check`/`v8_json_parse` below.

const AWS_EVENTSTREAM_MAX_MESSAGE_BYTES: f64 = 24.0 * 1024.0 * 1024.0;
const AWS_EVENTSTREAM_MAX_HEADERS_BYTES: f64 = 128.0 * 1024.0;

/// Port of `parseEventFrame` (`open-sse/utils/awsEventStream.js:29`).
pub fn parse_event_frame_value(data: Value, limits: Value) -> Result<Value, String> {
    // `limits = AWS_EVENTSTREAM` default applies only for `undefined`.
    let limits = if is_undef(&limits) {
        serde_json::json!({
            "maxMessageBytes": AWS_EVENTSTREAM_MAX_MESSAGE_BYTES as u64,
            "maxHeadersBytes": AWS_EVENTSTREAM_MAX_HEADERS_BYTES as u64,
        })
    } else {
        limits
    };
    // `limits.maxMessageBytes` on null throws in JS before anything else.
    if matches!(limits, Value::Null) {
        return Err(
            "TypeError: Cannot read properties of null (reading 'maxMessageBytes')".to_string(),
        );
    }
    let prop = |key: &str| -> Option<Value> {
        match &limits {
            Value::Object(o) => o.get(key).cloned(),
            _ => None,
        }
    };
    // `limits.maxX ?? AWS_EVENTSTREAM.maxX` — null/undefined fall back.
    let lim_num = |key: &str, default: f64| -> f64 {
        match prop(key) {
            Some(v) if !(is_undef(&v) || matches!(v, Value::Null)) => to_number(&v),
            _ => default,
        }
    };
    let max_message_bytes = lim_num("maxMessageBytes", AWS_EVENTSTREAM_MAX_MESSAGE_BYTES);
    let max_headers_bytes = lim_num("maxHeadersBytes", AWS_EVENTSTREAM_MAX_HEADERS_BYTES);

    // `!(data instanceof Uint8Array) || data.byteLength < 16`
    let frame = match as_bytes(&data) {
        Some(b) if b.len() >= 16 => b,
        _ => {
            return Err("AWS EventStream frame is shorter than 16 bytes".to_string());
        }
    };

    let be32 = |o: usize| -> u32 {
        u32::from_be_bytes([frame[o], frame[o + 1], frame[o + 2], frame[o + 3]])
    };
    let total_length = be32(0);
    let headers_length = be32(4);
    if total_length as usize != frame.len() {
        return Err("AWS EventStream frame length does not match its prelude".to_string());
    }
    // `totalLength - 16` is safe: totalLength === frame.len() >= 16 here.
    if (total_length as f64) > max_message_bytes
        || (headers_length as f64) > max_headers_bytes
        || (headers_length as f64) > (total_length as i64 - 16) as f64
    {
        return Err("AWS EventStream frame bounds are invalid".to_string());
    }
    if be32(8) != crc32_bytes_value(&frame[0..8]) {
        return Err("AWS EventStream prelude CRC mismatch".to_string());
    }
    if be32(frame.len() - 4) != crc32_bytes_value(&frame[..frame.len() - 4]) {
        return Err("AWS EventStream message CRC mismatch".to_string());
    }

    // Header section: [nameLen u8][name utf8][type u8][value...]
    let mut headers = serde_json::Map::new();
    let mut names = std::collections::HashSet::new();
    let mut offset = 12usize;
    let header_end = 12usize + headers_length as usize;
    // header_end <= frame.len() - 4 is guaranteed by the bounds check above.
    while offset < header_end {
        let require = |off: usize, count: usize| -> Result<(), String> {
            if off + count > header_end {
                Err("AWS EventStream header exceeds its declared bounds".to_string())
            } else {
                Ok(())
            }
        };
        require(offset, 1)?;
        let name_length = frame[offset] as usize;
        offset += 1;
        require(offset, name_length + 1)?;
        let name = String::from_utf8_lossy(&frame[offset..offset + name_length]).into_owned();
        offset += name_length;
        if !names.insert(name.clone()) {
            return Err(format!("AWS EventStream contains duplicate header: {name}"));
        }
        let htype = frame[offset];
        offset += 1;
        match htype {
            0 | 1 => {
                headers.insert(name, Value::Bool(htype == 0));
            }
            2 => {
                require(offset, 1)?;
                headers.insert(name, Value::from(frame[offset] as i8 as i64));
                offset += 1;
            }
            3 => {
                require(offset, 2)?;
                let v = i16::from_be_bytes([frame[offset], frame[offset + 1]]);
                headers.insert(name, Value::from(v as i64));
                offset += 2;
            }
            4 => {
                require(offset, 4)?;
                let v = i32::from_be_bytes([
                    frame[offset],
                    frame[offset + 1],
                    frame[offset + 2],
                    frame[offset + 3],
                ]);
                headers.insert(name, Value::from(v as i64));
                offset += 4;
            }
            // Types 5, 8, 9 carry fixed-width opaque values the JS decoder
            // skips WITHOUT recording the header.
            5 | 8 => {
                require(offset, 8)?;
                offset += 8;
            }
            6 | 7 => {
                require(offset, 2)?;
                let value_length = u16::from_be_bytes([frame[offset], frame[offset + 1]]) as usize;
                offset += 2;
                require(offset, value_length)?;
                let bytes = &frame[offset..offset + value_length];
                offset += value_length;
                if htype == 7 {
                    headers.insert(
                        name,
                        Value::String(String::from_utf8_lossy(bytes).into_owned()),
                    );
                } else {
                    headers.insert(
                        name,
                        serde_json::json!({ "$bytes": bytes.iter().map(|b| Value::from(*b)).collect::<Vec<_>>() }),
                    );
                }
            }
            9 => {
                require(offset, 16)?;
                offset += 16;
            }
            _ => {
                return Err(format!(
                    "AWS EventStream header {name} has unknown type {htype}"
                ));
            }
        }
    }

    // Payload: data.subarray(headerEnd, totalLength - 4); empty/whitespace → null.
    let payload_bytes = &frame[header_end..frame.len() - 4];
    let payload = if payload_bytes.is_empty() {
        Value::Null
    } else {
        let payload_text = String::from_utf8_lossy(payload_bytes);
        if payload_text.trim().is_empty() {
            Value::Null
        } else {
            match v8_json_parse(&payload_text) {
                Ok(v) => v,
                Err(m) => {
                    return Err(format!("AWS EventStream payload is not valid JSON ({m})"));
                }
            }
        }
    };

    Ok(serde_json::json!({ "headers": Value::Object(headers), "payload": payload }))
}

// ================= V8 JSON.parse diagnostics + value =================
//
// `parseEventFrame` wraps `JSON.parse(payloadText)` and rethrows
// `AWS EventStream payload is not valid JSON (${error.message})`. To keep
// `diff` honest on malformed payloads this section reproduces the V8
// (Node >= 20) JSON parser's *error selection* — tokenisation order,
// which message template fires, and the `position (line column)` values —
// rather than approximating with serde_json's own diagnostics.
//
// Reference: v8/src/json/json-parser.cc + src/execution/messages.h
// (message templates verified against Node v24.14.1).
//
// Fidelity notes / accepted divergences:
// - Positions, line and column are counted in UTF-16 code units, matching
//   V8's `position()`/`CalculateFileLocation`.
// - The "Unexpected token" snippet truncation follows
//   `GetErrorMessageWithEllipses` (kMaxContextCharacters = 10,
//   kMinOriginalSourceLengthForContext = 21).
// - Property keys that V8 routes through the array-index fast path
//   (`ScanJsonPropertyKey`) are parsed as plain strings here; the fast path
//   never changes error positions (it falls back to the string scan), so
//   diagnostics are identical.
// - Object/array recursion depth: V8 throws a RangeError on very deep
//   input; beyond DEPTH_CAP we surface the same message text.
// - The scanner builds the JS value directly: every number is an IEEE
//   double (overflow → ±Infinity emitted as `{"$num": …}`, underflow →
//   0, `-0` preserved), strings keep exact UTF-16 code units (lone
//   surrogates travel as `{"$utf16": …}` markers via
//   `js::utf16_string`), and object keys follow JS own-property order
//   (array indices ascending first, then insertion order; duplicate keys
//   keep first position / last value).
// - Residual divergences: object KEYS containing lone surrogates degrade
//   to U+FFFD (`serde_json::Map` keys are Rust `String`s); V8's real
//   recursion limit is stack-dependent, ours is a fixed DEPTH_CAP with
//   the same RangeError message text.

const JSON_DEPTH_CAP: usize = 10_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum JsonTok {
    Str,
    Num,
    LBrace,
    LBrack,
    RBrace,
    RBrack,
    Colon,
    Comma,
    TrueLit,
    FalseLit,
    NullLit,
    White,
    Illegal,
    Eos,
}

fn json_token(c: u16) -> JsonTok {
    match c {
        0x22 => JsonTok::Str,               // '"'
        0x30..=0x39 | 0x2D => JsonTok::Num, // digits, '-'
        0x5B => JsonTok::LBrack,            // '['
        0x7B => JsonTok::LBrace,            // '{'
        0x5D => JsonTok::RBrack,            // ']'
        0x7D => JsonTok::RBrace,            // '}'
        0x3A => JsonTok::Colon,             // ':'
        0x2C => JsonTok::Comma,             // ','
        0x74 => JsonTok::TrueLit,           // 't'
        0x66 => JsonTok::FalseLit,          // 'f'
        0x6E => JsonTok::NullLit,           // 'n'
        0x20 | 0x09 | 0x0D | 0x0A => JsonTok::White,
        _ => JsonTok::Illegal,
    }
}

fn is_json_digit(c: u16) -> bool {
    (0x30..=0x39).contains(&c)
}

fn is_json_ws(c: u16) -> bool {
    matches!(c, 0x20 | 0x09 | 0x0D | 0x0A)
}

struct V8Json<'a> {
    /// UTF-16 code units — V8 positions/lengths are in code units.
    u: Vec<u16>,
    /// cursor_ equivalent: index of the current character.
    i: usize,
    /// Original &str for snippet extraction and special-string checks.
    src: &'a str,
    depth: usize,
}

#[derive(Clone, Copy)]
enum JMsg {
    UnexpectedNumber,
    UnexpectedString,
    UnterminatedString,
    PropNameOrRBrace,
    CommaOrRBrack,
    CommaOrRBrace,
    DoubleQuotedPropName,
    ExponentMissing,
    ColonAfterPropName,
    UnterminatedFraction,
    NonWhiteSpace,
    BadEscaped,
    BadControl,
    BadUnicode,
    NoNumberAfterMinus,
}

impl JMsg {
    /// The part before " at position % (line % column %)".
    fn prefix(self) -> &'static str {
        match self {
            JMsg::UnexpectedNumber => "Unexpected number in JSON",
            JMsg::UnexpectedString => "Unexpected string in JSON",
            JMsg::UnterminatedString => "Unterminated string in JSON",
            JMsg::PropNameOrRBrace => "Expected property name or '}' in JSON",
            JMsg::CommaOrRBrack => "Expected ',' or ']' after array element in JSON",
            JMsg::CommaOrRBrace => "Expected ',' or '}' after property value in JSON",
            JMsg::DoubleQuotedPropName => "Expected double-quoted property name in JSON",
            JMsg::ExponentMissing => "Exponent part is missing a number in JSON",
            JMsg::ColonAfterPropName => "Expected ':' after property name in JSON",
            JMsg::UnterminatedFraction => "Unterminated fractional number in JSON",
            JMsg::NonWhiteSpace => "Unexpected non-whitespace character after JSON",
            JMsg::BadEscaped => "Bad escaped character in JSON",
            JMsg::BadControl => "Bad control character in string literal in JSON",
            JMsg::BadUnicode => "Bad Unicode escape in JSON",
            JMsg::NoNumberAfterMinus => "No number after minus sign in JSON",
        }
    }
}

impl<'a> V8Json<'a> {
    fn cur(&self) -> Option<u16> {
        self.u.get(self.i).copied()
    }

    fn at_end(&self) -> bool {
        self.i >= self.u.len()
    }

    /// GetNextNonWhitespaceToken / SkipWhitespace: advance to first
    /// non-whitespace (JSON whitespace is exactly space, tab, CR, LF).
    fn skip_ws(&mut self) {
        while let Some(c) = self.cur() {
            if is_json_ws(c) {
                self.i += 1;
            } else {
                break;
            }
        }
    }

    /// Token at cursor without consuming (GetTokenForCharacter; units
    /// above Latin-1 are ILLEGAL because the V8 table covers 0..=0xFF).
    fn tok(&self) -> JsonTok {
        match self.cur() {
            None => JsonTok::Eos,
            Some(c) if c > 0xFF => JsonTok::Illegal,
            Some(c) => json_token(c),
        }
    }

    /// line/column per CalculateFileLocation: \r\n counts as one break.
    fn line_col(&self) -> (usize, usize) {
        let pos = self.i;
        let mut line = 1usize;
        let mut last_break = 0usize; // index just after the last break
        let mut c = 0usize;
        while c < pos {
            if self.u[c] == 0x0D && c + 1 < pos && self.u[c + 1] == 0x0A {
                c += 1; // the \n of \r\n
            }
            if self.u[c] == 0x0D || self.u[c] == 0x0A {
                line += 1;
                last_break = c + 1;
            }
            c += 1;
        }
        (line, 1 + pos - last_break)
    }

    fn pos_msg(&self, m: JMsg) -> String {
        let (line, col) = self.line_col();
        format!(
            "{} at position {} (line {} column {})",
            m.prefix(),
            self.i,
            line,
            col
        )
    }

    /// `IsSpecialString`: source is exactly one of the four magic strings.
    fn is_special_string(&self) -> bool {
        matches!(
            self.src,
            "[object Object]" | "undefined" | "Infinity" | "NaN"
        )
    }

    /// char for the `Unexpected token '…'` argument: `*cursor_` as a
    /// single-character string.
    fn cursor_char(&self) -> char {
        match self.cur() {
            Some(u) => char::from_u32(u as u32).unwrap_or('\u{FFFD}'),
            None => '\u{FFFD}',
        }
    }

    /// GetErrorMessageWithEllipses + the four UnexpectedToken templates.
    fn unexpected_token_msg(&self, tok_char: char) -> String {
        let len = self.u.len();
        if len < 21 {
            // kMinOriginalSourceLengthForContext = 2*10+1
            return format!(
                "Unexpected token '{tok_char}', \"{}\" is not valid JSON",
                self.src
            );
        }
        let pos = self.i;
        let snippet = |a: usize, b: usize| -> String { String::from_utf16_lossy(&self.u[a..b]) };
        if pos < 10 {
            // StartStringWithContext: "%"...
            format!(
                "Unexpected token '{tok_char}', \"{}\"... is not valid JSON",
                snippet(0, pos + 10)
            )
        } else if pos < len - 10 {
            // SurroundStringWithContext: ..."%"...
            format!(
                "Unexpected token '{tok_char}', ...\"{}\"... is not valid JSON",
                snippet(pos - 10, pos + 10)
            )
        } else {
            // EndStringWithContext: ..."%"
            format!(
                "Unexpected token '{tok_char}', ...\"{}\" is not valid JSON",
                snippet(pos - 10, len)
            )
        }
    }

    /// LookUpErrorMessageForJsonToken / ReportUnexpectedToken without an
    /// explicit template (used by ReportUnexpectedCharacter).
    fn unexpected_token(&self, tok: JsonTok) -> String {
        match tok {
            JsonTok::Eos => "Unexpected end of JSON input".to_string(),
            JsonTok::Num => self.pos_msg(JMsg::UnexpectedNumber),
            JsonTok::Str => self.pos_msg(JMsg::UnexpectedString),
            _ => {
                if self.is_special_string() {
                    format!("\"{}\" is not valid JSON", self.src)
                } else {
                    self.unexpected_token_msg(self.cursor_char())
                }
            }
        }
    }

    /// ReportUnexpectedCharacter(c): token from the char at cursor_.
    fn unexpected_char(&self) -> String {
        match self.cur() {
            None => "Unexpected end of JSON input".to_string(),
            Some(c) if c > 0xFF => self.unexpected_token(JsonTok::Illegal),
            Some(c) => self.unexpected_token(json_token(c)),
        }
    }

    /// Check<ch>: immediate char, else skip ws and retry. On failure the
    /// cursor commits at the first non-ws char (LocalCursor Release).
    fn check_char(&mut self, ch: u16) -> bool {
        if self.cur() == Some(ch) {
            self.i += 1;
            return true;
        }
        self.skip_ws();
        if self.cur() == Some(ch) {
            self.i += 1;
            return true;
        }
        false
    }

    /// Check<EOS>: true iff only whitespace remains.
    fn check_eos(&mut self) -> bool {
        if self.at_end() {
            return true;
        }
        self.skip_ws();
        self.at_end()
    }

    fn bump_depth(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > JSON_DEPTH_CAP {
            // V8 surfaces a RangeError here; the wrapper only reads .message.
            return Err("Maximum call stack size exceeded".to_string());
        }
        Ok(())
    }

    /// ParseJsonValueRecursive — builds the JS value directly so numbers
    /// are doubles, strings keep lone surrogates (`$utf16` marker) and
    /// object keys follow JS property order.
    fn value(&mut self) -> Result<Value, String> {
        self.skip_ws();
        match self.tok() {
            JsonTok::Num => self.number(),
            JsonTok::Str => {
                self.i += 1; // Consume(STRING)
                let units = self.string_units()?;
                Ok(js_values::js::utf16_string(&units))
            }
            JsonTok::TrueLit => self.literal("true"),
            JsonTok::FalseLit => self.literal("false"),
            JsonTok::NullLit => self.literal("null"),
            JsonTok::LBrace => self.object(),
            JsonTok::LBrack => self.array(),
            // COLON/COMMA/ILLEGAL/RBRACE/RBRACK/EOS
            _ => Err(self.unexpected_char()),
        }
    }

    /// ParseJsonObject (feedback == null → slow property path only).
    /// Duplicate keys keep the FIRST position and take the LAST value,
    /// matching ordinary-object [[Set]] semantics.
    fn object(&mut self) -> Result<Value, String> {
        self.bump_depth()?;
        self.i += 1; // Consume(LBRACE)
        // `CurrentCharacter() != '"' && Check<RBRACE>` → empty object.
        if self.cur() != Some(0x22) && self.check_char(0x7D) {
            self.depth -= 1;
            return Ok(Value::Object(serde_json::Map::new()));
        }
        let mut first_msg = JMsg::PropNameOrRBrace;
        let mut entries: Vec<(String, Value)> = Vec::new();
        let mut positions: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        loop {
            // EXPECT_NEXT<STRING>(first_msg)
            if !self.check_char(0x22) {
                return Err(self.pos_msg(first_msg));
            }
            first_msg = JMsg::DoubleQuotedPropName;
            // ScanJsonPropertyKey → string scan (index fast path is
            // error-equivalent, see module note).
            let key_units = self.string_units()?;
            // serde_json::Map keys are Rust Strings: a key containing a
            // lone surrogate degrades to U+FFFD (documented divergence —
            // JS keeps the exact code units).
            let key = String::from_utf16(&key_units)
                .unwrap_or_else(|_| String::from_utf16_lossy(&key_units));
            // ParseJsonPropertyValue: EXPECT_NEXT<COLON>
            if !self.check_char(0x3A) {
                return Err(self.pos_msg(JMsg::ColonAfterPropName));
            }
            let val = self.value()?;
            match positions.get(&key) {
                Some(&pos) => entries[pos].1 = val,
                None => {
                    positions.insert(key.clone(), entries.len());
                    entries.push((key, val));
                }
            }
            if !self.check_char(0x2C) {
                break;
            }
        }
        // EXPECT_RETURN_ON_ERROR(RBRACE, CommaOrRBrace)
        if !self.check_char(0x7D) {
            return Err(self.pos_msg(JMsg::CommaOrRBrace));
        }
        self.depth -= 1;
        Ok(js_object_value(entries))
    }

    /// ParseJsonArray (recursive path; the Smi/double fast loop is
    /// error-equivalent to the generic path).
    fn array(&mut self) -> Result<Value, String> {
        self.bump_depth()?;
        self.i += 1; // Consume(LBRACK)
        if self.check_char(0x5D) {
            self.depth -= 1;
            return Ok(Value::Array(Vec::new()));
        }
        let mut items = Vec::new();
        loop {
            items.push(self.value()?);
            if !self.check_char(0x2C) {
                break;
            }
        }
        if !self.check_char(0x5D) {
            return Err(self.pos_msg(JMsg::CommaOrRBrack));
        }
        self.depth -= 1;
        Ok(Value::Array(items))
    }

    /// ScanJsonString: cursor is just past the opening quote; consumes the
    /// closing quote on success and returns the exact UTF-16 code units
    /// the JS string would hold.
    fn string_units(&mut self) -> Result<Vec<u16>, String> {
        let mut out = Vec::new();
        loop {
            // Scan until '"', '\\', or c < 0x20 (units > 0xFF never terminate).
            while let Some(c) = self.cur() {
                if c < 0x20 || c == 0x22 || c == 0x5C {
                    break;
                }
                out.push(c);
                self.i += 1;
            }
            let Some(c) = self.cur() else {
                return Err(self.pos_msg(JMsg::UnterminatedString));
            };
            if c == 0x22 {
                self.i += 1;
                return Ok(out);
            }
            if c == 0x5C {
                // '\\' — NextCharacter() moves to the escape char.
                self.i += 1;
                let Some(e) = self.cur() else {
                    return Err("Unexpected end of JSON input".to_string());
                };
                if e > 0xFF {
                    // ReportUnexpectedCharacter(c > 255) → ILLEGAL token.
                    return Err(self.unexpected_token(JsonTok::Illegal));
                }
                match e {
                    // '"' '\\' '/' 'b' 't' 'n' 'f' 'r'
                    0x22 | 0x5C | 0x2F | 0x62 | 0x74 | 0x6E | 0x66 | 0x72 => {
                        let unit = match e {
                            0x62 => 0x08,
                            0x74 => 0x09,
                            0x6E => 0x0A,
                            0x66 => 0x0C,
                            0x72 => 0x0D,
                            other => other,
                        };
                        out.push(unit);
                        self.i += 1;
                    }
                    0x75 => {
                        // 'u' — ScanUnicodeCharacter: 4 × NextCharacter+hex.
                        self.i += 1; // past 'u', now at first hex digit
                        let mut unit = 0u32;
                        for _ in 0..4 {
                            let Some(h) = self.cur() else {
                                self.i = self.u.len();
                                return Err(self.pos_msg(JMsg::BadUnicode));
                            };
                            let d = match h {
                                0x30..=0x39 => h - 0x30,
                                0x41..=0x46 => h - 0x41 + 10,
                                0x61..=0x66 => h - 0x61 + 10,
                                _ => return Err(self.pos_msg(JMsg::BadUnicode)),
                            };
                            unit = unit * 16 + d as u32;
                            self.i += 1;
                        }
                        // One UTF-16 code unit — a surrogate pair stays two
                        // units, exactly like the JS string.
                        out.push(unit as u16);
                    }
                    _ => {
                        return Err(self.pos_msg(JMsg::BadEscaped));
                    }
                }
            } else {
                // Raw control character < 0x20 inside the string.
                return Err(self.pos_msg(JMsg::BadControl));
            }
        }
    }

    /// ScanLiteral for "true"/"false"/"null" — cursor at the first char.
    fn literal(&mut self, word: &str) -> Result<Value, String> {
        let m = word.len(); // ASCII chars; cursor sits on word[0]
        let remaining = self.u.len() - self.i;
        // Fast path: remaining >= m && word[1..] matches at i+1.
        if remaining >= m
            && self.u[self.i + 1..self.i + m]
                .iter()
                .zip(word.as_bytes()[1..].iter())
                .all(|(&a, &b)| a == b as u16)
        {
            self.i += m;
        } else {
            // Slow path: cursor++ past the matched first char, then compare.
            self.i += 1;
            let limit = (m - 1).min(remaining.saturating_sub(1));
            for k in 0..limit {
                let expected = word.as_bytes()[1 + k] as u16;
                match self.cur() {
                    Some(c) if c == expected => self.i += 1,
                    _ => return Err(self.unexpected_char()),
                }
            }
            // The compared prefix matched but the input ended first.
            return Err("Unexpected end of JSON input".to_string());
        }
        Ok(match word {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => Value::Null,
        })
    }

    /// JSON number grammar scan (mirrors ParseJsonNumberAsDoubleOrSmi +
    /// ReparseJsonDoubleForError error selection) and produces the JS
    /// double. On success self.i is left at the first char after the
    /// number. Overflow yields ±Infinity (`{"$num": …}` on the wire),
    /// underflow yields 0 — both match `JSON.parse`.
    fn number(&mut self) -> Result<Value, String> {
        let start = self.i;
        let mut i = self.i;
        let at = |p: usize| -> Option<u16> { self.u.get(p).copied() };
        if at(i) == Some(0x2D) {
            // '-'
            i += 1;
            match at(i) {
                Some(c) if is_json_digit(c) => {}
                _ => {
                    self.i = i;
                    return Err(self.pos_msg(JMsg::NoNumberAfterMinus));
                }
            }
        }
        if at(i) == Some(0x30) {
            // '0' — a following digit is "Unexpected number".
            i += 1;
            if let Some(c) = at(i)
                && is_json_digit(c)
            {
                self.i = i;
                return Err(self.pos_msg(JMsg::UnexpectedNumber));
            }
        } else {
            // [1-9][0-9]* — NUMBER token guarantees a digit here.
            while let Some(c) = at(i) {
                if is_json_digit(c) {
                    i += 1;
                } else {
                    break;
                }
            }
        }
        if at(i) == Some(0x2E) {
            // '.'
            i += 1;
            let frac_start = i;
            while let Some(c) = at(i) {
                if is_json_digit(c) {
                    i += 1;
                } else {
                    break;
                }
            }
            if i == frac_start {
                self.i = i;
                return Err(self.pos_msg(JMsg::UnterminatedFraction));
            }
        }
        if let Some(c) = at(i)
            && (c == 0x65 || c == 0x45)
        {
            // 'e' / 'E'
            i += 1;
            if let Some(s) = at(i)
                && (s == 0x2B || s == 0x2D)
            {
                // '+' '-'
                i += 1;
            }
            let exp_start = i;
            while let Some(c) = at(i) {
                if is_json_digit(c) {
                    i += 1;
                } else {
                    break;
                }
            }
            if i == exp_start {
                self.i = i;
                return Err(self.pos_msg(JMsg::ExponentMissing));
            }
        }
        self.i = i;
        // The literal is pure ASCII, so UTF-16 units == chars.
        let lit: String = self.u[start..i]
            .iter()
            .map(|&u| char::from_u32(u as u32).unwrap_or('\u{FFFD}'))
            .collect();
        // Rust's f64 parse is correctly rounded like V8's strtod:
        // overflow → ±inf, underflow → 0.
        let f: f64 = lit.parse().unwrap_or(f64::NAN);
        if f.is_finite() {
            Ok(Value::from(f))
        } else {
            let s = if f.is_nan() {
                "NaN"
            } else if f.is_sign_negative() {
                "-Infinity"
            } else {
                "Infinity"
            };
            Ok(serde_json::json!({ "$num": s }))
        }
    }
}

/// JS own-property order for a parsed object: integer-index keys
/// (canonical array indices, `< 2^32-1`) come first in ascending numeric
/// order, then all other keys in insertion order.
fn is_js_array_index(key: &str) -> Option<u32> {
    let n: u32 = key.parse().ok()?;
    // Canonical form only: "01", "+1", " 1", "1e2" are string keys.
    if n == u32::MAX || key != n.to_string() {
        return None;
    }
    Some(n)
}

fn js_object_value(entries: Vec<(String, Value)>) -> Value {
    let mut order: Vec<usize> = (0..entries.len()).collect();
    // Stable sort: equal keys keep insertion order.
    order.sort_by(|&a, &b| {
        match (
            is_js_array_index(&entries[a].0),
            is_js_array_index(&entries[b].0),
        ) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
    });
    let mut slots: Vec<Option<(String, Value)>> = entries.into_iter().map(Some).collect();
    let mut map = serde_json::Map::new();
    for i in order {
        let (k, v) = slots[i].take().expect("each entry ordered once");
        map.insert(k, v);
    }
    Value::Object(map)
}

/// Parse `text` with V8/`JSON.parse` semantics and return the wire `Value`.
///
/// Returns `Err(message)` where `message` is exactly what V8's
/// `SyntaxError.prototype.message` would be — `parseEventFrame` embeds it
/// in `AWS EventStream payload is not valid JSON (${error.message})`.
fn v8_json_parse(text: &str) -> Result<Value, String> {
    let mut p = V8Json {
        u: text.encode_utf16().collect(),
        i: 0,
        src: text,
        depth: 0,
    };
    let v = p.value()?;
    if !p.check_eos() {
        return Err(p.pos_msg(JMsg::NonWhiteSpace));
    }
    Ok(v)
}
