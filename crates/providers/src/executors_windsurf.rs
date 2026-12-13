#![forbid(unsafe_code)]

use serde_json::{Map, Value};

use js_values::js;
use js_values::utf16;

// ─── JS value model ──────────────────────────────────────────────────────────
//
// values JSON cannot express. `kind` classifies a value the way `typeof` +
// brand checks do in JS.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Undef,
    Null,
    Bool,
    Num,
    Big,
    Str,
    Bytes, // Uint8Array or Buffer
    Date,
    Map,
    Set,
    Arr,
    Obj,
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    o.get(key)
}

fn unwrap_object(v: &Value) -> &Value {
    // `{"$object": {...}}` is the escape for a plain object that itself looks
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
                .is_some_and(|s| {
                    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'-')
                })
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
                .is_some_and(|a| {
                    a.iter()
                        .all(|p| p.as_array().is_some_and(|pair| pair.len() == 2))
                })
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

// ─── JS string/number coercions ──────────────────────────────────────────────

/// JS `String(n)` / `Number.prototype.toString`.
fn num_to_string(x: f64) -> String {
    js::number_to_string(x)
}

/// JS `Number(str)` for a &str (already decoded UTF-16 → lossy UTF-8).
fn str_to_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    let (neg, rest0) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let rest = rest0.trim_start();
    let sign = if neg { -1.0 } else { 1.0 };
    if rest == "Infinity" {
        return sign * f64::INFINITY;
    }
    if (rest.starts_with("0x") || rest.starts_with("0X")) && !neg && !t.starts_with('+') {
        let h = &rest[2..];
        if !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return u128::from_str_radix(h, 16)
                .map(|v| v as f64)
                .unwrap_or(f64::INFINITY)
                * sign;
        }
        return f64::NAN;
    }
    sign * rest.parse::<f64>().unwrap_or(f64::NAN)
}

fn units_to_string(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// JS `ToString(v)` for the kinds that reach it here. May lose lone
/// surrogates (UTF-16 → lossy UTF-8); only used for keys/joins/parsing where
/// an ill-formed string cannot match anything meaningful anyway.
fn to_string(v: &Value) -> Result<String, String> {
    let v = unwrap_object(v);
    Ok(match kind(v) {
        Kind::Undef => "undefined".into(),
        Kind::Null => "null".into(),
        Kind::Bool => {
            if matches!(v, Value::Bool(true)) {
                "true".into()
            } else {
                "false".into()
            }
        }
        Kind::Num => {
            if let Some(n) = as_f64(v) {
                num_to_string(n)
            } else {
                // unreachable: Num kind guarantees as_f64
                "NaN".into()
            }
        }
        Kind::Big => marker(v, "$bigint")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .to_string(),
        Kind::Str => {
            let units = js::string_units(v).unwrap_or_default();
            units_to_string(&units)
        }
        Kind::Bytes => byte_list(v)
            .unwrap_or_default()
            .iter()
            .map(|b| b.to_string())
            .collect::<Vec<_>>()
            .join(","),
        Kind::Date => date_to_string(v),
        Kind::Map => "[object Map]".into(),
        Kind::Set => "[object Set]".into(),
        Kind::Arr => array_join(v)?,
        Kind::Obj => "[object Object]".into(),
    })
}

/// JS `Array.prototype.join(",")` → each element `ToString`, null/undefined
/// become the empty string, nested arrays recurse.
fn array_join(v: &Value) -> Result<String, String> {
    let items = match unwrap_object(v) {
        Value::Array(a) => a,
        _ => return Ok(String::new()),
    };
    let mut parts = Vec::with_capacity(items.len());
    for x in items {
        let xu = unwrap_object(x);
        match kind(xu) {
            Kind::Undef | Kind::Null => parts.push(String::new()),
            _ => parts.push(to_string(x)?),
        }
    }
    Ok(parts.join(","))
}

/// JS `Number(v)` / `ToNumber`.
fn to_number(v: &Value) -> Result<f64, String> {
    let v = unwrap_object(v);
    Ok(match kind(v) {
        Kind::Undef => f64::NAN,
        Kind::Null => 0.0,
        Kind::Bool => {
            if matches!(v, Value::Bool(true)) {
                1.0
            } else {
                0.0
            }
        }
        Kind::Num => as_f64(v).unwrap_or(f64::NAN),
        Kind::Big => return Err("TypeError: Cannot convert a BigInt value to a number".to_string()),
        Kind::Str => {
            let units = js::string_units(v).unwrap_or_default();
            str_to_number(&units_to_string(&units))
        }
        Kind::Date => date_to_ms(v).unwrap_or(f64::NAN),
        // ToPrimitive(number) → valueOf (non-primitive) → toString → parse.
        Kind::Bytes | Kind::Map | Kind::Set | Kind::Arr | Kind::Obj => {
            str_to_number(&to_string(v)?)
        }
    })
}

/// JS `ToPropertyKey` — for `MODEL_ALIAS_MAP[model]`. Same as ToString for
/// every kind JSON can produce (no Symbols).
fn to_property_key(v: &Value) -> Result<String, String> {
    to_string(v)
}

// ─── Date helpers ($date marker) ─────────────────────────────────────────────

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    // Howard Hinnant's algorithm.
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn date_to_ms(v: &Value) -> Option<f64> {
    let s = marker(v, "$date")?.as_str()?;
    if s == "Invalid" {
        return Some(f64::NAN);
    }
    // toISOString: YYYY-MM-DDTHH:mm:ss.sssZ
    let b = s.as_bytes();
    if b.len() < 20 {
        return Some(f64::NAN);
    }
    let num = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    let ms = if b.len() >= 24 {
        s.get(20..23)
            .and_then(|x| x.parse::<i64>().ok())
            .unwrap_or(0)
    } else {
        0
    };
    let days = days_from_civil(y, mo, d);
    Some(((days * 86400 + h * 3600 + mi * 60 + sec) * 1000 + ms) as f64)
}

/// JS `Date.prototype.toString()` — UTC approximation. The real one uses the
/// host timezone and its name; `$date` args never appear in the recorded
/// corpus (the binary wire cannot carry them), so this is best-effort.
fn date_to_string(v: &Value) -> String {
    let Some(ms) = date_to_ms(v) else {
        return "Invalid Date".into();
    };
    if ms.is_nan() {
        return "Invalid Date".into();
    }
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let total_ms = ms.trunc() as i64;
    let days = total_ms.div_euclid(86_400_000);
    let tod = total_ms.rem_euclid(86_400_000);
    // civil-from-days (Hinnant)
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let dow = days.rem_euclid(7) as usize;
    let (hh, mm, ss) = (tod / 3_600_000, (tod / 60_000) % 60, (tod / 1000) % 60);
    format!(
        "{} {} {:02} {} {:02}:{:02}:{:02} GMT+0000 (Coordinated Universal Time)",
        DAYS[dow],
        MONTHS[(m - 1) as usize],
        d,
        year,
        hh,
        mm,
        ss
    )
}

// ─── Numeric coercions ───────────────────────────────────────────────────────

/// JS `ToInt32`.
fn to_int32(v: &Value) -> Result<i32, String> {
    let n = to_number(v)?;
    if !n.is_finite() {
        return Ok(0);
    }
    // truncate toward zero, mod 2^32, reinterpret signed
    let t = n.trunc();
    let m = t.rem_euclid(4_294_967_296.0);
    let u = m as u32;
    Ok(u as i32)
}

/// JS `ToUint32`.
fn to_uint32_num(n: f64) -> u32 {
    if !n.is_finite() || n == 0.0 {
        return 0;
    }
    let m = n.trunc().rem_euclid(4_294_967_296.0);
    m as u32
}

/// JS `ToUint8`.
fn to_uint8(v: &Value) -> Result<u8, String> {
    let n = to_number(v)?;
    if !n.is_finite() {
        return Ok(0);
    }
    Ok((n.trunc().rem_euclid(256.0)) as u8)
}

/// JS `ToLength`: ToIntegerOrInfinity clamped to [0, 2^53-1], NaN → 0.
fn to_length(v: &Value) -> Result<f64, String> {
    let n = to_number(v)?;
    if n.is_nan() {
        return Ok(0.0);
    }
    let t = n.trunc();
    Ok(t.clamp(0.0, 9_007_199_254_740_991.0))
}

// ─── Property access (JS Get semantics, JSON domain) ─────────────────────────

fn undef() -> Value {
    js::undefined()
}

/// `obj[key]` for string keys. Throws the JS TypeError on null/undefined.
fn get_named(v: &Value, key: &str) -> Result<Value, String> {
    let v = unwrap_object(v);
    match kind(v) {
        Kind::Undef => Err(format!(
            "TypeError: Cannot read properties of undefined (reading '{key}')"
        )),
        Kind::Null => Err(format!(
            "TypeError: Cannot read properties of null (reading '{key}')"
        )),
        Kind::Str => {
            if key == "length" {
                let units = js::string_units(v).unwrap_or_default();
                return Ok(Value::from(units.len() as u64));
            }
            Ok(undef())
        }
        Kind::Bytes => {
            if key == "length" {
                return Ok(Value::from(byte_list(v).map_or(0, |b| b.len()) as u64));
            }
            Ok(undef())
        }
        Kind::Arr => {
            if key == "length" {
                return Ok(Value::from(v.as_array().map_or(0, |a| a.len()) as u64));
            }
            // Integer-indexed access is handled by get_index; named props on
            // arrays other than length don't exist in the JSON domain.
            Ok(undef())
        }
        Kind::Obj => Ok(v
            .as_object()
            .and_then(|o| o.get(key))
            .cloned()
            .unwrap_or_else(undef)),
        // number/boolean/bigint primitives, Date, Map, Set: wrapper objects
        // have no `length`/named props in this domain.
        _ => Ok(undef()),
    }
}

/// `buf[i]` — element access for arrays, strings (UTF-16 units), byte
/// strings and integer-indexed object props.
fn get_index(v: &Value, i: f64) -> Result<Value, String> {
    let v = unwrap_object(v);
    if !i.is_finite() || i < 0.0 || i.fract() != 0.0 || i > 9_007_199_254_740_991.0 {
        return Ok(undef());
    }
    let idx = i as usize;
    Ok(match kind(v) {
        Kind::Str => {
            let units = js::string_units(v).unwrap_or_default();
            units
                .get(idx)
                .map_or_else(undef, |&u| js::utf16_string(&[u]))
        }
        Kind::Bytes => byte_list(v)
            .and_then(|b| b.get(idx).copied())
            .map_or_else(undef, Value::from),
        Kind::Arr => v
            .as_array()
            .and_then(|a| a.get(idx))
            .cloned()
            .unwrap_or_else(undef),
        Kind::Obj => {
            // JS canonical numeric index → decimal string key.
            let key = num_to_string(i);
            v.as_object()
                .and_then(|o| o.get(&key))
                .cloned()
                .unwrap_or_else(undef)
        }
        _ => undef(),
    })
}

/// `buf.length` coerced for `<` comparisons: number (NaN → comparisons false).
fn buf_len(v: &Value) -> Result<f64, String> {
    let len = get_named(v, "length")?;
    to_number(&len)
}

// ─── TypedArray.prototype.set (array-like source) ────────────────────────────

/// `frame.set(src, offset)` for `frame: Vec<u8>` (a Uint8Array), `src` any
/// JSON-domain value. Only the array-like path is needed: typed sources
/// ($bytes/$buffer) reduce to the same per-element ToUint8 copy, except the
/// length comes from the byte length — identical to `length` prop anyway.
fn typed_array_set(frame: &mut [u8], src: &Value, offset: f64) -> Result<(), String> {
    // LengthOfArrayLike(src) = ToLength(Get(src, "length"))
    let len_prop = get_named(src, "length")?;
    let src_len = to_length(&len_prop)?;
    if offset + src_len > frame.len() as f64 {
        return Err("RangeError: offset is out of bounds".to_string());
    }
    let off = offset as usize;
    for k in 0..src_len as usize {
        let elem = get_index(src, k as f64)?;
        frame[off + k] = to_uint8(&elem)?;
    }
    Ok(())
}

// ─── Protobuf-ish decoders (decodeCompletionChunk family) ────────────────────

/// `buf.slice(start, end)` in the JSON domain.
fn buf_slice(buf: &Value, start: f64, end: f64) -> Result<Value, String> {
    let buf = unwrap_object(buf);
    let len = buf_len(buf)?; // NaN → clamps treat as comparisons… JS slice
    // uses LengthOfArrayLike → ToLength; for NaN → 0. Mirror that.
    let len = if len.is_nan() { 0.0 } else { len };
    // JS slice: negative indices count from end; clamp to [0, len].
    let clamp_idx = |x: f64| -> f64 {
        let x = if x < 0.0 { x + len } else { x };
        x.clamp(0.0, len)
    };
    let (s, e) = (clamp_idx(start), clamp_idx(end));
    let (s, e) = if e < s { (s, s) } else { (s, e) };
    Ok(match kind(buf) {
        Kind::Str => {
            let units = js::string_units(buf).unwrap_or_default();
            let sub = utf16::slice_units(&units, s as usize, e as usize);
            js::utf16_string(sub)
        }
        Kind::Bytes => {
            let b = byte_list(buf).unwrap_or_default();
            let sub: Vec<u8> = b.get(s as usize..e as usize).unwrap_or(&[]).to_vec();
            Value::Object(Map::from_iter([(
                "$bytes".to_string(),
                Value::Array(sub.into_iter().map(Value::from).collect()),
            )]))
        }
        Kind::Arr => {
            let a = buf.as_array().cloned().unwrap_or_default();
            let sub = a.get(s as usize..e as usize).unwrap_or(&[]).to_vec();
            Value::Array(sub)
        }
        _ => {
            return Err("TypeError: buf.slice is not a function".to_string());
        }
    })
}

/// `readVarint(buf, offset)` → `[result >>> 0, offset]`.
fn read_varint(buf: &Value, offset: f64) -> Result<(u32, f64), String> {
    let blen = buf_len(buf)?;
    let mut result: i32 = 0;
    let mut shift: u32 = 0;
    let mut off = offset;
    while off < blen {
        let b = get_index(buf, off)?;
        off += 1.0;
        let bi = to_int32(&b)?;
        // (b & 0x7f) << shift — JS shift count is shift & 31; i32 wraps.
        result |= (bi & 0x7f) << (shift & 31);
        if (bi & 0x80) == 0 {
            break;
        }
        shift += 7;
    }
    Ok(((result as u32), off))
}

/// `TEXT_DEC.decode(payload)` — Node's TextDecoder (utf-8, non-fatal).
/// Anything that is not a BufferSource (ArrayBuffer/view) throws the Node
/// TypeError recorded below.
fn text_decode(payload: &Value) -> Result<String, String> {
    let payload = unwrap_object(payload);
    if kind(payload) != Kind::Bytes {
        return Err(
            "TypeError: The \"list\" argument must be an instance of SharedArrayBuffer, ArrayBuffer or ArrayBufferView."
                .to_string(),
        );
    }
    let bytes = byte_list(payload).unwrap_or_default();
    // TextDecoder utf-8: strips a leading BOM, U+FFFD for invalid sequences.
    let body = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        &bytes[3..]
    } else {
        &bytes[..]
    };
    Ok(String::from_utf8_lossy(body).into_owned())
}

/// `decodeStringField(buf, targetField)` → decoded string or null.
fn decode_string_field(buf: &Value, target: u32) -> Result<Option<String>, String> {
    let blen = buf_len(buf)?;
    let mut off = 0.0;
    while off < blen {
        let (tag, o) = read_varint(buf, off)?;
        off = o;
        let field_num = tag >> 3;
        let wire_type = tag & 7;
        match wire_type {
            2 => {
                let (len, o) = read_varint(buf, off)?;
                off = o;
                let payload = buf_slice(buf, off, off + len as f64)?;
                off += len as f64;
                if field_num == target {
                    return text_decode(&payload).map(Some);
                }
            }
            0 => {
                let (_, o) = read_varint(buf, off)?;
                off = o;
            }
            1 => off += 8.0,
            5 => off += 4.0,
            _ => break,
        }
    }
    Ok(None)
}

/// `decodeDoneChunk(buf)` → `[promptTokens, completionTokens]`.
fn decode_done_chunk(buf: &Value) -> Result<(f64, f64), String> {
    let blen = buf_len(buf)?;
    let mut off = 0.0;
    let mut usage: Option<Value> = None;
    while off < blen {
        let (tag, o) = read_varint(buf, off)?;
        off = o;
        let field_num = tag >> 3;
        let wire_type = tag & 7;
        match wire_type {
            2 => {
                let (len, o) = read_varint(buf, off)?;
                off = o;
                if field_num == 1 {
                    usage = Some(buf_slice(buf, off, off + len as f64)?);
                }
                off += len as f64;
            }
            0 => {
                let (_, o) = read_varint(buf, off)?;
                off = o;
            }
            _ => break,
        }
    }
    // `if (!usageBytes)` — null and "" are falsy; []/bytes are truthy but an
    // empty scan yields [0,0] anyway.
    let usage = match usage {
        None => return Ok((0.0, 0.0)),
        Some(u) => u,
    };
    if kind(&usage) == Kind::Str && js::string_units(&usage).is_some_and(|u| u.is_empty()) {
        return Ok((0.0, 0.0));
    }
    let ulen = buf_len(&usage)?;
    let mut off = 0.0;
    let (mut prompt, mut completion) = (0.0f64, 0.0f64);
    while off < ulen {
        let (tag, o) = read_varint(&usage, off)?;
        off = o;
        let field_num = tag >> 3;
        let wire_type = tag & 7;
        match wire_type {
            0 => {
                let (v, o) = read_varint(&usage, off)?;
                off = o;
                if field_num == 1 {
                    prompt = v as f64;
                } else if field_num == 2 {
                    completion = v as f64;
                }
            }
            2 => {
                let (len, o) = read_varint(&usage, off)?;
                off = o + len as f64;
            }
            _ => break,
        }
    }
    Ok((prompt, completion))
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

// ─── Exports ─────────────────────────────────────────────────────────────────

/// Port of `resolveWsModelId` (`open-sse/executors/windsurf.js:121`).
pub fn resolve_ws_model_id(model: serde_json::Value) -> Result<serde_json::Value, String> {
    let key = to_property_key(&model)?;
    let mapped = ws_model_alias(&key);
    match mapped {
        Some(m) => Ok(Value::String(m.to_string())),
        None => Ok(model),
    }
}

fn ws_model_alias(key: &str) -> Option<&'static str> {
    Some(match key {
        "swe-1.6-fast" => "swe-1-6-fast",
        "swe-1.6" => "swe-1-6",
        "swe-1.5-fast" => "swe-1-5-fast",
        "swe-1.5" => "swe-1-5",
        "claude-opus-4.7-max" => "claude-opus-4-7-max",
        "claude-opus-4.7-xhigh" => "claude-opus-4-7-xhigh",
        "claude-opus-4.7-high" => "claude-opus-4-7-high",
        "claude-opus-4.7-medium" => "claude-opus-4-7-medium",
        "claude-opus-4.7-low" => "claude-opus-4-7-low",
        "claude-opus-4.7-review" => "opus-4-7-review",
        "claude-sonnet-4.6-thinking-1m" => "claude-sonnet-4-6-thinking-1m",
        "claude-sonnet-4.6-1m" => "claude-sonnet-4-6-1m",
        "claude-sonnet-4.6-thinking" => "claude-sonnet-4-6-thinking",
        "claude-sonnet-4.6" => "claude-sonnet-4-6",
        "claude-opus-4.6-thinking" => "claude-opus-4-6-thinking",
        "claude-opus-4.6" => "claude-opus-4-6",
        "claude-opus-4.5-thinking" => "MODEL_CLAUDE_4_5_OPUS_THINKING",
        "claude-opus-4.5" => "MODEL_CLAUDE_4_5_OPUS",
        "claude-sonnet-4.5-thinking" => "MODEL_PRIVATE_3",
        "claude-sonnet-4.5" => "MODEL_PRIVATE_2",
        "claude-haiku-4.5" => "MODEL_PRIVATE_11",
        "gpt-5.5-xhigh-fast" => "gpt-5-5-xhigh-priority",
        "gpt-5.5-high-fast" => "gpt-5-5-high-priority",
        "gpt-5.5-medium-fast" => "gpt-5-5-medium-priority",
        "gpt-5.5-low-fast" => "gpt-5-5-low-priority",
        "gpt-5.5-none-fast" => "gpt-5-5-none-priority",
        "gpt-5.5-xhigh" => "gpt-5-5-xhigh",
        "gpt-5.5-high" => "gpt-5-5-high",
        "gpt-5.5-medium" => "gpt-5-5-medium",
        "gpt-5.5-low" => "gpt-5-5-low",
        "gpt-5.5-none" => "gpt-5-5-none",
        "gpt-5.5-review" => "gpt-5-5-review",
        "gpt-5.5" => "gpt-5-5-medium",
        "gpt-5.4-xhigh-fast" => "gpt-5-4-xhigh-priority",
        "gpt-5.4-high-fast" => "gpt-5-4-high-priority",
        "gpt-5.4-medium-fast" => "gpt-5-4-medium-priority",
        "gpt-5.4-low-fast" => "gpt-5-4-low-priority",
        "gpt-5.4-none-fast" => "gpt-5-4-none-priority",
        "gpt-5.4-xhigh" => "gpt-5-4-xhigh",
        "gpt-5.4-high" => "gpt-5-4-high",
        "gpt-5.4-medium" => "gpt-5-4-medium",
        "gpt-5.4-low" => "gpt-5-4-low",
        "gpt-5.4-none" => "gpt-5-4-none",
        "gpt-5.4-mini-xhigh" => "gpt-5-4-mini-xhigh",
        "gpt-5.4-mini-high" => "gpt-5-4-mini-high",
        "gpt-5.4-mini-medium" => "gpt-5-4-mini-medium",
        "gpt-5.4-mini-low" => "gpt-5-4-mini-low",
        "gpt-5.4" => "gpt-5-4-medium",
        "gpt-5.3-codex-xhigh-fast" => "gpt-5-3-codex-xhigh-priority",
        "gpt-5.3-codex-high-fast" => "gpt-5-3-codex-high-priority",
        "gpt-5.3-codex-medium-fast" => "gpt-5-3-codex-medium-priority",
        "gpt-5.3-codex-low-fast" => "gpt-5-3-codex-low-priority",
        "gpt-5.3-codex-xhigh" => "gpt-5-3-codex-xhigh",
        "gpt-5.3-codex-high" => "gpt-5-3-codex-high",
        "gpt-5.3-codex-medium" => "gpt-5-3-codex-medium",
        "gpt-5.3-codex-low" => "gpt-5-3-codex-low",
        "gpt-5.3-codex" => "gpt-5-3-codex-medium",
        "gpt-5.2-xhigh" => "MODEL_GPT_5_2_XHIGH",
        "gpt-5.2-high" => "MODEL_GPT_5_2_HIGH",
        "gpt-5.2-medium" => "MODEL_GPT_5_2_MEDIUM",
        "gpt-5.2-low" => "MODEL_GPT_5_2_LOW",
        "gpt-5.2-none" => "MODEL_GPT_5_2_NONE",
        "gpt-5.2" => "MODEL_GPT_5_2_MEDIUM",
        "gpt-5" => "gpt-5",
        "gpt-4.1" => "MODEL_CHAT_GPT_4_1_2025_04_14",
        "gpt-4.1-mini" => "gpt-4.1-mini",
        "gpt-4o" => "MODEL_CHAT_GPT_4O_2024_08_06",
        "gemini-3.1-pro-high" => "gemini-3-1-pro-high",
        "gemini-3.1-pro-low" => "gemini-3-1-pro-low",
        "gemini-3.1-pro" => "gemini-3-1-pro-high",
        "gemini-3.0-flash-high" => "MODEL_GOOGLE_GEMINI_3_0_FLASH_HIGH",
        "gemini-3.0-flash-medium" => "MODEL_GOOGLE_GEMINI_3_0_FLASH_MEDIUM",
        "gemini-3.0-flash-low" => "MODEL_GOOGLE_GEMINI_3_0_FLASH_LOW",
        "gemini-3.0-flash-minimal" => "MODEL_GOOGLE_GEMINI_3_0_FLASH_MINIMAL",
        "gemini-3.0-flash" => "MODEL_GOOGLE_GEMINI_3_0_FLASH_HIGH",
        "gemini-2.5-pro" => "MODEL_GOOGLE_GEMINI_2_5_PRO",
        "deepseek-v4" => "deepseek-v4",
        "kimi-k2.6" => "kimi-k2-6",
        "kimi-k2.5" => "kimi-k2-5",
        "glm-5.1" => "glm-5-1",
        _ => return None,
    })
}

fn ws_varint(mut v: u32) -> Vec<u8> {
    let mut out = Vec::new();
    while v > 0x7f {
        out.push(((v & 0x7f) | 0x80) as u8);
        v >>= 7;
    }
    out.push((v & 0x7f) as u8);
    out
}

fn ws_field(field: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = ws_varint((field << 3) | 2);
    out.extend(ws_varint(payload.len() as u32));
    out.extend_from_slice(payload);
    out
}

fn ws_string(field: u32, value: &str) -> Vec<u8> {
    ws_field(field, value.as_bytes())
}

fn ws_str(v: &serde_json::Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// Port of `buildGetChatMessageRequest` (`open-sse/executors/windsurf.js:96`)
/// with `buildMetadata`/`buildModelOrAlias`/`buildChatMessage` (`:76-94`).
/// Returns the protobuf payload as a `$bytes` marker (wire shape used by
/// the other byte-returning ports in this crate).
pub fn build_get_chat_message_request(
    api_key: serde_json::Value,
    model: serde_json::Value,
    messages: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let session_id = crate::entropy::random_uuid();
    let cascade_id = crate::entropy::random_uuid();
    let mut metadata = Vec::new();
    metadata.extend(ws_string(1, &ws_str(&api_key)));
    metadata.extend(ws_string(2, "windsurf"));
    metadata.extend(ws_string(3, "3.14.0"));
    metadata.extend(ws_string(4, "3.14.0"));
    metadata.extend(ws_string(5, &session_id));
    metadata.extend(ws_string(6, "en-US"));
    let mut out = Vec::new();
    out.extend(ws_field(1, &metadata));
    out.extend(ws_string(2, &cascade_id));
    out.extend(ws_field(3, &ws_string(1, &ws_str(&model))));
    if let Some(items) = messages.as_array() {
        for msg in items {
            let mut chat = Vec::new();
            chat.extend(ws_string(1, &ws_str(&msg["role"])));
            chat.extend(ws_string(2, &ws_str(&msg["content"])));
            if let Some(tc) = msg.get("toolCallId").and_then(|v| v.as_str()) {
                chat.extend(ws_string(3, tc));
            }
            out.extend(ws_field(4, &chat));
        }
    }
    Ok(serde_json::json!({
        "$bytes": out.iter().map(|b| serde_json::Value::from(*b)).collect::<Vec<_>>()
    }))
}

/// Port of `grpcWebFrame` (`open-sse/executors/windsurf.js:209`).
pub fn grpc_web_frame(payload: serde_json::Value) -> Result<serde_json::Value, String> {
    // `5 + payload.length` — JS `+`: string concat if either side is a
    // string after ToPrimitive, else numeric add; BigInt mix throws.
    let len_prop = get_named(&payload, "length")?;
    let sum = js_add_five(&len_prop)?;
    // `new Uint8Array(sum)` → ToIndex; NaN → 0, out of range → RangeError.
    // Display uses the sum's own ToString, as V8 reports the ctor argument.
    let display = match &sum {
        Sum::Num(n) => num_to_string(*n),
        Sum::Str(s) => s.clone(),
    };
    let n_f = to_index_value(&sum, &display)?;
    // V8 allows multi-GB typed arrays; cap allocation to avoid an OOM abort —
    // inputs that large cannot appear in recordings anyway.
    const MAX_FRAME: f64 = 1_073_741_824.0;
    if n_f > MAX_FRAME {
        return Err(format!("RangeError: Invalid typed array length: {display}"));
    }
    let n = n_f as usize;
    let mut frame = vec![0u8; n];

    // `new DataView(frame.buffer).setUint32(1, payload.length, false)` —
    // needs bytes [1,5); RangeError when the frame is shorter.
    if n < 5 {
        return Err("RangeError: Offset is outside the bounds of the DataView".to_string());
    }
    let hdr = to_uint32_num(to_number(&len_prop)?);
    frame[1..5].copy_from_slice(&hdr.to_be_bytes());
    frame[0] = 0x00;

    // `frame.set(payload, 5)` — array-like copy with ToUint8 coercion.
    typed_array_set(&mut frame, &payload, 5.0)?;

    Ok(Value::Object(Map::from_iter([(
        "$bytes".to_string(),
        Value::Array(frame.into_iter().map(Value::from).collect()),
    )])))
}

enum Sum {
    Num(f64),
    Str(String),
}

/// JS `5 + v` where `v` is `payload.length` (any JSON-domain value).
fn js_add_five(v: &Value) -> Result<Sum, String> {
    let v = unwrap_object(v);
    // ToPrimitive(v, default): every object kind bottoms out at toString here
    // (valueOf returns the object itself), except Date which uses its string.
    match kind(v) {
        Kind::Big => Err(
            "TypeError: Cannot mix BigInt and other types, use explicit conversions".to_string(),
        ),
        Kind::Undef | Kind::Null | Kind::Bool | Kind::Num => Ok(Sum::Num(5.0 + to_number(v)?)),
        Kind::Str => {
            let units = js::string_units(v).unwrap_or_default();
            Ok(Sum::Str(format!("5{}", units_to_string(&units))))
        }
        // Date, Bytes, Map, Set, Arr, Obj → ToPrimitive → string → concat.
        _ => Ok(Sum::Str(format!("5{}", to_string(v)?))),
    }
}

fn to_index_value(sum: &Sum, display: &str) -> Result<f64, String> {
    match sum {
        Sum::Num(n) => {
            let t = if n.is_nan() { 0.0 } else { n.trunc() };
            if t < 0.0 || t > 9_007_199_254_740_991.0 {
                return Err(format!("RangeError: Invalid typed array length: {display}"));
            }
            Ok(t)
        }
        Sum::Str(s) => {
            let n = str_to_number(s);
            let t = if n.is_nan() { 0.0 } else { n.trunc() };
            if t < 0.0 || t > 9_007_199_254_740_991.0 {
                return Err(format!("RangeError: Invalid typed array length: {display}"));
            }
            Ok(t)
        }
    }
}

/// Port of `decodeCompletionChunk` (`open-sse/executors/windsurf.js:311`).
pub fn decode_completion_chunk(buf: serde_json::Value) -> Result<serde_json::Value, String> {
    let blen = buf_len(&buf)?;
    let mut off = 0.0;
    while off < blen {
        let (tag, o) = read_varint(&buf, off)?;
        off = o;
        let field_num = tag >> 3;
        let wire_type = tag & 7;

        if wire_type == 2 {
            let (len, o) = read_varint(&buf, off)?;
            off = o;
            let payload = buf_slice(&buf, off, off + len as f64)?;
            off += len as f64;

            if field_num == 1 {
                if let Some(text) = decode_string_field(&payload, 1)? {
                    return Ok(obj(vec![
                        ("kind", Value::String("content".into())),
                        ("text", Value::String(text)),
                    ]));
                }
            } else if field_num == 3 {
                let (p, c) = decode_done_chunk(&payload)?;
                return Ok(obj(vec![
                    ("kind", Value::String("done".into())),
                    ("promptTokens", js::number(p)),
                    ("completionTokens", js::number(c)),
                ]));
            } else if field_num == 4 {
                let msg = decode_string_field(&payload, 1)?;
                return Ok(obj(vec![
                    ("kind", Value::String("error".into())),
                    (
                        "message",
                        Value::String(msg.unwrap_or_else(|| "unknown windsurf error".to_string())),
                    ),
                ]));
            }
            // field 2 = ToolCallChunk — skipped
        } else if wire_type == 0 {
            let (_, o) = read_varint(&buf, off)?;
            off = o;
        } else if wire_type == 1 {
            off += 8.0;
        } else if wire_type == 5 {
            off += 4.0;
        } else {
            break;
        }
    }
    Ok(obj(vec![("kind", Value::String("unknown".into()))]))
}
