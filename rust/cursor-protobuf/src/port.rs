//! Port of `open-sse/utils/cursorProtobuf.js` — the pure codec slice:
//! varint/field/message encode+decode, tool-result/message/MCP-tool builders,
//! `buildToolResultRequest`, `extractTextFromResponse`, `encodeAgentValue`/
//! `decodeAgentValue`, `decodeMcpArgs`, `encodeMcpResult*`.
//!
//! js_only (stay in JS): `encodeRequest`/`buildChatRequest`/`generateCursorBody`/
//! `generateToolResultBody` (uuidv4 per message + conversation id — nondeterministic),
//! `wrapConnectRPCFrame`/`parseConnectRPCFrame` (zlib gzip paths),
//! `encodeMetadata` (process.platform/arch/version/cwd + Date).
//!
//! Uint8Array values cross as `$bytes` markers. `decodeMessage` returns a JS
//! `Map` (`$map` of `[fieldNum, [{wireType, value}]]`).

use serde_json::{Map, Value};

// ---- shared JS-semantics helpers -------------------------------------------------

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

fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

/// JS `Number(v)` / numeric coercion for the JSON-representable subset.
fn js_to_number(v: &Value) -> f64 {
    match js_typeof(v) {
        "number" => crate::js::as_number(v).unwrap_or(f64::NAN),
        "boolean" => {
            if matches!(v, Value::Bool(true)) {
                1.0
            } else {
                0.0
            }
        }
        "string" => js_str_to_number(&crate::js::string_units(v).unwrap_or_default()),
        "undefined" => f64::NAN,
        "object" => {
            if v.is_null() {
                0.0
            } else if let Some(u) = crate::js::string_units(v) {
                js_str_to_number(&u)
            } else if let Value::Array(_) = v {
                // JS ToNumber(array) → ToPrimitive → join(",") with nullish→"".
                js_to_string_units(v)
                    .map(|u| js_str_to_number(&u))
                    .unwrap_or(f64::NAN)
            } else if let Some(n) = crate::js::as_number(v) {
                n
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(f64::NAN)
            } else if let Some(u) = crate::js::string_units(v) {
                js_str_to_number(&u)
            } else {
                f64::NAN
            }
        }
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

/// JS string→number (trim, Infinity, hex/octal/binary, decimal/exponent).
fn js_str_to_number(units: &[u16]) -> f64 {
    let s = String::from_utf16_lossy(units);
    let t = s.trim();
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
    if let Some(hex) = lower.strip_prefix("0x") {
        return i64::from_str_radix(hex, 16)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN);
    }
    if let Some(oct) = lower.strip_prefix("0o") {
        return i64::from_str_radix(oct, 8)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN);
    }
    if let Some(bin) = lower.strip_prefix("0b") {
        return i64::from_str_radix(bin, 2)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN);
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// ECMAScript ToInt32.
fn to_int32(v: f64) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    let t = v.trunc();
    let m = t - (t / 4294967296.0).trunc() * 4294967296.0;
    // ToInt32 wraps into [-2^31, 2^31).
    let m = if m >= 2f64.powi(31) {
        m - 4294967296.0
    } else if m < -2f64.powi(31) {
        m + 4294967296.0
    } else {
        m
    };
    m as i32
}

/// ECMAScript ToUint32.
fn to_uint32(v: f64) -> u32 {
    to_int32(v) as u32
}

/// `obj[key]` member read; misses → None (JS undefined).
fn member_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if let Some(entries) = marker(v, "$utf16obj").and_then(|e| e.as_array()) {
        let ku: Vec<u16> = key.encode_utf16().collect();
        for pair in entries {
            if let Some(arr) = pair.as_array()
                && arr.len() == 2
                && let Some(u) = crate::js::string_units(&arr[0])
                && u == ku
            {
                return Some(&arr[1]);
            }
        }
        return None;
    }
    v.as_object()?.get(key)
}

fn prop<'a>(v: &'a Value, key: &str) -> &'a Value {
    member_get(v, key).unwrap_or(&Value::Null)
}

/// `a || b` chain helper.
fn js_or<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if js_truthy(a) { a } else { b }
}

fn bytes_marker(bytes: Vec<u8>) -> Value {
    let mut o = Map::new();
    o.insert(
        "$bytes".into(),
        Value::Array(bytes.into_iter().map(Value::from).collect()),
    );
    Value::Object(o)
}

/// Extract raw bytes from a `$bytes`/`$buffer` marker, UTF-8 string, byte array,
/// or plain array of numbers (Buffer.from semantics for arrays).
fn as_bytes(v: &Value) -> Result<Vec<u8>, String> {
    if is_nullish(v) || !js_truthy(v) {
        return Ok(Vec::new());
    }
    if let Some(b) = marker(v, "$bytes").or_else(|| marker(v, "$buffer")) {
        return Ok(b
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|x| {
                        let n = js_to_number(x);
                        if !n.is_finite() {
                            0u8
                        } else {
                            n.trunc().rem_euclid(256.0) as u8
                        }
                    })
                    .collect()
            })
            .unwrap_or_default());
    }
    match js_typeof(v) {
        "string" => Ok(crate::js::string_units(v)
            .unwrap_or_default()
            .iter()
            .flat_map(|&u| {
                // UTF-8 encode code units (lone surrogates → U+FFFD like Buffer).
                match char::from_u32(u as u32) {
                    Some(c) => {
                        let mut buf = [0u8; 4];
                        c.encode_utf8(&mut buf).as_bytes().to_vec()
                    }
                    None => vec![0xEF, 0xBF, 0xBD],
                }
            })
            .collect()),
        "object" => {
            if let Value::Array(items) = v {
                Ok(items
                    .iter()
                    .map(|x| {
                        let n = js_to_number(x);
                        if !n.is_finite() {
                            0u8
                        } else {
                            n.trunc().rem_euclid(256.0) as u8
                        }
                    })
                    .collect())
            } else {
                Err(buf_arg_err(v))
            }
        }
        _ => Err(buf_arg_err(v)),
    }
}

/// `String(v)` for the JSON-representable subset (UTF-16 units).
fn js_to_string_units(v: &Value) -> Option<Vec<u16>> {
    match js_typeof(v) {
        "undefined" => Some("undefined".encode_utf16().collect()),
        "object" => {
            if v.is_null() {
                Some("null".encode_utf16().collect())
            } else if let Some(u) = crate::js::string_units(v) {
                Some(u)
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .map(|s| s.encode_utf16().collect())
            } else if marker(v, "$date").is_some() {
                Some("Invalid Date".encode_utf16().collect())
            } else if marker(v, "$map").is_some() {
                Some("[object Map]".encode_utf16().collect())
            } else if marker(v, "$set").is_some() {
                Some("[object Set]".encode_utf16().collect())
            } else {
                match v {
                    Value::Array(items) => {
                        let mut out = Vec::new();
                        for (i, x) in items.iter().enumerate() {
                            if i > 0 {
                                out.push(b',' as u16);
                            }
                            if !is_nullish(x) {
                                out.extend(js_to_string_units(x)?);
                            }
                        }
                        Some(out)
                    }
                    _ => Some("[object Object]".encode_utf16().collect()),
                }
            }
        }
        "number" => Some(
            crate::js::number_to_string(js_to_number(v))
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

fn units_to_string(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn utf8_bytes(units: &[u16]) -> Vec<u8> {
    units_to_string(units).into_bytes()
}

/// UTF-8 decode with U+FFFD replacement (TextDecoder semantics).
fn utf8_decode(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn b64_encode(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

// ---- varint / field primitives -----------------------------------------------------

const WT_VARINT: i64 = 0;
const WT_FIXED64: i64 = 1;
const WT_LEN: i64 = 2;
const WT_FIXED32: i64 = 5;

/// `encodeVarint(value)` — JS `>>>`/`&` int32 semantics on f64 input.
/// JS bitwise/arithmetic on a BigInt mixed with a Number throws this TypeError.
fn bigint_mix_err() -> String {
    "TypeError: Cannot mix BigInt and other types, use explicit conversions".into()
}

fn is_bigint(v: &Value) -> bool {
    js_typeof(v) == "bigint"
}

pub fn encode_varint(value: &Value) -> Result<Value, String> {
    // `value & 0x7F` throws for BigInt regardless of magnitude.
    if is_bigint(value) {
        return Err(bigint_mix_err());
    }
    let mut v = js_to_number(value);
    let mut bytes: Vec<u8> = Vec::new();
    while v >= 128.0 {
        bytes.push(((to_int32(v) & 0x7F) | 0x80) as u8);
        v = (to_uint32(v) >> 7) as f64;
    }
    bytes.push((to_int32(v) & 0x7F) as u8);
    Ok(bytes_marker(bytes))
}

fn concat(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

fn f64_to_le(v: f64) -> [u8; 8] {
    v.to_le_bytes()
}

/// `encodeField(fieldNum, wireType, value)`.
pub fn encode_field(field_num: &Value, wire_type: &Value, value: &Value) -> Result<Value, String> {
    // `(fieldNum << 3) | wireType` throws for BigInt operands.
    if is_bigint(field_num) || is_bigint(wire_type) {
        return Err(bigint_mix_err());
    }
    let fnum = to_int32(js_to_number(field_num));
    let wtype = to_int32(js_to_number(wire_type));
    let tag = (fnum.wrapping_shl(3)) | wtype;
    let tag_bytes = {
        let mut v = tag as f64;
        let mut bytes: Vec<u8> = Vec::new();
        while v >= 128.0 {
            bytes.push(((to_int32(v) & 0x7F) | 0x80) as u8);
            v = (to_uint32(v) >> 7) as f64;
        }
        bytes.push((to_int32(v) & 0x7F) as u8);
        bytes
    };

    // JS compares `wireType === WIRE_TYPE.X` — strict: strings/bools never match.
    let wt_strict = |n: i64| -> bool {
        js_typeof(wire_type) == "number"
            && crate::js::as_number(wire_type).is_some_and(|x| x == n as f64)
    };
    if wt_strict(WT_VARINT) {
        if is_bigint(value) {
            return Err(bigint_mix_err());
        }
        let vb = encode_varint_inner(js_to_number(value));
        return Ok(bytes_marker(concat(&[tag_bytes, vb])));
    }
    if wt_strict(WT_LEN) {
        let data: Vec<u8> = match js_typeof(value) {
            "string" => utf8_bytes(&crate::js::string_units(value).unwrap_or_default()),
            "object" => {
                if marker(value, "$bytes").is_some() || marker(value, "$buffer").is_some() {
                    as_bytes(value)?
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        };
        let len_b = encode_varint_inner(data.len() as f64);
        return Ok(bytes_marker(concat(&[tag_bytes, len_b, data])));
    }
    if wt_strict(WT_FIXED64) {
        let d = f64_to_le(js_to_number(value));
        return Ok(bytes_marker(concat(&[tag_bytes, d.to_vec()])));
    }
    Ok(bytes_marker(Vec::new()))
}

fn encode_varint_inner(v0: f64) -> Vec<u8> {
    let mut v = v0;
    let mut bytes: Vec<u8> = Vec::new();
    while v >= 128.0 {
        bytes.push(((to_int32(v) & 0x7F) | 0x80) as u8);
        v = (to_uint32(v) >> 7) as f64;
    }
    bytes.push((to_int32(v) & 0x7F) as u8);
    bytes
}

// ---- string helpers on UTF-16 units ----------------------------------------------

fn u16s(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn value_from_units(units: Vec<u16>) -> Value {
    match String::from_utf16(&units) {
        Ok(s) => Value::String(s),
        Err(_) => {
            let mut o = Map::new();
            o.insert(
                "$utf16".into(),
                Value::Array(units.into_iter().map(Value::from).collect()),
            );
            Value::Object(o)
        }
    }
}

/// JS string `.startsWith`/`.indexOf`/`.slice` on UTF-16 units.
fn units_slice(units: &[u16], start: isize, end: Option<isize>) -> Vec<u16> {
    let len = units.len() as isize;
    let mut s = if start < 0 {
        (len + start).max(0)
    } else {
        start.min(len)
    };
    let e = match end {
        None => len,
        Some(x) => {
            if x < 0 {
                (len + x).max(0)
            } else {
                x.min(len)
            }
        }
    };
    if s > e {
        s = e;
    }
    units[s as usize..e as usize].to_vec()
}

fn units_index_of(units: &[u16], needle: &[u16]) -> isize {
    if needle.is_empty() {
        return 0;
    }
    if units.len() < needle.len() {
        return -1;
    }
    'outer: for i in 0..=units.len() - needle.len() {
        for (j, &n) in needle.iter().enumerate() {
            if units[i + j] != n {
                continue 'outer;
            }
        }
        return i as isize;
    }
    -1
}

fn units_split_first(units: &[u16], sep: &[u16]) -> (Vec<u16>, Vec<u16>) {
    let idx = units_index_of(units, sep);
    if idx < 0 {
        (units.to_vec(), Vec::new())
    } else {
        (
            units[..idx as usize].to_vec(),
            units[idx as usize + sep.len()..].to_vec(),
        )
    }
}

// ---- JSON.stringify (needed by encodeMcpTool parameters) ----------------------------

fn canonical_index(k: &str) -> Option<u64> {
    if k.is_empty() || (k.len() > 1 && k.starts_with('0')) || !k.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let n: u64 = k.parse().ok()?;
    (n < 4294967295).then_some(n)
}

/// JSON.stringify text for the JSON-representable subset. `Err` on $bigint.
fn js_json_stringify(v: &Value) -> Result<Option<String>, String> {
    let mut out = String::new();
    if !write_json(v, &mut out)? {
        return Ok(None); // top-level undefined/function → undefined
    }
    Ok(Some(out))
}

fn write_json(v: &Value, out: &mut String) -> Result<bool, String> {
    // Returns false when the value drops out (undefined/function/symbol).
    if is_undef(v) {
        return Ok(false);
    }
    if let Some(n) = crate::js::as_number(v) {
        if n.is_nan() || n.is_infinite() {
            out.push_str("null");
        } else {
            out.push_str(&crate::js::number_to_string(n));
        }
        return Ok(true);
    }
    match js_typeof(v) {
        "string" => {
            write_json_string(&crate::js::string_units(v).unwrap_or_default(), out);
            Ok(true)
        }
        "boolean" => {
            out.push_str(if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            });
            Ok(true)
        }
        "bigint" => Err("TypeError: Do not know how to serialize a BigInt".into()),
        "undefined" => Ok(false),
        "object" => {
            if v.is_null() {
                out.push_str("null");
                return Ok(true);
            }
            if marker(v, "$date").is_some() {
                // Date#toJSON → ISO string or null.
                match marker(v, "$date").and_then(|d| d.as_str()) {
                    Some("Invalid") | None => out.push_str("null"),
                    Some(iso) => write_json_string(&iso.encode_utf16().collect::<Vec<u16>>(), out),
                }
                return Ok(true);
            }
            if marker(v, "$map").is_some() || marker(v, "$set").is_some() {
                out.push_str("{}");
                return Ok(true);
            }
            if let Some(bytes) = marker(v, "$bytes")
                .or_else(|| marker(v, "$buffer"))
                .and_then(|b| b.as_array())
            {
                out.push('{');
                for (i, b) in bytes.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&format!("\"{}\":", i));
                    let n = js_to_number(b);
                    let byte = if !n.is_finite() {
                        0
                    } else {
                        n.trunc().rem_euclid(256.0) as i64
                    };
                    out.push_str(&crate::js::number_to_string(byte as f64));
                }
                out.push('}');
                return Ok(true);
            }
            if let Value::Array(items) = v {
                out.push('[');
                for (i, x) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    if !write_json(x, out)? {
                        out.push_str("null");
                    }
                }
                out.push(']');
                return Ok(true);
            }
            // Object: canonical index keys first, then insertion order;
            // undefined-valued keys drop.
            let Some(o) = v.as_object() else {
                out.push_str("{}");
                return Ok(true);
            };
            if let Some(entries) = marker(v, "$utf16obj").and_then(|e| e.as_array()) {
                let mut pairs: Vec<(String, &Value)> = Vec::new();
                for pair in entries {
                    if let Some(arr) = pair.as_array()
                        && arr.len() == 2
                        && let Some(u) = crate::js::string_units(&arr[0])
                    {
                        pairs.push((String::from_utf16_lossy(&u), &arr[1]));
                    }
                }
                // partition canonical-index keys
                let (mut idx, rest): (Vec<_>, Vec<_>) = pairs
                    .into_iter()
                    .partition(|(k, _)| canonical_index(k).is_some());
                // INFALLIBLE: partition kept only keys where this is Some.
                idx.sort_by_key(|(k, _)| canonical_index(k).unwrap());
                let mut first = true;
                out.push('{');
                for (k, val) in idx.into_iter().chain(rest) {
                    let mut tmp = String::new();
                    if !write_json(val, &mut tmp)? {
                        continue;
                    }
                    if !first {
                        out.push(',');
                    }
                    first = false;
                    write_json_string(&k.encode_utf16().collect::<Vec<u16>>(), out);
                    out.push(':');
                    out.push_str(&tmp);
                }
                out.push('}');
                return Ok(true);
            }
            let mut idx_keys: Vec<(u64, String, &Value)> = Vec::new();
            let mut rest: Vec<(String, &Value)> = Vec::new();
            for (k, val) in o.iter() {
                if let Some(idx) = canonical_index(k) {
                    idx_keys.push((idx, k.clone(), val));
                } else {
                    rest.push((k.clone(), val));
                }
            }
            idx_keys.sort_by_key(|(i, _, _)| *i);
            let mut first = true;
            out.push('{');
            for (k, val) in idx_keys.into_iter().map(|(_, k, v)| (k, v)).chain(rest) {
                let mut tmp = String::new();
                if !write_json(val, &mut tmp)? {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                write_json_string(&k.encode_utf16().collect::<Vec<u16>>(), out);
                out.push(':');
                out.push_str(&tmp);
            }
            out.push('}');
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn write_json_string(units: &[u16], out: &mut String) {
    out.push('"');
    for &u in units {
        match u {
            0x22 => out.push_str("\\\""),
            0x5C => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x09 => out.push_str("\\t"),
            0x0A => out.push_str("\\n"),
            0x0C => out.push_str("\\f"),
            0x0D => out.push_str("\\r"),
            0x00..=0x1F => out.push_str(&format!("\\u{:04x}", u)),
            // Lone surrogates are escaped; paired surrogates emit as UTF-8.
            0xD800..=0xDFFF => out.push_str(&format!("\\u{:04x}", u)),
            _ => {
                if let Ok(s) = String::from_utf16(&[u]) {
                    out.push_str(&s);
                } else {
                    out.push_str(&format!("\\u{:04x}", u));
                }
            }
        }
    }
    out.push('"');
}

// ---- private encode helpers ---------------------------------------------------------

fn format_tool_name(name: &Value) -> String {
    let base_units: Vec<u16> = {
        let is_str = js_typeof(name) == "string";
        let units = if is_str {
            crate::js::string_units(name).unwrap_or_default()
        } else {
            Vec::new()
        };
        if is_str && !units.is_empty() {
            units
        } else {
            u16s("tool")
        }
    };
    let base = units_to_string(&base_units);
    if let Some(rest) = base.strip_prefix("mcp__") {
        if let Some(idx) = rest.find("__") {
            let server = if idx == 0 {
                "custom".to_string()
            } else {
                rest[..idx].to_string()
            };
            let tool = {
                let t = &rest[idx + 2..];
                if t.is_empty() {
                    "tool".to_string()
                } else {
                    t.to_string()
                }
            };
            return format!(
                "mcp_{}_{}",
                if server.is_empty() { "custom" } else { &server },
                tool
            );
        }
        let r = if rest.is_empty() { "tool" } else { rest };
        return format!("mcp_custom_{}", r);
    }
    if base.starts_with("mcp_") {
        return base;
    }
    format!("mcp_custom_{}", base)
}

/// Returns (serverName, selectedTool) as Values (selectedTool may be non-string).
fn parse_tool_name(formatted: &Value) -> (String, Value) {
    let is_str = js_typeof(formatted) == "string";
    let units = if is_str {
        crate::js::string_units(formatted).unwrap_or_default()
    } else {
        Vec::new()
    };
    if !is_str || units_index_of(&units, &u16s("mcp_")) != 0 {
        let sel = if js_truthy(formatted) {
            formatted.clone()
        } else {
            Value::String("tool".into())
        };
        return ("custom".to_string(), sel);
    }
    let tail = units_slice(&units, 4, None);
    let idx = units_index_of(&tail, &u16s("_"));
    if idx < 0 {
        let sel = if tail.is_empty() {
            Value::String("tool".into())
        } else {
            value_from_units(tail)
        };
        return ("custom".to_string(), sel);
    }
    let server = units_slice(&tail, 0, Some(idx));
    let sel = units_slice(&tail, idx + 1, None);
    (
        if server.is_empty() {
            "custom".to_string()
        } else {
            units_to_string(&server)
        },
        if sel.is_empty() {
            Value::String("tool".into())
        } else {
            value_from_units(sel)
        },
    )
}

/// `parseToolId(id)` → {toolCallId, modelCallId}; `id.indexOf` throws on
/// non-strings with V8 text.
fn parse_tool_id(id: &Value) -> Result<(Value, Value), String> {
    if js_typeof(id) != "string" {
        return Err("TypeError: id.indexOf is not a function".into());
    }
    let units = crate::js::string_units(id).unwrap_or_default();
    let (a, b) = units_split_first(&units, &u16s("\nmc_"));
    if b.is_empty() && units_index_of(&units, &u16s("\nmc_")) < 0 {
        return Ok((id.clone(), Value::Null));
    }
    Ok((value_from_units(a), value_from_units(b)))
}

fn encode_mcp_result(selected_tool: &Value, result_content: &Value) -> Result<Vec<u8>, String> {
    Ok(concat(&[
        field_bytes(1, WT_LEN, selected_tool)?,
        field_bytes(2, WT_LEN, result_content)?,
    ]))
}

fn field_bytes(field_num: i64, wire_type: i64, value: &Value) -> Result<Vec<u8>, String> {
    let r = encode_field(&Value::from(field_num), &Value::from(wire_type), value)?;
    as_bytes(&r)
}

fn encode_client_side_tool_v2_result(
    tool_call_id: &Value,
    model_call_id: &Value,
    selected_tool: &Value,
    result_content: &Value,
    tool_index: &Value,
) -> Result<Vec<u8>, String> {
    let mut parts = vec![
        field_bytes(1, WT_VARINT, &Value::from(19))?,
        field_bytes(
            28,
            WT_LEN,
            &encode_mcp_result_value(selected_tool, result_content)?,
        )?,
        field_bytes(35, WT_LEN, tool_call_id)?,
    ];
    if js_truthy(model_call_id) {
        parts.push(field_bytes(48, WT_LEN, model_call_id)?);
    }
    let ti = js_to_number(tool_index);
    let ti = if ti > 0.0 { ti } else { 1.0 };
    parts.push(field_bytes(49, WT_VARINT, &Value::from(ti))?);
    Ok(concat(&parts))
}

fn encode_mcp_result_value(selected_tool: &Value, result_content: &Value) -> Result<Value, String> {
    let b = encode_mcp_result(selected_tool, result_content)?;
    Ok(bytes_marker(b))
}

fn encode_mcp_params_for_call(
    tool_name: &Value,
    raw_args: &Value,
    server_name: &Value,
) -> Result<Vec<u8>, String> {
    let tool = concat(&[
        field_bytes(1, WT_LEN, tool_name)?,
        field_bytes(3, WT_LEN, raw_args)?,
        field_bytes(4, WT_LEN, server_name)?,
    ]);
    field_bytes(1, WT_LEN, &bytes_marker(tool))
}

fn encode_client_side_tool_v2_call(
    tool_call_id: &Value,
    tool_name: &Value,
    selected_tool: &Value,
    server_name: &Value,
    raw_args: &Value,
    model_call_id: &Value,
    tool_index: &Value,
) -> Result<Vec<u8>, String> {
    let mut parts = vec![
        field_bytes(1, WT_VARINT, &Value::from(19))?,
        field_bytes(
            27,
            WT_LEN,
            &bytes_marker(encode_mcp_params_for_call(
                selected_tool,
                raw_args,
                server_name,
            )?),
        )?,
        field_bytes(3, WT_LEN, tool_call_id)?,
        field_bytes(9, WT_LEN, tool_name)?,
        field_bytes(10, WT_LEN, raw_args)?,
    ];
    let ti = js_to_number(tool_index);
    let ti = if ti > 0.0 { ti } else { 1.0 };
    parts.push(field_bytes(48, WT_VARINT, &Value::from(ti))?);
    if js_truthy(model_call_id) {
        parts.push(field_bytes(49, WT_LEN, model_call_id)?);
    }
    Ok(concat(&parts))
}

// ---- decode primitives ---------------------------------------------------------------

/// Internal decoded field value.
#[derive(Clone, Debug)]
enum DVal {
    Num(f64),
    Bytes(Vec<u8>, bool), // bool = Buffer (vs Uint8Array)
    Str(Vec<u16>),        // JS string slice (UTF-16 units)
    Arr(Vec<Value>),      // JS array slice
    Null,
}

impl DVal {
    fn to_value(&self) -> Value {
        match self {
            DVal::Num(n) => js_num(*n),
            DVal::Bytes(b, is_buf) => {
                if *is_buf {
                    let mut o = Map::new();
                    o.insert(
                        "$buffer".into(),
                        Value::Array(b.iter().map(|x| Value::from(*x)).collect()),
                    );
                    Value::Object(o)
                } else {
                    bytes_marker(b.clone())
                }
            }
            DVal::Str(units) => crate::js::utf16_string(units),
            DVal::Arr(items) => Value::Array(items.clone()),
            DVal::Null => Value::Null,
        }
    }
}

// ---- generic indexable (JS `.length` / `[i]` / `.slice`) ----------------------
// decodeVarint/decodeField/decodeMessage read `buffer.length`, `buffer[pos]`
// and `buffer.slice(a,b)` directly — no asBytes coercion.

enum Indexable {
    Bytes { data: Vec<u8>, is_buf: bool },
    Str(Vec<u16>),
    Arr(Vec<Value>),
    LenObj(Value), // plain object: element reads via member_get
    NoIdx,         // no usable `.length` → loops never run
}

fn indexable_of(v: &Value) -> Result<Indexable, String> {
    if v.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'length')".into());
    }
    if is_undef(v) {
        return Err("TypeError: Cannot read properties of undefined (reading 'length')".into());
    }
    match js_typeof(v) {
        "string" => Ok(Indexable::Str(
            crate::js::string_units(v).unwrap_or_default(),
        )),
        "object" => {
            if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
                let is_buf = marker(v, "$buffer").is_some();
                Ok(Indexable::Bytes {
                    data: as_bytes(v)?,
                    is_buf,
                })
            } else if let Value::Array(a) = v {
                Ok(Indexable::Arr(a.clone()))
            } else if member_get(v, "length").is_some() {
                Ok(Indexable::LenObj(v.clone()))
            } else {
                Ok(Indexable::NoIdx)
            }
        }
        _ => Ok(Indexable::NoIdx),
    }
}

impl Indexable {
    /// JS `buffer.length` coerced for `<`/`>=` compares (NaN when absent).
    fn length_f64(&self) -> f64 {
        match self {
            Indexable::Bytes { data, .. } => data.len() as f64,
            Indexable::Str(u) => u.len() as f64,
            Indexable::Arr(a) => a.len() as f64,
            Indexable::LenObj(v) => member_get(v, "length")
                .map(js_to_number)
                .unwrap_or(f64::NAN),
            Indexable::NoIdx => f64::NAN,
        }
    }

    /// `buffer[pos]` → ToInt32 for `& 0x7f`/`& 0x80`; missing → 0 (undefined).
    fn elem_bitor(&self, pos: &Value) -> Result<i32, String> {
        match self {
            Indexable::Bytes { data, .. } => Ok(canon_idx(pos)
                .and_then(|i| data.get(i).copied())
                .map(|b| b as i32)
                .unwrap_or(0)),
            Indexable::Str(units) => Ok(canon_idx(pos)
                .and_then(|i| units.get(i).copied())
                .map(|u| to_int32(js_str_to_number(&[u])))
                .unwrap_or(0)),
            Indexable::Arr(items) => match canon_idx(pos) {
                Some(i) => Ok(items.get(i).map(js_bitor_int32).transpose()?.unwrap_or(0)),
                None => Ok(0),
            },
            Indexable::LenObj(v) => {
                let key = js_to_string_units(pos)
                    .map(|u| units_to_string(&u))
                    .unwrap_or_default();
                match member_get(v, &key) {
                    Some(x) => js_bitor_int32(x),
                    None => Ok(0),
                }
            }
            Indexable::NoIdx => Ok(0),
        }
    }

    /// `buffer.slice(begin, end)` → DVal per JS slice semantics.
    fn slice_val(&self, begin: &Value, end: &Value) -> Result<DVal, String> {
        let len = self.length_f64();
        let bi = slice_idx(js_to_number(begin), len);
        let ei = slice_idx(js_to_number(end), len);
        let (bi, ei) = if bi <= ei { (bi, ei) } else { (ei, bi) };
        match self {
            Indexable::Bytes { data, is_buf } => Ok(DVal::Bytes(
                data[bi.min(data.len())..ei.min(data.len())].to_vec(),
                *is_buf,
            )),
            Indexable::Str(units) => Ok(DVal::Str(
                units[bi.min(units.len())..ei.min(units.len())].to_vec(),
            )),
            Indexable::Arr(items) => Ok(DVal::Arr(
                items[bi.min(items.len())..ei.min(items.len())].to_vec(),
            )),
            _ => Err("TypeError: buffer.slice is not a function".into()),
        }
    }
}

/// JS CanonicalNumericIndexString → usize (array/typed-array/string index).
fn canon_idx(v: &Value) -> Option<usize> {
    match js_typeof(v) {
        "number" => {
            let n = js_to_number(v);
            if n == n.trunc() && (0.0..4294967295.0).contains(&n) {
                Some(n as usize)
            } else {
                None
            }
        }
        "string" => {
            let u = crate::js::string_units(v)?;
            if u.is_empty() || u.len() > 10 {
                return None;
            }
            let mut n: usize = 0;
            for (i, &c) in u.iter().enumerate() {
                if !(c >= b'0' as u16 && c <= b'9' as u16) {
                    return None;
                }
                if i == 0 && c == b'0' as u16 && u.len() > 1 {
                    return None;
                }
                n = n * 10 + (c - b'0' as u16) as usize;
            }
            if n < 4294967295 { Some(n) } else { None }
        }
        _ => None,
    }
}

/// ToInt32 for `x & mask` — BigInt mixed with Number throws.
fn js_bitor_int32(v: &Value) -> Result<i32, String> {
    if is_bigint(v) {
        return Err(bigint_mix_err());
    }
    Ok(to_int32(js_to_number(v)))
}

/// JS `+` — string concat when either side stringifies, else numeric add.
fn js_add(a: &Value, b: &Value) -> Result<Value, String> {
    if (is_bigint(a) && !is_bigint(b)) || (is_bigint(b) && !is_bigint(a)) {
        return Err(bigint_mix_err());
    }
    let a_str = js_add_stringish(a);
    let b_str = js_add_stringish(b);
    if a_str || b_str {
        let mut u = js_to_string_units(a).unwrap_or_default();
        u.extend(js_to_string_units(b).unwrap_or_default());
        return Ok(crate::js::utf16_string(&u));
    }
    Ok(js_num(js_to_number(a) + js_to_number(b)))
}

fn js_add_stringish(v: &Value) -> bool {
    match js_typeof(v) {
        "string" => true,
        // JS objects ToPrimitive → string ("[object Object]", dates, etc.);
        // null stays primitive-null (numeric 0 in `+`).
        "object" => !v.is_null(),
        _ => false,
    }
}

/// TypedArray/String/Array `.slice` index coercion (ToIntegerOrInfinity + clamp).
fn slice_idx(x: f64, len: f64) -> usize {
    if x.is_nan() {
        return 0;
    }
    let t = x.trunc();
    let c = if t < 0.0 {
        (len + t).max(0.0)
    } else {
        t.min(len)
    };
    c.max(0.0) as usize
}

/// `decodeVarint(buffer, offset)` → [result, pos]; JS int32 `|`/`<<` semantics.
pub fn decode_varint(buffer: &Value, offset: &Value) -> Result<Value, String> {
    let idx = indexable_of(buffer)?;
    let len = idx.length_f64();
    let mut pos = offset.clone();
    let mut ran = false;
    let mut result: i32 = 0;
    let mut shift: u32 = 0;
    loop {
        // `pos < buffer.length` — relational compare; NaN → false.
        if js_to_number(&pos) < len {
        } else {
            break;
        }
        ran = true;
        let b = idx.elem_bitor(&pos)?;
        result |= (b & 0x7F) << (shift & 31);
        pos = js_add(&pos, &Value::from(1))?;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    // JS `pos` stays the raw offset when the loop never executes.
    let pos_val = if ran { pos } else { offset.clone() };
    Ok(Value::Array(vec![Value::from(result as f64), pos_val]))
}

/// JS number → Value preserving NaN/±Infinity/-0 via the $num marker.
fn js_num(v: f64) -> Value {
    if v.is_nan() {
        let mut o = Map::new();
        o.insert("$num".into(), Value::String("NaN".into()));
        return Value::Object(o);
    }
    if v == f64::INFINITY {
        let mut o = Map::new();
        // recorded-literal: $num marker spelling shared with index.cjs replacer
        o.insert("$num".into(), Value::String("Infinity".into()));
        return Value::Object(o);
    }
    if v == f64::NEG_INFINITY {
        let mut o = Map::new();
        // recorded-literal: $num marker spelling shared with index.cjs replacer
        o.insert("$num".into(), Value::String("-Infinity".into()));
        return Value::Object(o);
    }
    if v == 0.0 && v.is_sign_negative() {
        let mut o = Map::new();
        o.insert("$num".into(), Value::String("-0".into()));
        return Value::Object(o);
    }
    Value::from(v)
}

/// `decodeField(buffer, offset)` internals → (fieldNum|null, wireType, DVal, pos).
fn decode_field_inner(
    buffer: &Value,
    offset: &Value,
) -> Result<(Value, Value, DVal, Value), String> {
    // `offset >= buffer.length` reads `.length` first (null/undefined throw).
    let idx = indexable_of(buffer)?;
    let len = idx.length_f64();
    let offn = js_to_number(offset);
    if offn >= len {
        // NaN on either side → false → falls through like JS.
        if !(offn.is_nan() || len.is_nan()) {
            return Ok((Value::Null, Value::Null, DVal::Null, offset.clone()));
        }
    }
    let dv = decode_varint(buffer, offset)?;
    // INFALLIBLE: decode_varint's Ok value is always a 2-element array.
    let dv_arr = dv.as_array().unwrap();
    let tag = dv_arr[0].as_f64().unwrap_or(0.0);
    let pos1 = dv_arr[1].clone();
    let tag_i = to_int32(tag);
    let field_num = tag_i >> 3;
    let wire_type = tag_i & 0x07;

    let (value, pos): (DVal, Value) = if wire_type == WT_VARINT as i32 {
        let dv2 = decode_varint(buffer, &pos1)?;
        // INFALLIBLE: decode_varint's Ok value is always a 2-element array.
        let a = dv2.as_array().unwrap();
        (DVal::Num(a[0].as_f64().unwrap_or(0.0)), a[1].clone())
    } else if wire_type == WT_LEN as i32 {
        let dv2 = decode_varint(buffer, &pos1)?;
        // INFALLIBLE: decode_varint's Ok value is always a 2-element array.
        let a = dv2.as_array().unwrap();
        let length = a[0].as_f64().unwrap_or(0.0);
        let pos2 = a[1].clone();
        // `pos = pos2 + length` — JS `+` (string concat possible).
        let end = js_add(&pos2, &Value::from(length))?;
        (idx.slice_val(&pos2, &end)?, end)
    } else if wire_type == WT_FIXED64 as i32 {
        let end = js_add(&pos1, &Value::from(8.0))?;
        (idx.slice_val(&pos1, &end)?, end)
    } else if wire_type == WT_FIXED32 as i32 {
        let end = js_add(&pos1, &Value::from(4.0))?;
        (idx.slice_val(&pos1, &end)?, end)
    } else {
        (DVal::Null, pos1)
    };

    Ok((
        js_num(field_num as f64),
        Value::from(wire_type as f64),
        value,
        pos,
    ))
}

/// `decodeField(buffer, offset)` → [fieldNum, wireType, value, pos].
pub fn decode_field(buffer: &Value, offset: &Value) -> Result<Value, String> {
    let (fn_v, wt_v, dval, pos) = decode_field_inner(buffer, offset)?;
    Ok(Value::Array(vec![fn_v, wt_v, dval.to_value(), pos]))
}

/// Ordered decodeMessage fields: fieldNum → [(wireType, value)].
type MsgFields = Vec<(i32, Vec<(i32, DVal)>)>;

/// Internal decodeMessage → ordered map fieldNum → Vec<(wireType, DVal)>.
/// `as_buffer` preserves Buffer-vs-Uint8Array slice types like JS `.slice`.
fn decode_message_inner(data: &[u8]) -> MsgFields {
    decode_message_inner_buf(data, false)
}

fn decode_message_inner_buf(data: &[u8], as_buffer: bool) -> MsgFields {
    let mut fields: Vec<(i32, Vec<(i32, DVal)>)> = Vec::new();
    let mut pos = 0.0f64;
    let len = data.len() as f64;
    while pos < len {
        let buf_val = if as_buffer {
            let mut o = Map::new();
            o.insert(
                "$buffer".into(),
                Value::Array(data.iter().map(|x| Value::from(*x)).collect()),
            );
            Value::Object(o)
        } else {
            bytes_marker(data.to_vec())
        };
        let df = decode_field(&buf_val, &Value::from(pos));
        let Ok(arr) = df else { break };
        // INFALLIBLE: decode_field's Ok value is always an array.
        let a = arr.as_array().unwrap();
        let field_num = a[0].as_f64();
        let Some(fnum) = field_num else { break }; // null fieldNum → break
        if a[0].is_null() {
            break;
        }
        let wire_type = a[1].as_f64().unwrap_or(0.0) as i32;
        let value = match &a[2] {
            Value::Null => DVal::Null,
            v => {
                if let Some(b) = marker(v, "$bytes")
                    .or_else(|| marker(v, "$buffer"))
                    .and_then(|m| m.as_array())
                {
                    let is_buf = marker(v, "$buffer").is_some();
                    DVal::Bytes(
                        b.iter().map(|x| x.as_f64().unwrap_or(0.0) as u8).collect(),
                        is_buf,
                    )
                } else if let Some(n) = crate::js::as_number(v) {
                    DVal::Num(n)
                } else {
                    DVal::Null
                }
            }
        };
        let new_pos = js_num_to_f64(&a[3]).unwrap_or(pos);
        let fnum_i = fnum as i32;
        if let Some(entry) = fields.iter_mut().find(|(k, _)| *k == fnum_i) {
            entry.1.push((wire_type, value));
        } else {
            fields.push((fnum_i, vec![(wire_type, value)]));
        }
        pos = new_pos;
        if pos == f64::INFINITY || pos.is_nan() {
            break;
        }
    }
    fields
}

/// Get first entry's DVal for a field number.
fn field_first(fields: &[(i32, Vec<(i32, DVal)>)], num: i32) -> Option<&DVal> {
    fields
        .iter()
        .find(|(k, _)| *k == num)
        .and_then(|(_, v)| v.first())
        .map(|(_, d)| d)
}

fn field_all(fields: &[(i32, Vec<(i32, DVal)>)], num: i32) -> &[(i32, DVal)] {
    fields
        .iter()
        .find(|(k, _)| *k == num)
        .map(|(_, v)| v.as_slice())
        .unwrap_or(&[])
}

/// Re-interpret a decoded value as the byte stream a nested `decodeMessage`
/// would see. Str/Arr become per-element pseudo-bytes (JS iterates chars /
/// array elements through the same `& 0x7f`/`& 0x80` path). Null throws on
/// `.length` like the JS original.
fn dval_bytes(d: &DVal) -> Result<Vec<u8>, String> {
    match d {
        DVal::Bytes(b, _) => Ok(b.clone()),
        DVal::Str(units) => Ok(units
            .iter()
            .map(|&u| to_int32(js_str_to_number(&[u])) as u8)
            .collect()),
        DVal::Arr(items) => items
            .iter()
            .map(|x| {
                if is_bigint(x) {
                    Err(bigint_mix_err())
                } else {
                    Ok(to_int32(js_to_number(x)) as u8)
                }
            })
            .collect(),
        DVal::Num(_) => Ok(Vec::new()),
        DVal::Null => Err("TypeError: Cannot read properties of null (reading 'length')".into()),
    }
}

/// `new TextDecoder().decode(value)` — only BufferSource values decode;
/// numbers/null throw a TypeError (propagates to the caller's catch).
fn text_of(d: &DVal) -> Result<String, String> {
    match d {
        DVal::Bytes(b, _) => Ok(utf8_decode(b)),
        _ => Err(
            "TypeError: The \"list\" argument must be an instance of SharedArrayBuffer, ArrayBuffer or ArrayBufferView.".into(),
        ),
    }
}

/// `asBytes(value).toString("utf8")` — Buffer.from(number) throws.
fn asbytes_text_of(d: &DVal) -> Result<String, String> {
    Ok(utf8_decode(&dval_as_bytes(d)?))
}

/// Node `Buffer.from` TypeError message (received-value formatting).
fn buf_arg_err(v: &Value) -> String {
    let recv = match js_typeof(v) {
        "object" if v.is_null() => "null".to_string(),
        "undefined" => "undefined".to_string(),
        "number" => format!(
            "type number ({})",
            crate::js::number_to_string(js_to_number(v))
        ),
        "boolean" => format!(
            "type boolean ({})",
            if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            }
        ),
        "bigint" => format!(
            "type bigint ({})",
            marker(v, "$bigint").and_then(|b| b.as_str()).unwrap_or("0")
        ),
        "object" => "an instance of Object".to_string(),
        t => format!("type {}", t),
    };
    format!(
        "TypeError: The first argument must be of type string or an instance of Buffer, ArrayBuffer, or Array or an Array-like Object. Received {}",
        recv
    )
}

/// `asBytes(dval)` — Buffer.from semantics on a decoded field value:
/// falsy → empty; bytes → copy; truthy non-bytes → TypeError.
fn dval_as_bytes(d: &DVal) -> Result<Vec<u8>, String> {
    match d {
        DVal::Bytes(b, _) => Ok(b.clone()),
        DVal::Str(units) => Ok(utf8_bytes(units)),
        DVal::Arr(items) => Ok(items
            .iter()
            .map(|x| {
                let n = js_to_number(x);
                if !n.is_finite() {
                    0u8
                } else {
                    n.trunc().rem_euclid(256.0) as u8
                }
            })
            .collect()),
        DVal::Num(n) => {
            if *n == 0.0 || n.is_nan() {
                Ok(Vec::new())
            } else {
                Err(buf_arg_err_num(*n))
            }
        }
        DVal::Null => Ok(Vec::new()),
    }
}

fn buf_arg_err_num(n: f64) -> String {
    format!(
        "TypeError: The first argument must be of type string or an instance of Buffer, ArrayBuffer, or Array or an Array-like Object. Received type number ({})",
        crate::js::number_to_string(n)
    )
}

/// Strict `Buffer.from(value)` for the catch-path base64 (no `!value` guard).
fn strict_bytes_from(v: &Value) -> Result<Vec<u8>, String> {
    match js_typeof(v) {
        "string" => Ok(utf8_bytes(&crate::js::string_units(v).unwrap_or_default())),
        "object" => {
            if let Some(b) = marker(v, "$bytes").or_else(|| marker(v, "$buffer")) {
                return Ok(b
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|x| {
                                let n = js_to_number(x);
                                if !n.is_finite() {
                                    0u8
                                } else {
                                    n.trunc().rem_euclid(256.0) as u8
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default());
            }
            if let Value::Array(items) = v {
                return Ok(items
                    .iter()
                    .map(|x| {
                        let n = js_to_number(x);
                        if !n.is_finite() {
                            0u8
                        } else {
                            n.trunc().rem_euclid(256.0) as u8
                        }
                    })
                    .collect());
            }
            Err(buf_arg_err(v))
        }
        _ => Err(buf_arg_err(v)),
    }
}

/// JS `decodeMessage(data)` on the raw argument — generic `.length`/`[i]`/
/// `.slice` semantics (strings/arrays/plain objects included).
fn decode_message_generic(data: &Value) -> Result<MsgFields, String> {
    let idx = indexable_of(data)?;
    let len = idx.length_f64();
    let mut fields: Vec<(i32, Vec<(i32, DVal)>)> = Vec::new();
    let mut pos = Value::from(0.0);
    // Faithful to orig: a regressing pos non-terminates identically.
    while js_to_number(&pos) < len {
        let (fn_v, wt_v, dval, new_pos) = decode_field_inner(data, &pos)?;
        if fn_v.is_null() {
            break;
        }
        let fnum_i = js_to_number(&fn_v) as i32;
        let wt_i = js_to_number(&wt_v) as i32;
        if let Some(entry) = fields.iter_mut().find(|(k, _)| *k == fnum_i) {
            entry.1.push((wt_i, dval));
        } else {
            fields.push((fnum_i, vec![(wt_i, dval)]));
        }
        pos = new_pos;
    }
    Ok(fields)
}

fn js_num_to_f64(v: &Value) -> Option<f64> {
    if let Some(n) = v.as_f64() {
        return Some(n);
    }
    marker(v, "$num")
        .and_then(|m| m.as_str())
        .and_then(|t| match t {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            "-0" => Some(-0.0),
            _ => t.parse::<f64>().ok(),
        })
}

/// `decodeMessage(data)` → JS Map fieldNum → [{wireType, value}].
/// JS iterates `data` directly (no asBytes): nullish throws on `.length`,
/// numbers/booleans/plain objects yield an empty Map.
pub fn decode_message(data: &Value) -> Result<Value, String> {
    let fields = decode_message_generic(data)?;
    let mut entries: Vec<Value> = Vec::new();
    for (fnum, list) in fields {
        let items: Vec<Value> = list
            .iter()
            .map(|(wt, d)| {
                let mut o = Map::new();
                o.insert("wireType".into(), Value::from(*wt as f64));
                o.insert("value".into(), d.to_value());
                Value::Object(o)
            })
            .collect();
        entries.push(Value::Array(vec![
            Value::from(fnum as f64),
            Value::Array(items),
        ]));
    }
    let mut o = Map::new();
    o.insert("$map".into(), Value::Array(entries));
    Ok(Value::Object(o))
}

// ---- response extraction ---------------------------------------------------------------

const FIELD_TOOL_CALL: i32 = 1;
const FIELD_RESPONSE: i32 = 2;
const FIELD_TOOL_ID: i32 = 3;
const FIELD_TOOL_NAME: i32 = 9;
const FIELD_TOOL_RAW_ARGS: i32 = 10;
const FIELD_TOOL_IS_LAST: i32 = 11;
const FIELD_TOOL_MCP_PARAMS: i32 = 27;
const FIELD_MCP_TOOLS_LIST: i32 = 1;
const FIELD_MCP_NESTED_NAME: i32 = 1;
const FIELD_MCP_NESTED_PARAMS: i32 = 3;
const FIELD_RESPONSE_TEXT: i32 = 1;
const FIELD_THINKING: i32 = 25;
const FIELD_THINKING_TEXT: i32 = 1;

fn extract_tool_call(data: &[u8]) -> Result<Option<Value>, String> {
    let fields = decode_message_inner(data);
    let mut tool_call_id = String::new();
    let mut tool_name = String::new();
    let mut raw_args = String::new();
    let mut is_last = false;

    if let Some(d) = field_first(&fields, FIELD_TOOL_ID) {
        let full = text_of(d)?;
        tool_call_id = full.split('\n').next().unwrap_or("").to_string();
    }
    if let Some(d) = field_first(&fields, FIELD_TOOL_NAME) {
        tool_name = text_of(d)?;
    }
    if let Some(d) = field_first(&fields, FIELD_TOOL_IS_LAST) {
        is_last = match d {
            DVal::Num(n) => *n != 0.0,
            _ => true,
        };
    }
    if let Some(d) = field_first(&fields, FIELD_TOOL_MCP_PARAMS) {
        // Inner try/catch in JS swallows decode/TextDecoder errors here.
        let mcp = (|| -> Result<(), String> {
            let inner = decode_message_inner(&dval_bytes(d)?);
            if let Some(tl) = field_first(&inner, FIELD_MCP_TOOLS_LIST) {
                let tool = decode_message_inner(&dval_bytes(tl)?);
                if let Some(n) = field_first(&tool, FIELD_MCP_NESTED_NAME) {
                    tool_name = text_of(n)?;
                }
                if let Some(pr) = field_first(&tool, FIELD_MCP_NESTED_PARAMS) {
                    raw_args = text_of(pr)?;
                }
            }
            Ok(())
        })();
        let _ = mcp;
    }
    if raw_args.is_empty()
        && let Some(d) = field_first(&fields, FIELD_TOOL_RAW_ARGS)
    {
        raw_args = text_of(d)?;
    }
    if !tool_call_id.is_empty() && !tool_name.is_empty() {
        let mut fn_obj = Map::new();
        fn_obj.insert("name".into(), Value::String(tool_name));
        fn_obj.insert(
            "arguments".into(),
            Value::String(if raw_args.is_empty() {
                "{}".into()
            } else {
                raw_args
            }),
        );
        let mut f = Map::new();
        f.insert("id".into(), Value::String(tool_call_id));
        f.insert("type".into(), Value::String("function".into()));
        f.insert("function".into(), Value::Object(fn_obj));
        f.insert("isLast".into(), Value::Bool(is_last));
        return Ok(Some(Value::Object(f)));
    }
    Ok(None)
}

fn extract_text_and_thinking(data: &[u8]) -> Result<(Option<String>, Option<String>), String> {
    let fields = decode_message_inner(data);
    let mut text = None;
    let mut thinking = None;
    if let Some(d) = field_first(&fields, FIELD_RESPONSE_TEXT) {
        text = Some(text_of(d)?);
    }
    if let Some(d) = field_first(&fields, FIELD_THINKING) {
        // Inner try/catch in JS swallows errors here.
        let inner = (|| -> Option<String> {
            let m = decode_message_inner(&dval_bytes(d).ok()?);
            field_first(&m, FIELD_THINKING_TEXT).and_then(|t| text_of(t).ok())
        })();
        thinking = inner;
    }
    Ok((text, thinking))
}

/// `extractTextFromResponse(payload)`.
pub fn extract_text_from_response(payload: &Value) -> Result<Value, String> {
    let result = (|| -> Result<Value, String> {
        let fields = decode_message_generic(payload)?;

        if let Some(d) = field_first(&fields, FIELD_TOOL_CALL) {
            // extractToolCall(decodeMessage(value)) — Null value throws on .length.
            if matches!(d, DVal::Null) {
                return Err("TypeError: Cannot read properties of null (reading 'length')".into());
            }
            if let Some(tc) = extract_tool_call(&dval_bytes(d)?)? {
                let mut o = Map::new();
                o.insert("text".into(), Value::Null);
                o.insert("error".into(), Value::Null);
                o.insert("toolCall".into(), tc);
                o.insert("thinking".into(), Value::Null);
                return Ok(Value::Object(o));
            }
        }
        if let Some(d) = field_first(&fields, FIELD_RESPONSE) {
            if matches!(d, DVal::Null) {
                return Err("TypeError: Cannot read properties of null (reading 'length')".into());
            }
            let (text, thinking) = extract_text_and_thinking(&dval_bytes(d)?)?;
            // JS: `if (text || thinking)` — empty strings are falsy.
            let text_truthy = text.as_deref().is_some_and(|t| !t.is_empty());
            let thinking_truthy = thinking.as_deref().is_some_and(|t| !t.is_empty());
            if text_truthy || thinking_truthy {
                let mut o = Map::new();
                o.insert(
                    "text".into(),
                    text.map(Value::String).unwrap_or(Value::Null),
                );
                o.insert("error".into(), Value::Null);
                o.insert("toolCall".into(), Value::Null);
                o.insert(
                    "thinking".into(),
                    thinking.map(Value::String).unwrap_or(Value::Null),
                );
                return Ok(Value::Object(o));
            }
        }
        let mut o = Map::new();
        o.insert("text".into(), Value::Null);
        o.insert("error".into(), Value::Null);
        o.insert("toolCall".into(), Value::Null);
        o.insert("thinking".into(), Value::Null);
        Ok(Value::Object(o))
    })();

    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            // catch: raw = Buffer.from(payload).toString("base64") — a second
            // failure here propagates (no outer catch in JS).
            let bytes = strict_bytes_from(payload)?;
            let msg = e
                .strip_prefix("TypeError [ERR_INVALID_ARG_TYPE]: ")
                .or_else(|| e.strip_prefix("TypeError: "))
                .or_else(|| e.strip_prefix("RangeError [ERR_OUT_OF_RANGE]: "))
                .unwrap_or(&e)
                .to_string();
            let mut o = Map::new();
            o.insert("text".into(), Value::Null);
            o.insert("error".into(), Value::Null);
            o.insert("toolCall".into(), Value::Null);
            o.insert("thinking".into(), Value::Null);
            o.insert("raw".into(), Value::String(b64_encode(&bytes)));
            o.insert("decodeError".into(), Value::String(msg));
            Ok(Value::Object(o))
        }
    }
}

// ---- message / tool builders -------------------------------------------------------------

fn concat_fields(parts: Vec<Vec<u8>>) -> Vec<u8> {
    concat(&parts)
}

/// `encodeToolResult(toolResult)`.
pub fn encode_tool_result(tool_result: &Value) -> Result<Value, String> {
    if is_nullish(tool_result) {
        let recv = if tool_result.is_null() {
            "null"
        } else {
            "undefined"
        };
        return Err(format!(
            "TypeError: Cannot read properties of {} (reading 'tool_name')",
            recv
        ));
    }
    let original_name = js_or(
        js_or(prop(tool_result, "tool_name"), prop(tool_result, "name")),
        &Value::String("".into()),
    )
    .clone();
    let tool_name = format_tool_name(&original_name);
    let raw_args = js_or(prop(tool_result, "raw_args"), &Value::String("{}".into())).clone();
    let result_content = js_or(
        js_or(
            prop(tool_result, "result_content"),
            prop(tool_result, "result"),
        ),
        &Value::String("".into()),
    )
    .clone();
    let call_id_arg = js_or(prop(tool_result, "tool_call_id"), &Value::String("".into())).clone();
    let (tool_call_id, model_call_id) = parse_tool_id(&call_id_arg)?;
    let tool_index = js_or(
        js_or(prop(tool_result, "tool_index"), prop(tool_result, "index")),
        &Value::from(1),
    )
    .clone();

    let (server_name, selected_tool) = parse_tool_name(&Value::String(tool_name.clone()));

    // `toolIndex > 0 ? toolIndex : 1` feeds encodeVarint — a positive BigInt throws.
    if is_bigint(&tool_index) && js_to_number(&tool_index) > 0.0 {
        return Err(bigint_mix_err());
    }
    let ti = js_to_number(&tool_index);
    let ti_v = if ti > 0.0 { ti } else { 1.0 };

    let mut parts: Vec<Vec<u8>> = vec![
        field_bytes(1, WT_LEN, &tool_call_id)?,
        field_bytes(2, WT_LEN, &Value::String(tool_name.clone()))?,
        field_bytes(3, WT_VARINT, &Value::from(ti_v))?,
    ];
    if js_truthy(&model_call_id) {
        parts.push(field_bytes(12, WT_LEN, &model_call_id)?);
    }
    parts.push(field_bytes(5, WT_LEN, &raw_args)?);
    let cv2r = encode_client_side_tool_v2_result(
        &tool_call_id,
        &model_call_id,
        &selected_tool,
        &result_content,
        &tool_index,
    )?;
    parts.push(field_bytes(8, WT_LEN, &bytes_marker(cv2r))?);
    let cv2c = encode_client_side_tool_v2_call(
        &tool_call_id,
        &Value::String(tool_name),
        &selected_tool,
        &Value::String(server_name),
        &raw_args,
        &model_call_id,
        &tool_index,
    )?;
    parts.push(field_bytes(11, WT_LEN, &bytes_marker(cv2c))?);
    Ok(bytes_marker(concat_fields(parts)))
}

/// `encodeMessage(content, role, messageId, chatModeEnum, isLast, hasTools, toolResults, serverBubbleId)`.
#[allow(clippy::too_many_arguments)]
pub fn encode_message(
    content: &Value,
    role: &Value,
    message_id: &Value,
    _chat_mode_enum: &Value,
    is_last: &Value,
    has_tools: &Value,
    tool_results: &Value,
    server_bubble_id: &Value,
) -> Result<Value, String> {
    // hasToolResults = toolResults.length > 0 — null/undefined throw on `.length`
    // (undefined already defaulted to [] by the JS signature).
    let has_tool_results = if crate::js::is_undefined(tool_results) {
        false
    } else if tool_results.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'length')".into());
    } else {
        js_len(tool_results) > 0.0
    };
    if is_bigint(role) {
        return Err(bigint_mix_err());
    }
    let mut parts: Vec<Vec<u8>> = vec![
        field_bytes(1, WT_LEN, content)?,
        field_bytes(2, WT_VARINT, &Value::from(js_to_number(role)))?,
        field_bytes(13, WT_LEN, message_id)?,
    ];
    if js_truthy(server_bubble_id) {
        parts.push(field_bytes(32, WT_LEN, server_bubble_id)?);
    }
    if has_tool_results {
        let Value::Array(items) = tool_results else {
            return Err("TypeError: toolResults.map is not a function".into());
        };
        for tr in items {
            let enc = encode_tool_result(tr)?;
            parts.push(field_bytes(18, WT_LEN, &enc)?);
        }
    }
    let ht = js_truthy(has_tools);
    parts.push(field_bytes(
        29,
        WT_VARINT,
        &Value::from(if ht { 1.0 } else { 0.0 }),
    )?);
    parts.push(field_bytes(
        47,
        WT_VARINT,
        &Value::from(if ht { 2.0 } else { 1.0 }),
    )?);
    if js_truthy(is_last) && ht {
        let v = encode_varint(&Value::from(1))?;
        parts.push(field_bytes(51, WT_LEN, &v)?);
    }
    Ok(bytes_marker(concat_fields(parts)))
}

/// `encodeInstruction(text)`.
pub fn encode_instruction(text: &Value) -> Result<Value, String> {
    if js_truthy(text) {
        field_bytes_value(1, WT_LEN, text)
    } else {
        Ok(bytes_marker(Vec::new()))
    }
}

fn field_bytes_value(field_num: i64, wire_type: i64, value: &Value) -> Result<Value, String> {
    Ok(bytes_marker(field_bytes(field_num, wire_type, value)?))
}

/// `encodeModel(modelName)`.
pub fn encode_model(model_name: &Value) -> Result<Value, String> {
    Ok(bytes_marker(concat(&[
        field_bytes(1, WT_LEN, model_name)?,
        field_bytes(4, WT_LEN, &bytes_marker(Vec::new()))?,
    ])))
}

/// `encodeCursorSetting()` — fixed payload.
pub fn encode_cursor_setting() -> Result<Value, String> {
    let unknown6 = concat(&[
        field_bytes(1, WT_LEN, &bytes_marker(Vec::new()))?,
        field_bytes(2, WT_LEN, &bytes_marker(Vec::new()))?,
    ]);
    Ok(bytes_marker(concat(&[
        field_bytes(1, WT_LEN, &Value::String("cursor\\aisettings".into()))?,
        field_bytes(3, WT_LEN, &bytes_marker(Vec::new()))?,
        field_bytes(6, WT_LEN, &bytes_marker(unknown6))?,
        field_bytes(8, WT_VARINT, &Value::from(1))?,
        field_bytes(9, WT_VARINT, &Value::from(1))?,
    ])))
}

/// `encodeMessageId(messageId, role, summaryId)`.
pub fn encode_message_id(
    message_id: &Value,
    role: &Value,
    summary_id: &Value,
) -> Result<Value, String> {
    if is_bigint(role) {
        return Err(bigint_mix_err());
    }
    let mut parts = vec![field_bytes(1, WT_LEN, message_id)?];
    if js_truthy(summary_id) {
        parts.push(field_bytes(2, WT_LEN, summary_id)?);
    }
    parts.push(field_bytes(3, WT_VARINT, &Value::from(js_to_number(role)))?);
    Ok(bytes_marker(concat(&parts)))
}

/// `encodeMcpTool(tool)`.
pub fn encode_mcp_tool(tool: &Value) -> Result<Value, String> {
    // `tool.function?.name` — `tool.function` itself throws on null/undefined.
    if is_nullish(tool) {
        let recv = if tool.is_null() { "null" } else { "undefined" };
        return Err(format!(
            "TypeError: Cannot read properties of {} (reading 'function')",
            recv
        ));
    }
    let func = member_get(tool, "function");
    let tool_name = {
        let a = func.and_then(|f| member_get(f, "name"));
        let b = member_get(tool, "name");
        pick_or_empty(a, b)
    };
    let tool_desc = {
        let a = func.and_then(|f| member_get(f, "description"));
        let b = member_get(tool, "description");
        pick_or_empty(a, b)
    };
    let input_schema = {
        let a = func.and_then(|f| member_get(f, "parameters"));
        let c = member_get(tool, "input_schema");
        chain_or(a, c)
    };

    let name_v = js_or(&tool_name, &Value::String("".into())).clone();
    let desc_v = js_or(&tool_desc, &Value::String("".into())).clone();
    let mut parts: Vec<Vec<u8>> = Vec::new();
    if js_truthy(&name_v) {
        parts.push(field_bytes(1, WT_LEN, &name_v)?);
    }
    if js_truthy(&desc_v) {
        parts.push(field_bytes(2, WT_LEN, &desc_v)?);
    }
    // Object.keys(inputSchema).length > 0 → JSON.stringify(inputSchema)
    if object_keys_len(&input_schema) > 0 {
        let json = js_json_stringify(&input_schema)?.unwrap_or_default();
        parts.push(field_bytes(3, WT_LEN, &Value::String(json))?);
    }
    parts.push(field_bytes(4, WT_LEN, &Value::String("custom".into()))?);
    Ok(bytes_marker(concat(&parts)))
}

fn pick_or_empty<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Value {
    // `fn.name || tool?.name || ""`
    for c in [a, b] {
        if let Some(v) = c
            && js_truthy(v)
        {
            return v.clone();
        }
    }
    Value::String("".into())
}

fn chain_or<'a>(a: Option<&'a Value>, c: Option<&'a Value>) -> Value {
    for v in [a, c].into_iter().flatten() {
        if js_truthy(v) {
            return v.clone();
        }
    }
    Value::Object(Map::new())
}

/// JS `v.length` — arrays/strings have intrinsic length; objects read the
/// `length` property; everything else → undefined → NaN.
fn js_len(v: &Value) -> f64 {
    if let Value::Array(a) = v {
        return a.len() as f64;
    }
    if let Some(u) = crate::js::string_units(v) {
        return u.len() as f64;
    }
    member_get(v, "length")
        .and_then(crate::js::as_number)
        .unwrap_or(f64::NAN)
}

fn object_keys_len(v: &Value) -> usize {
    match js_typeof(v) {
        "string" => crate::js::string_units(v).map(|u| u.len()).unwrap_or(0),
        "object" if !v.is_null() => {
            // Codec markers model non-plain objects: Map/Set/Date have no own
            // enumerable keys; typed arrays expose index keys.
            if marker(v, "$map").is_some()
                || marker(v, "$set").is_some()
                || marker(v, "$date").is_some()
            {
                return 0;
            }
            if let Some(b) = marker(v, "$bytes")
                .or_else(|| marker(v, "$buffer"))
                .and_then(|x| x.as_array())
            {
                return b.len();
            }
            if let Value::Object(o) = v {
                if marker(v, "$utf16obj").is_some() {
                    return marker(v, "$utf16obj")
                        .and_then(|e| e.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0);
                }
                o.len()
            } else if let Value::Array(a) = v {
                a.len()
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// `buildToolResultRequest(toolResult)`.
pub fn build_tool_result_request(tool_result: &Value) -> Result<Value, String> {
    if is_nullish(tool_result) {
        let recv = if tool_result.is_null() {
            "null"
        } else {
            "undefined"
        };
        return Err(format!(
            "TypeError: Cannot read properties of {} (reading 'tool_call_id')",
            recv
        ));
    }
    let call_id_arg = js_or(prop(tool_result, "tool_call_id"), &Value::String("".into())).clone();
    let (tool_call_id, model_call_id) = parse_tool_id(&call_id_arg)?;
    let raw_name = js_or(prop(tool_result, "tool_name"), &Value::String("".into())).clone();
    let result_content = js_or(
        prop(tool_result, "result_content"),
        &Value::String("".into()),
    )
    .clone();

    let selected_tool = if js_typeof(&raw_name) != "string" {
        return Err("TypeError: rawName.startsWith is not a function".into());
    } else {
        let units = crate::js::string_units(&raw_name).unwrap_or_default();
        if units_index_of(&units, &u16s("mcp_custom_")) == 0 {
            value_from_units(units_slice(&units, 11, None))
        } else if units_index_of(&units, &u16s("mcp_")) == 0 {
            value_from_units(units_slice(&units, 4, None))
        } else {
            raw_name.clone()
        }
    };

    let mut cv2_parts: Vec<Vec<u8>> = vec![
        field_bytes(1, WT_VARINT, &Value::from(19))?,
        field_bytes(
            28,
            WT_LEN,
            &encode_mcp_result_value(&selected_tool, &result_content)?,
        )?,
        field_bytes(35, WT_LEN, &tool_call_id)?,
    ];
    if js_truthy(&model_call_id) {
        cv2_parts.push(field_bytes(48, WT_LEN, &model_call_id)?);
    }
    let cv2_result = concat(&cv2_parts);
    // StreamUnifiedChatRequestWithTools: field 2 = client_side_tool_v2_result
    Ok(bytes_marker(field_bytes(
        2,
        WT_LEN,
        &bytes_marker(cv2_result),
    )?))
}

// ---- agent values ---------------------------------------------------------------------

const PB_NULL: i32 = 1;
const PB_NUMBER: i32 = 2;
const PB_STRING: i32 = 3;
const PB_BOOL: i32 = 4;
const PB_STRUCT: i32 = 5;
const PB_LIST: i32 = 6;

/// `encodeAgentValue(value)` — google.protobuf.Value body.
pub fn encode_agent_value(value: &Value) -> Result<Value, String> {
    if is_nullish(value) {
        return Ok(bytes_marker(field_bytes(
            PB_NULL as i64,
            WT_VARINT,
            &Value::from(0),
        )?));
    }
    match js_typeof(value) {
        "boolean" => Ok(bytes_marker(field_bytes(
            PB_BOOL as i64,
            WT_VARINT,
            &Value::from(if matches!(value, Value::Bool(true)) {
                1
            } else {
                0
            }),
        )?)),
        "number" => Ok(bytes_marker(field_bytes(
            PB_NUMBER as i64,
            WT_FIXED64,
            value,
        )?)),
        "string" => Ok(bytes_marker(field_bytes(PB_STRING as i64, WT_LEN, value)?)),
        "object" => {
            if let Value::Array(items) = value {
                let mut parts: Vec<Vec<u8>> = Vec::new();
                for item in items {
                    let enc = encode_agent_value(item)?;
                    parts.push(field_bytes(1, WT_LEN, &enc)?);
                }
                let inner = concat(&parts);
                return Ok(bytes_marker(field_bytes(
                    PB_LIST as i64,
                    WT_LEN,
                    &bytes_marker(inner),
                )?));
            }
            // Struct: Object.entries order (canonical index keys first).
            // Marker objects: Map/Set/Date → no own enumerable keys;
            // typed arrays → index keys; $utf16obj → unit-key entries.
            let mut idx_keys: Vec<(u64, String, Value)> = Vec::new();
            let mut rest: Vec<(String, Value)> = Vec::new();
            let mut push_entry = |k: String, val: &Value| {
                if let Some(idx) = canonical_index(&k) {
                    idx_keys.push((idx, k, val.clone()));
                } else {
                    rest.push((k, val.clone()));
                }
            };
            if marker(value, "$map").is_some()
                || marker(value, "$set").is_some()
                || marker(value, "$date").is_some()
            {
                // no own enumerable keys
            } else if let Some(bytes) = marker(value, "$bytes")
                .or_else(|| marker(value, "$buffer"))
                .and_then(|b| b.as_array())
            {
                for (i, b) in bytes.iter().enumerate() {
                    push_entry(i.to_string(), b);
                }
            } else if let Some(entries) = marker(value, "$utf16obj").and_then(|e| e.as_array()) {
                for pair in entries {
                    if let Some(arr) = pair.as_array()
                        && arr.len() == 2
                        && let Some(u) = crate::js::string_units(&arr[0])
                    {
                        push_entry(String::from_utf16_lossy(&u), &arr[1]);
                    }
                }
            } else if let Value::Object(o) = value {
                for (k, val) in o.iter() {
                    push_entry(k.clone(), val);
                }
            }
            idx_keys.sort_by_key(|(i, _, _)| *i);
            let mut parts: Vec<Vec<u8>> = Vec::new();
            for (k, val) in idx_keys.into_iter().map(|(_, k, v)| (k, v)).chain(rest) {
                let key_b = field_bytes(1, WT_LEN, &Value::String(k.clone()))?;
                let val_enc = encode_agent_value(&val)?;
                let val_b = field_bytes(2, WT_LEN, &val_enc)?;
                let entry = concat(&[key_b, val_b]);
                parts.push(field_bytes(1, WT_LEN, &bytes_marker(entry))?);
            }
            let inner = concat(&parts);
            Ok(bytes_marker(field_bytes(
                PB_STRUCT as i64,
                WT_LEN,
                &bytes_marker(inner),
            )?))
        }
        _ => {
            // String(value) fallback for bigint/symbol-ish
            let s = js_to_string_units(value).unwrap_or_default();
            Ok(bytes_marker(field_bytes(
                PB_STRING as i64,
                WT_LEN,
                &value_from_units(s),
            )?))
        }
    }
}

fn read_double_le(bytes: &[u8]) -> Result<f64, String> {
    if bytes.len() < 8 {
        return Err("RangeError: Attempt to access memory outside buffer bounds".into());
    }
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&bytes[..8]);
    Ok(f64::from_le_bytes(buf))
}

/// `decodeAgentValue(bytes)`.
pub fn decode_agent_value(bytes: &Value) -> Result<Value, String> {
    let b = as_bytes(bytes)?;
    decode_agent_value_fields(&b)
}

fn decode_agent_value_fields(b: &[u8]) -> Result<Value, String> {
    let fields = decode_message_inner(b);
    if field_first(&fields, PB_NULL).is_some() {
        return Ok(Value::Null);
    }
    if let Some(d) = field_first(&fields, PB_BOOL) {
        return Ok(Value::Bool(match d {
            DVal::Num(n) => *n != 0.0,
            _ => true,
        }));
    }
    if let Some(d) = field_first(&fields, PB_NUMBER) {
        // asBytes(value).readDoubleLE(0) — truthy numbers throw via Buffer.from.
        return Ok(js_num(read_double_le(&dval_as_bytes(d)?)?));
    }
    if let Some(d) = field_first(&fields, PB_STRING) {
        return Ok(Value::String(asbytes_text_of(d)?));
    }
    if let Some(d) = field_first(&fields, PB_STRUCT) {
        let mut result = Map::new();
        let inner = decode_message_inner(&dval_as_bytes(d)?);
        for entry in field_all(&inner, 1) {
            let pair = decode_message_inner(&dval_bytes(&entry.1)?);
            let key = field_first(&pair, 1)
                .map(asbytes_text_of)
                .transpose()?
                .unwrap_or_default();
            if !key.is_empty() {
                let val = match field_first(&pair, 2) {
                    Some(v) => decode_agent_value_dval(v)?,
                    None => Value::Null,
                };
                result.insert(key, val);
            }
        }
        return Ok(Value::Object(result));
    }
    if let Some(d) = field_first(&fields, PB_LIST) {
        let inner = decode_message_inner(&dval_as_bytes(d)?);
        let mut out = Vec::new();
        for item in field_all(&inner, 1) {
            out.push(decode_agent_value_dval(&item.1)?);
        }
        return Ok(Value::Array(out));
    }
    Ok(Value::Null)
}

/// `decodeAgentValue(entry.value)` where `entry.value` is a raw decoded field
/// value (number for VARINT wire, Uint8Array for LEN, null otherwise).
fn decode_agent_value_dval(d: &DVal) -> Result<Value, String> {
    match d {
        DVal::Bytes(b, _) => decode_agent_value_fields(b),
        DVal::Str(_) | DVal::Arr(_) => decode_agent_value_fields(&dval_bytes(d)?),
        DVal::Num(n) => {
            if *n == 0.0 || n.is_nan() {
                decode_agent_value_fields(&[])
            } else {
                Err(buf_arg_err_num(*n))
            }
        }
        DVal::Null => decode_agent_value_fields(&[]),
    }
}

// ---- MCP tool definitions ---------------------------------------------------------------

fn tool_name_and_schema(tool: &Value) -> (Value, Value, Value) {
    let func = member_get(tool, "function");
    let fn_or_tool = func.filter(|f| js_truthy(f)).unwrap_or(tool);
    let name = {
        let a = member_get(fn_or_tool, "name");
        let b = member_get(tool, "name");
        pick_or_empty(a, b)
    };
    let description = {
        let a = member_get(fn_or_tool, "description");
        let b = member_get(tool, "description");
        pick_or_empty(a, b)
    };
    let schema = {
        let a = member_get(fn_or_tool, "parameters");
        let b = member_get(tool, "parameters");
        let c = member_get(tool, "inputSchema");
        let d = member_get(tool, "input_schema");
        let mut v = Value::Object(Map::new());
        for cand in [a, b, c, d].into_iter().flatten() {
            if js_truthy(cand) {
                v = cand.clone();
                break;
            }
        }
        v
    };
    (name, description, schema)
}

/// `encodeMcpToolDefinition(tool)`.
pub fn encode_mcp_tool_definition(tool: &Value) -> Result<Value, String> {
    let (name, description, schema) = tool_name_and_schema(tool);
    let schema_enc = encode_agent_value(&schema)?;
    Ok(bytes_marker(concat(&[
        field_bytes(1, WT_LEN, &name)?,
        field_bytes(2, WT_LEN, &description)?,
        field_bytes(3, WT_LEN, &schema_enc)?,
        field_bytes(4, WT_LEN, &Value::String("9router".into()))?,
        field_bytes(5, WT_LEN, &name)?,
    ])))
}

/// `encodeMcpTools(tools)`.
pub fn encode_mcp_tools(tools: &Value) -> Result<Value, String> {
    // JS `!(tools.length > 0)` — NaN length → true.
    let tl = js_len(tools);
    if tl <= 0.0 || tl.is_nan() {
        return Ok(bytes_marker(Vec::new()));
    }
    let Value::Array(items) = tools else {
        return Err("TypeError: tools.map is not a function".into());
    };
    let mut parts: Vec<Vec<u8>> = Vec::new();
    for t in items {
        let def = encode_mcp_tool_definition(t)?;
        parts.push(field_bytes(1, WT_LEN, &def)?);
    }
    Ok(bytes_marker(concat(&parts)))
}

const MCP_ARGS_NAME: i32 = 1;
const MCP_ARGS_ENTRY: i32 = 2;
const MCP_ARGS_CALL_ID: i32 = 3;
const MCP_ARGS_TOOL_NAME: i32 = 5;

/// `decodeMcpArgs(bytes)`.
pub fn decode_mcp_args(bytes: &Value) -> Result<Value, String> {
    let b = as_bytes(bytes)?;
    let msg = decode_message_inner(&b);
    let mut args = Map::new();
    for entry in field_all(&msg, MCP_ARGS_ENTRY) {
        let pair = decode_message_inner(&dval_bytes(&entry.1)?);
        let key = field_first(&pair, 1)
            .map(asbytes_text_of)
            .transpose()?
            .unwrap_or_default();
        if !key.is_empty() {
            let val = match field_first(&pair, 2) {
                Some(v) => decode_agent_value_dval(v)?,
                None => Value::Null,
            };
            args.insert(key, val);
        }
    }
    let read = |field: i32| -> Result<String, String> {
        match field_first(&msg, field) {
            Some(d) => Ok(utf8_decode(&dval_as_bytes(d)?)),
            None => Ok(String::new()),
        }
    };
    let mut o = Map::new();
    o.insert("name".into(), Value::String(read(MCP_ARGS_NAME)?));
    o.insert("toolCallId".into(), Value::String(read(MCP_ARGS_CALL_ID)?));
    o.insert("toolName".into(), Value::String(read(MCP_ARGS_TOOL_NAME)?));
    o.insert("args".into(), Value::Object(args));
    Ok(Value::Object(o))
}

// ---- MCP result encoding -----------------------------------------------------------------

fn encode_mcp_image_item(image: &Value) -> Result<Vec<u8>, String> {
    let data = {
        let d = member_get(image, "data");
        if let Some(v) = d
            && js_truthy(v)
        {
            v.clone()
        } else if js_truthy(image) {
            image.clone()
        } else {
            bytes_marker(Vec::new())
        }
    };
    let mime = js_or(
        member_get(image, "mimeType").unwrap_or(&Value::Null),
        &Value::String("application/octet-stream".into()),
    )
    .clone();
    // MCS_CONTENT(1) LEN → MCC_IMAGE(2) LEN → [MIC_DATA(1) LEN data, MIC_MIME(2) LEN mime]
    let inner = concat(&[
        field_bytes(1, WT_LEN, &data)?,
        field_bytes(2, WT_LEN, &mime)?,
    ]);
    let mid = field_bytes(2, WT_LEN, &bytes_marker(inner))?;
    field_bytes(1, WT_LEN, &bytes_marker(mid))
}

/// `encodeMcpResultSuccess({textItems, imageItems, isError})`.
pub fn encode_mcp_result_success(arg: &Value) -> Result<Value, String> {
    // Destructure { textItems = [], imageItems = [], isError = false } = {}
    let (text_items, image_items, is_error) = if is_undef(arg) {
        (
            Value::Array(Vec::new()),
            Value::Array(Vec::new()),
            Value::Bool(false),
        )
    } else if arg.is_null() {
        return Err(
            "TypeError: Cannot destructure property 'textItems' of 'arg' as it is null.".into(),
        );
    } else {
        // Destructuring defaults apply per-property on `undefined`.
        let pick = |key: &str, default: Value| -> Value {
            match member_get(arg, key) {
                Some(v) if !is_undef(v) => v.clone(),
                _ => default,
            }
        };
        (
            pick("textItems", Value::Array(Vec::new())),
            pick("imageItems", Value::Array(Vec::new())),
            pick("isError", Value::Bool(false)),
        )
    };
    if text_items.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'map')".into());
    }
    let Value::Array(texts) = &text_items else {
        return Err("TypeError: textItems.map is not a function".into());
    };
    if image_items.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'map')".into());
    }
    let Value::Array(images) = &image_items else {
        return Err("TypeError: imageItems.map is not a function".into());
    };
    // defaults only apply when prop is undefined — handled above via member_get.
    let mut content_parts: Vec<Vec<u8>> = Vec::new();
    for t in texts {
        content_parts.push(encode_mcp_text_item_full(t)?);
    }
    for im in images {
        content_parts.push(encode_mcp_image_item(im)?);
    }
    content_parts.push(field_bytes(
        2,
        WT_VARINT,
        &Value::from(if js_truthy(&is_error) { 1 } else { 0 }),
    )?);
    let success = concat(&content_parts);
    Ok(bytes_marker(field_bytes(
        1,
        WT_LEN,
        &bytes_marker(success),
    )?))
}

fn encode_mcp_text_item_full(text: &Value) -> Result<Vec<u8>, String> {
    // MCS_CONTENT=1 LEN → MCC_TEXT=1 LEN → MTC_TEXT=1 LEN text
    let inner = field_bytes(1, WT_LEN, text)?;
    let mid = field_bytes(1, WT_LEN, &bytes_marker(inner))?;
    field_bytes(1, WT_LEN, &bytes_marker(mid))
}

/// `encodeMcpResultError(message)`.
pub fn encode_mcp_result_error(message: &Value) -> Result<Value, String> {
    let msg = js_or(message, &Value::String("".into())).clone();
    let s = js_to_string_units(&msg).unwrap_or_default();
    let inner = field_bytes(1, WT_LEN, &value_from_units(s))?;
    Ok(bytes_marker(field_bytes(2, WT_LEN, &bytes_marker(inner))?))
}

/// `encodeMcpResultToolNotFound(name)`.
pub fn encode_mcp_result_tool_not_found(name: &Value) -> Result<Value, String> {
    let n = js_or(name, &Value::String("".into())).clone();
    let s = js_to_string_units(&n).unwrap_or_default();
    let inner = field_bytes(1, WT_LEN, &value_from_units(s))?;
    Ok(bytes_marker(field_bytes(5, WT_LEN, &bytes_marker(inner))?))
}
