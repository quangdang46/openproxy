#![forbid(unsafe_code)]

use serde_json::Value;
use sha2::{Digest, Sha256};

use js_values::js;
// ─── JS value helpers (JSON + marker domain) ─────────────────────────────────

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    o.get(key)
}

fn unwrap_object(v: &Value) -> &Value {
    match marker(v, "$object") {
        Some(inner) if inner.is_object() && !inner.is_array() => inner,
        _ => v,
    }
}

fn as_f64(v: &Value) -> Option<f64> {
    js::as_number(v)
}

fn byte_list(v: &Value) -> Option<Vec<u8>> {
    // Byte inputs arrive as `{"$bytes"|"$buffer": [...]}` markers; callers also
    // pass the bare array (kind() detection, slices). Unwrap the marker first.
    let inner = marker(v, "$bytes")
        .or_else(|| marker(v, "$buffer"))
        .unwrap_or(v);
    inner
        .as_array()?
        .iter()
        .map(|n| n.as_u64().and_then(|u| u8::try_from(u).ok()))
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Undef,
    Null,
    Bool,
    Num,
    Big,
    Str,
    Bytes,
    Date,
    Map,
    Set,
    Arr,
    Obj,
}

fn kind(v: &Value) -> Kind {
    let v = unwrap_object(v);
    match v {
        Value::Null => Kind::Null,
        Value::Bool(_) => Kind::Bool,
        Value::Number(_) => Kind::Num,
        Value::String(_) => Kind::Str,
        Value::Array(_) => Kind::Arr,
        Value::Object(_) => {
            if js::is_undefined(v) {
                Kind::Undef
            } else if as_f64(v).is_some() {
                Kind::Num
            } else if js::string_units(v).is_some() {
                Kind::Str
            } else if marker(v, "$bigint")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                Kind::Big
            } else if marker(v, "$date").and_then(Value::as_str).is_some() {
                Kind::Date
            } else if marker(v, "$bytes")
                .or_else(|| marker(v, "$buffer"))
                .and_then(byte_list)
                .is_some()
            {
                Kind::Bytes
            } else if marker(v, "$map")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().all(|p| p.as_array().is_some_and(|x| x.len() == 2)))
            {
                Kind::Map
            } else if marker(v, "$set").and_then(Value::as_array).is_some() {
                Kind::Set
            } else {
                Kind::Obj
            }
        }
    }
}

/// JS falsy test (`v || fallback`).
fn falsy(v: &Value) -> bool {
    let v = unwrap_object(v);
    match kind(v) {
        Kind::Undef | Kind::Null => true,
        Kind::Bool => matches!(v, Value::Bool(false)),
        Kind::Num => as_f64(v).is_none_or(|n| n == 0.0 || n.is_nan()),
        Kind::Big => marker(v, "$bigint")
            .and_then(Value::as_str)
            .is_some_and(|s| s.bytes().all(|b| b == b'0' || b == b'-')),
        Kind::Str => js::string_units(v).is_some_and(|u| u.is_empty()),
        // Objects, arrays, Map/Set/Date/Uint8Array are always truthy.
        _ => false,
    }
}

fn array_join(v: &Value) -> String {
    let items = match unwrap_object(v) {
        Value::Array(a) => a,
        _ => return String::new(),
    };
    let mut parts = Vec::with_capacity(items.len());
    for x in items {
        if falsy(x) && matches!(kind(unwrap_object(x)), Kind::Undef | Kind::Null) {
            parts.push(String::new());
        } else {
            parts.push(to_string_lossy(x));
        }
    }
    parts.join(",")
}

/// JS `ToString(v)` → UTF-8 string. Lone surrogates become U+FFFD, matching
/// how Node's `crypto.update(str)` UTF-8-encodes them.
fn to_string_lossy(v: &Value) -> String {
    let v = unwrap_object(v);
    match kind(v) {
        Kind::Undef => "undefined".into(),
        Kind::Null => "null".into(),
        Kind::Bool => {
            if matches!(v, Value::Bool(true)) {
                "true".into()
            } else {
                "false".into()
            }
        }
        Kind::Num => as_f64(v).map_or("NaN".into(), js::number_to_string),
        Kind::Big => marker(v, "$bigint")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .to_string(),
        Kind::Str => {
            let units = js::string_units(v).unwrap_or_default();
            String::from_utf16_lossy(&units)
        }
        Kind::Bytes => byte_list(v)
            .unwrap_or_default()
            .iter()
            .map(|b| b.to_string())
            .collect::<Vec<_>>()
            .join(","),
        Kind::Date => "Invalid Date".into(), // approximation; unreachable in cases
        Kind::Map => "[object Map]".into(),
        Kind::Set => "[object Set]".into(),
        Kind::Arr => array_join(v),
        Kind::Obj => "[object Object]".into(),
    }
}

// ─── translateSessionId ──────────────────────────────────────────────────────

const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const SESSION_PREFIX_MASK: u64 = (1u64 << 48) - 1;
const SESSION_TIME_MASK: u64 = (1u64 << 36) - 1;

fn is_js_whitespace(u: u16) -> bool {
    matches!(
        u,
        0x0009..=0x000D
            | 0x0020
            | 0x00A0
            | 0x1680
            | 0x2000..=0x200A
            | 0x2028
            | 0x2029
            | 0x202F
            | 0x205F
            | 0x3000
            | 0xFEFF
    )
}

fn trim_units(units: &[u16]) -> Vec<u16> {
    let start = units
        .iter()
        .position(|&u| !is_js_whitespace(u))
        .unwrap_or(units.len());
    let end = units
        .iter()
        .rposition(|&u| !is_js_whitespace(u))
        .map_or(start, |i| i + 1);
    units[start..end].to_vec()
}

/// `/^ses_[0-9a-f]{12}[0-9A-Za-z]{14}$/` on UTF-16 units.
fn is_session_id(units: &[u16]) -> bool {
    if units.len() != 30 {
        return false;
    }
    let b = |i: usize| units[i];
    if !(b(0) == b's' as u16 && b(1) == b'e' as u16 && b(2) == b's' as u16 && b(3) == b'_' as u16) {
        return false;
    }
    for i in 4..16 {
        let c = b(i);
        if !(c >= b'0' as u16 && c <= b'9' as u16 || c >= b'a' as u16 && c <= b'f' as u16) {
            return false;
        }
    }
    for i in 16..30 {
        let c = b(i);
        if !(c >= b'0' as u16 && c <= b'9' as u16
            || c >= b'a' as u16 && c <= b'z' as u16
            || c >= b'A' as u16 && c <= b'Z' as u16)
        {
            return false;
        }
    }
    true
}

/// `descendingTimeHex(time, 1)`: `(~(time*0x1000+1) & (2^48-1))` as 12 hex.
fn descending_time_hex(time: u64) -> String {
    let x = time.wrapping_mul(0x1000).wrapping_add(1) & SESSION_PREFIX_MASK;
    let v = SESSION_PREFIX_MASK ^ x; // ~x & mask for x <= mask
    format!("{v:012x}")
}

/// `unstableRandom()` (`opencode-zen.js:35`): 14 base62 chars from
/// `crypto.randomBytes(14)`, each `byte % 62`.
fn unstable_random() -> String {
    crate::entropy::random_bytes(14)
        .iter()
        .map(|b| BASE62[(b % 62) as usize] as char)
        .collect()
}

fn timestamp_ms(timestamp: &Option<serde_json::Value>) -> u64 {
    match timestamp {
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .map(|n| n as u64)
            .unwrap_or_else(crate::entropy::now_ms),
        None => crate::entropy::now_ms(),
    }
}

/// Port of `generateSessionId` (`open-sse/executors/opencode-zen.js:54`).
pub fn generate_session_id(
    timestamp: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let time_hex = descending_time_hex(timestamp_ms(&timestamp));
    Ok(Value::String(format!(
        "ses_{time_hex}{}",
        unstable_random()
    )))
}

/// Port of `generateRequestId` (`open-sse/executors/opencode-zen.js:58`):
/// `msg_` + 12 hex of `(timestamp*0x1000+1)` big-endian low 48 bits +
/// `unstableRandom()`.
pub fn generate_request_id(
    timestamp: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let value = timestamp_ms(&timestamp)
        .wrapping_mul(0x1000)
        .wrapping_add(1);
    let time: String = (0..6)
        .map(|i| format!("{:02x}", (value >> (40 - 8 * i)) & 0xff))
        .collect();
    Ok(Value::String(format!("msg_{time}{}", unstable_random())))
}

/// Port of `translateSessionId` (`open-sse/executors/opencode-zen.js:69`).
pub fn translate_session_id(
    session_id: serde_json::Value,
    client_tool: Option<String>,
) -> Result<serde_json::Value, String> {
    // `typeof sessionId === "string" && RE.test(sessionId.trim())` → trim.
    if let Some(units) = js::string_units(&session_id) {
        let trimmed = trim_units(&units);
        if is_session_id(&trimmed) {
            return Ok(js::utf16_string(&trimmed));
        }
    }

    // sha256(`opencode\0${clientTool || "generic"}\0${sessionId || ""}`)
    let tool = match client_tool.as_deref() {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => "generic".to_string(),
    };
    let sess = if falsy(&session_id) {
        String::new()
    } else {
        to_string_lossy(&session_id)
    };
    let input = format!("opencode\0{tool}\0{sess}");
    let digest = Sha256::digest(input.as_bytes());

    // time = first 5 digest bytes as a big-endian u64, masked to 36 bits.
    let mut time_bytes = [0u8; 8];
    time_bytes[3..8].copy_from_slice(&digest[..5]);
    let time = u64::from_be_bytes(time_bytes) & SESSION_TIME_MASK;
    let time_hex = descending_time_hex(time);

    let mut random_part = String::with_capacity(14);
    for i in 6..20 {
        random_part.push(BASE62[(digest[i] % 62) as usize] as char);
    }
    Ok(Value::String(format!("ses_{time_hex}{random_part}")))
}
