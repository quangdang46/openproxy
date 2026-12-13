#![forbid(unsafe_code)]

use serde_json::{Map, Value};

// ─── JS value model (plain-JSON domain) ──────────────────────────────────────

/// JS truthiness over plain JSON: `null`, `false`, `0`, `-0`, `NaN` and
/// `""` are falsy; everything else (incl. empty arrays/objects) truthy.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `obj?.key` — optional chaining: null/absent → `None`; only plain
/// objects have properties (arrays/primitives yield `None`, matching
/// JS `undefined` for named keys).
fn opt_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v.is_null() {
        return None;
    }
    v.as_object()?.get(key)
}

/// `.length` under optional chaining: strings/arrays → element count
/// (UTF-16 units for strings); objects → their `length` property or
/// `undefined`; null/absent → `None`.
fn length_of(v: &Value) -> Option<Value> {
    if v.is_null() {
        return None;
    }
    match v {
        Value::String(s) => Some(Value::from(s.encode_utf16().count() as u64)),
        Value::Array(a) => Some(Value::from(a.len() as u64)),
        Value::Object(o) => o.get("length").cloned().or(Some(Value::Null)),
        _ => None,
    }
}

// ─── JS coercions ─────────────────────────────────────────────────────────────

/// JS string→number (trim, Infinity, hex/octal/binary, decimal/exponent).
/// Mirrors the scaffold port: Rust `trim`, ASCII-lowercase `Infinity`,
/// `0x`/`0o`/`0b` radix via `i64`, `f64` parse.
fn js_str_to_number(s: &str) -> f64 {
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

/// JS `String(v)` over plain JSON.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n
            .as_f64()
            .map(js_values::js::number_to_string)
            .unwrap_or_default(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Array(items) => {
            let mut out = String::new();
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                // JS array join: null/undefined → "".
                if !x.is_null() {
                    out.push_str(&js_to_string(x));
                }
            }
            out
        }
        Value::Object(_) => "[object Object]".into(),
    }
}

/// JS `Number(v)` / numeric coercion for the plain-JSON domain.
fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::String(s) => js_str_to_number(s),
        Value::Null => 0.0,
        Value::Array(_) => js_str_to_number(&js_to_string(v)),
        Value::Object(_) => f64::NAN,
    }
}

/// ECMAScript ToInt32.
fn to_int32(v: f64) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    let t = v.trunc();
    let m = t - (t / 4294967296.0).trunc() * 4294967296.0;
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

// ─── cursorProtobuf codec subset (encodeField/encodeVarint semantics) ─────────

const WT_VARINT: i64 = 0;
const WT_LEN: i64 = 2;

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

/// `encodeField(fieldNum, wireType, value)` — VARINT and LEN arms only
/// (the only wire types cursor.js uses here). `field_num`/`wire_type`
/// go through `Number()` coercion; the strict `wireType === 0|2`
/// checks are numeric equality on the *original* value.
fn encode_field(field_num: &Value, wire_type: &Value, value: &Value) -> Vec<u8> {
    let fnum = to_int32(js_to_number(field_num));
    let wtype = to_int32(js_to_number(wire_type));
    let tag = (fnum.wrapping_shl(3)) | wtype;
    let mut tag_bytes = encode_varint_inner(tag as f64);

    let wt_strict =
        |n: i64| -> bool { matches!(wire_type, Value::Number(x) if x.as_f64() == Some(n as f64)) };
    if wt_strict(WT_VARINT) {
        let mut out = std::mem::take(&mut tag_bytes);
        out.extend(encode_varint_inner(js_to_number(value)));
        return out;
    }
    if wt_strict(WT_LEN) {
        let data: Vec<u8> = match value {
            // LEN strings encode their UTF-16→UTF-8 bytes.
            Value::String(s) => s.clone().into_bytes(),
            // Uint8Array/Buffer payloads have no JSON representation —
            // plain objects encode as empty (the scaffold's non-marker
            // object arm did the same).
            Value::Object(_)
            | Value::Array(_)
            | Value::Number(_)
            | Value::Bool(_)
            | Value::Null => Vec::new(),
        };
        let mut out = std::mem::take(&mut tag_bytes);
        out.extend(encode_varint_inner(data.len() as f64));
        out.extend(data);
        return out;
    }
    // FIXED64/FIXED32 unsupported here — cursor.js only uses LEN/VARINT.
    tag_bytes
}

fn concat(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

// ─── UTF-16 helpers ───────────────────────────────────────────────────────────

/// Strict `v === "lit"` for strings.
fn str_eq(v: &Value, lit: &str) -> bool {
    matches!(v, Value::String(s) if s == lit)
}

/// `m?.role === ROLE.X` — optional chaining + strict string equality.
fn role_is(m: &Value, role: &str) -> bool {
    opt_get(m, "role").is_some_and(|r| str_eq(r, role))
}

// ─── Exports ─────────────────────────────────────────────────────────────────

/// `isAgentCapableRequest(body)` — true when `body.messages` is a
/// non-empty array whose every message has only text content (or no
/// content). Infallible: `?.`/`== null` never throw.
pub fn is_agent_capable_request(body: &Value) -> bool {
    // `body?.messages`
    let Some(Value::Array(items)) = opt_get(body, "messages") else {
        return false;
    };
    if items.is_empty() {
        return false;
    }
    // body.messages.every(...)
    for m in items {
        // `message?.content`
        match opt_get(m, "content") {
            Some(Value::Array(parts)) => {
                // content.every(isTextPart): `!part || part.type === "text" ||
                // typeof part === "string"`. `!part` short-circuits, so
                // `part.type` is only read on truthy values.
                for part in parts {
                    let is_text_part = if !js_truthy(part) {
                        true
                    } else {
                        opt_get(part, "type").is_some_and(|t| str_eq(t, "text"))
                            || matches!(part, Value::String(_))
                    };
                    if !is_text_part {
                        return false;
                    }
                }
            }
            Some(c) => {
                // `message?.content == null || typeof message.content === "string"`
                if !(c.is_null() || matches!(c, Value::String(_))) {
                    return false;
                }
            }
            None => {
                // `message?.content == null` → true → this message passes.
            }
        }
    }
    true
}

/// `encodeKvClientMessage(kvId, resultField, resultPayload, metadata)` —
/// protobuf `KvClientMessage` wrapped in a connect-RPC frame.
///
/// Returns the raw frame bytes (`flags=0` + big-endian u32 length +
/// payload). `result_field` is the protobuf field number for the
/// payload (callers pass `1` or `2`); `metadata` is emitted as field 4
/// only when truthy with a truthy `.length`.
///
/// Infallible over plain JSON: the scaffold's only error path was
/// BigInt mixing, which cannot occur without wire markers.
pub fn encode_kv_client_message(
    kv_id: &Value,
    result_field: &Value,
    result_payload: &Value,
    metadata: &Value,
) -> Vec<u8> {
    let mut parts: Vec<Vec<u8>> = Vec::new();
    // `if (kvId)` — JS truthiness; field 1 VARINT.
    if js_truthy(kv_id) {
        parts.push(encode_field(&Value::from(1), &Value::from(0), kv_id));
    }
    // `resultPayload || new Uint8Array()` — empty payload encodes as a
    // zero-length LEN field.
    let empty_payload = Value::Array(Vec::new());
    let payload = if js_truthy(result_payload) {
        result_payload
    } else {
        &empty_payload
    };
    parts.push(encode_field(result_field, &Value::from(2), payload));
    // `metadata && metadata.length` — a missing/non-numeric length is falsy.
    let meta_len_truthy = length_of(metadata).as_ref().is_some_and(js_truthy);
    if js_truthy(metadata) && meta_len_truthy {
        parts.push(encode_field(&Value::from(4), &Value::from(2), metadata));
    }

    // agentMessage(3, concatBuffers(...parts)) = encodeField(3, LEN, bytes)
    let inner = concat(&parts);
    let mut agent_field = encode_varint_inner((3i64 << 3 | 2) as f64);
    agent_field.extend(encode_varint_inner(inner.len() as f64));
    agent_field.extend(inner);

    // wrapConnectRPCFrame(payload, compress=false): flags + BE32 len + payload
    let mut frame = Vec::with_capacity(5 + agent_field.len());
    frame.push(0u8);
    let n = agent_field.len() as u32;
    frame.push((n >> 24) as u8);
    frame.push((n >> 16) as u8);
    frame.push((n >> 8) as u8);
    frame.push(n as u8);
    frame.extend(agent_field);
    frame
}

/// `tailOnlyCursorMessages(messages)` — trims long sessions to the
/// latest turn. Returns the input unchanged when it is not a non-empty
/// array (`messages || []` for falsy non-arrays).
pub fn tail_only_cursor_messages(messages: &Value) -> Value {
    // `if (!Array.isArray(messages) || messages.length === 0) return messages || [];`
    let Value::Array(items) = messages else {
        return if js_truthy(messages) {
            messages.clone()
        } else {
            Value::Array(Vec::new())
        };
    };
    if items.is_empty() {
        return if js_truthy(messages) {
            messages.clone()
        } else {
            Value::Array(Vec::new())
        };
    }

    // systemMessages: role === "system" && !String(content || "").includes("[9router]")
    let mut system_out: Vec<Value> = Vec::new();
    let mut chat: Vec<&Value> = Vec::new();
    for m in items {
        if role_is(m, "system") {
            // `String(message?.content || "")` — content falsy → "".
            let hay = match opt_get(m, "content") {
                Some(c) if js_truthy(c) => js_to_string(c),
                _ => String::new(),
            };
            if !hay.contains("[9router]") {
                system_out.push(m.clone());
            }
            // [9router]-marked system messages are dropped entirely.
        } else {
            chat.push(m);
        }
    }

    // anchor: last index with role user|tool
    let mut anchor: i64 = chat.len() as i64 - 1;
    for i in (0..chat.len()).rev() {
        if role_is(chat[i], "user") || role_is(chat[i], "tool") {
            anchor = i as i64;
            break;
        }
    }
    let tail_start = if anchor > 0
        && chat
            .get((anchor - 1) as usize)
            .is_some_and(|m| role_is(m, "assistant"))
    {
        anchor - 1
    } else {
        anchor
    };
    let start = tail_start.max(0) as usize;
    let tail: Vec<Value> = chat[start..].iter().map(|m| (*m).clone()).collect();

    let note_content = format!(
        "[9router] Long session: {} messages trimmed to the latest turn. Answer the current request; re-read files if needed.",
        items.len()
    );
    let mut note = Map::new();
    note.insert("role".to_string(), Value::String("system".into()));
    note.insert("content".to_string(), Value::String(note_content));

    let mut out = system_out;
    out.push(Value::Object(note));
    out.extend(tail);
    Value::Array(out)
}

/// The recorded wire shape for [`encode_kv_client_message`]'s result:
/// `{"$bytes": [b0, b1, …]}`.
pub fn bytes_to_value(bytes: &[u8]) -> Value {
    let mut o = Map::new();
    o.insert(
        "$bytes".into(),
        Value::Array(bytes.iter().map(|b| Value::from(*b)).collect()),
    );
    Value::Object(o)
}

// ---- ported engine section ----

use js_values::js;
// ─── JS value model ───────────────────────────────────────────────────────────

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    o.get(key)
}

fn is_undef(v: &Value) -> bool {
    js::is_undefined(v)
}

fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if js::string_units(v).is_some() {
                "string"
            } else if js::as_number(v).is_some() {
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

fn js_truthy_value(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match js_typeof(v) {
        "undefined" => false,
        "object" => !v.is_null(),
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => js::as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .is_some_and(|s| s != "0"),
        "string" => js::string_units(v).is_some_and(|u| !u.is_empty()),
        _ => false,
    }
}

/// `obj?.[key]` / `obj?.key` — optional chaining: null/undefined → undefined,
/// never throws.
fn opt_get_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if is_undef(v) || v.is_null() {
        return None;
    }
    match js_typeof(v) {
        // Property reads on strings/primitives yield undefined in the JSON
        // domain (no indexed access is needed by the ported functions).
        "object" => v.as_object().and_then(|o| o.get(key)),
        _ => None,
    }
}

/// `.length` under optional chaining: arrays/strings/bytes → count; other
/// objects → the `length` property if present; null/undefined → undefined.
fn length_of_value(v: &Value) -> Option<Value> {
    if is_undef(v) || v.is_null() {
        return None;
    }
    match js_typeof(v) {
        "string" => Some(Value::from(
            js::string_units(v).map_or(0, |u| u.len()) as u64
        )),
        "object" => {
            if let Some(u) = js::string_units(v) {
                return Some(Value::from(u.len() as u64));
            }
            if let Value::Array(a) = v {
                return Some(Value::from(a.len() as u64));
            }
            if let Some(b) = marker(v, "$bytes").or_else(|| marker(v, "$buffer")) {
                return b.as_array().map(|a| Value::from(a.len() as u64));
            }
            v.as_object()
                .and_then(|o| o.get("length"))
                .cloned()
                .or(Some(js::undefined()))
        }
        _ => None,
    }
}

// ─── JS coercions ─────────────────────────────────────────────────────────────

/// JS string→number (trim, Infinity, hex/octal/binary, decimal/exponent).
fn js_str_to_number_value(units: &[u16]) -> f64 {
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

/// JS `String(v)` → UTF-16 units (subset covering JSON-representable values).
fn js_to_string_units(v: &Value) -> Option<Vec<u16>> {
    match js_typeof(v) {
        "undefined" => Some("undefined".encode_utf16().collect()),
        "object" => {
            if v.is_null() {
                Some("null".encode_utf16().collect())
            } else if let Some(u) = js::string_units(v) {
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
                            if !is_undef(x) && !x.is_null() {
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
            js::number_to_string(js_to_number_value(v))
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
        "string" => Some(js::string_units(v).unwrap_or_default()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(|s| s.encode_utf16().collect()),
        _ => None,
    }
}

/// JS `Number(v)` / numeric coercion for the JSON-representable subset.
fn js_to_number_value(v: &Value) -> f64 {
    match js_typeof(v) {
        "number" => js::as_number(v).unwrap_or(f64::NAN),
        "boolean" => {
            if matches!(v, Value::Bool(true)) {
                1.0
            } else {
                0.0
            }
        }
        "string" => js_str_to_number_value(&js::string_units(v).unwrap_or_default()),
        "undefined" => f64::NAN,
        "object" => {
            if v.is_null() {
                0.0
            } else if let Value::Array(_) = v {
                js_to_string_units(v)
                    .map(|u| js_str_to_number_value(&u))
                    .unwrap_or(f64::NAN)
            } else {
                js::as_number(v).unwrap_or(f64::NAN)
            }
        }
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

/// ECMAScript ToInt32.
fn to_int32_value(v: f64) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    let t = v.trunc();
    let m = t - (t / 4294967296.0).trunc() * 4294967296.0;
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
fn to_uint32_value(v: f64) -> u32 {
    to_int32_value(v) as u32
}

fn is_bigint(v: &Value) -> bool {
    js_typeof(v) == "bigint"
}

fn bigint_mix_err() -> String {
    "TypeError: Cannot mix BigInt and other types, use explicit conversions".into()
}

// ─── cursorProtobuf codec subset (encodeField/encodeVarint semantics) ─────────

const WT_VARINT_ENGINE: i64 = 0;
const WT_LEN_ENGINE: i64 = 2;

fn bytes_marker(bytes: Vec<u8>) -> Value {
    let mut o = Map::new();
    o.insert(
        "$bytes".into(),
        Value::Array(bytes.into_iter().map(Value::from).collect()),
    );
    Value::Object(o)
}

fn encode_varint_inner_value(v0: f64) -> Vec<u8> {
    let mut v = v0;
    let mut bytes: Vec<u8> = Vec::new();
    while v >= 128.0 {
        bytes.push(((to_int32_value(v) & 0x7F) | 0x80) as u8);
        v = (to_uint32_value(v) >> 7) as f64;
    }
    bytes.push((to_int32_value(v) & 0x7F) as u8);
    bytes
}

/// Raw bytes of a `$bytes`/`$buffer` marker (elements via ToNumber & 0xFF).
fn marker_bytes(v: &Value) -> Option<Vec<u8>> {
    let b = marker(v, "$bytes").or_else(|| marker(v, "$buffer"))?;
    Some(
        b.as_array()?
            .iter()
            .map(|x| {
                let n = js_to_number_value(x);
                if !n.is_finite() {
                    0u8
                } else {
                    n.trunc().rem_euclid(256.0) as u8
                }
            })
            .collect(),
    )
}

/// `encodeField(fieldNum, wireType, value)` — VARINT and LEN arms only
/// (the only wire types cursor.js uses here).
fn encode_field_value(
    field_num: &Value,
    wire_type: &Value,
    value: &Value,
) -> Result<Vec<u8>, String> {
    if is_bigint(field_num) || is_bigint(wire_type) {
        return Err(bigint_mix_err());
    }
    let fnum = to_int32_value(js_to_number_value(field_num));
    let wtype = to_int32_value(js_to_number_value(wire_type));
    let tag = (fnum.wrapping_shl(3)) | wtype;
    let mut tag_bytes = encode_varint_inner_value(tag as f64);

    let wt_strict = |n: i64| -> bool {
        js_typeof(wire_type) == "number" && js::as_number(wire_type).is_some_and(|x| x == n as f64)
    };
    if wt_strict(WT_VARINT_ENGINE) {
        if is_bigint(value) {
            return Err(bigint_mix_err());
        }
        let mut out = std::mem::take(&mut tag_bytes);
        out.extend(encode_varint_inner_value(js_to_number_value(value)));
        return Ok(out);
    }
    if wt_strict(WT_LEN_ENGINE) {
        let data: Vec<u8> = match js_typeof(value) {
            "string" => {
                let units = js::string_units(value).unwrap_or_default();
                String::from_utf16_lossy(&units).into_bytes()
            }
            "object" => {
                if marker(value, "$bytes").is_some() || marker(value, "$buffer").is_some() {
                    marker_bytes(value).unwrap_or_default()
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        };
        let mut out = std::mem::take(&mut tag_bytes);
        out.extend(encode_varint_inner_value(data.len() as f64));
        out.extend(data);
        return Ok(out);
    }
    // FIXED64/FIXED32 unsupported here — cursor.js only uses LEN/VARINT.
    Ok(tag_bytes)
}

fn concat_value(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

// ─── UTF-16 helpers ───────────────────────────────────────────────────────────

fn units_contains(units: &[u16], needle: &[u16]) -> bool {
    if needle.is_empty() {
        return true;
    }
    units.windows(needle.len()).any(|w| w == needle)
}

/// Strict `v === "lit"` for strings (units equality).
fn str_eq_value(v: &Value, lit: &str) -> bool {
    js_typeof(v) == "string"
        && js::string_units(v).is_some_and(|u| u == lit.encode_utf16().collect::<Vec<u16>>())
}

/// `m?.role === ROLE.X` — optional chaining + strict string equality.
fn role_is_value(m: &Value, role: &str) -> bool {
    match opt_get_value(m, "role") {
        Some(r) => str_eq_value(r, role),
        None => false,
    }
}

// ─── Exports ─────────────────────────────────────────────────────────────────

/// Port of `isAgentCapableRequest` (`open-sse/executors/cursor.js:81`).
pub fn is_agent_capable_request_value(
    body: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `body?.messages` — optional chaining, never throws.
    let messages = opt_get_value(&body, "messages");
    let items: &[Value] = match messages {
        Some(Value::Array(a)) => a.as_slice(),
        _ => return Ok(Value::Bool(false)),
    };
    if items.is_empty() {
        return Ok(Value::Bool(false));
    }
    // body.messages.every(...)
    for m in items {
        // `message?.content`
        let content = opt_get_value(m, "content");
        match content {
            Some(Value::Array(parts)) => {
                // content.every(isTextPart): `!part || part.type === "text" ||
                // typeof part === "string"`. `!part` short-circuits, so `part.type`
                // is only read on truthy values (primitives yield undefined).
                for part in parts {
                    let is_text_part = if !js_truthy_value(part) {
                        true
                    } else {
                        opt_get_value(part, "type").is_some_and(|t| str_eq_value(t, "text"))
                            || js_typeof(part) == "string"
                    };
                    if !is_text_part {
                        return Ok(Value::Bool(false));
                    }
                }
            }
            Some(c) => {
                // `message?.content == null || typeof message.content === "string"`
                if !(is_undef(c) || c.is_null() || js_typeof(c) == "string") {
                    return Ok(Value::Bool(false));
                }
            }
            None => {
                // `message?.content == null` → true → this message passes.
            }
        }
    }
    Ok(Value::Bool(true))
}

/// Port of `encodeKvClientMessage` (`open-sse/executors/cursor.js:242`).
pub fn encode_kv_client_message_value(
    kv_id: serde_json::Value,
    result_field: serde_json::Value,
    result_payload: serde_json::Value,
    metadata: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let mut parts: Vec<Vec<u8>> = Vec::new();
    // `if (kvId)` — JS truthiness.
    if js_truthy_value(&kv_id) {
        parts.push(encode_field_value(
            &Value::from(1),
            &Value::from(0),
            &kv_id,
        )?);
    }
    // `resultPayload || new Uint8Array()`
    let payload = if js_truthy_value(&result_payload) {
        result_payload.clone()
    } else {
        Value::Array(Vec::new())
    };
    parts.push(encode_field_value(
        &result_field,
        &Value::from(2),
        &payload,
    )?);
    // `metadata && metadata.length` — length via optional semantics; a
    // missing/non-numeric length is falsy.
    let meta_len = length_of_value(&metadata);
    let meta_len_truthy = meta_len.as_ref().is_some_and(js_truthy);
    if js_truthy_value(&metadata) && meta_len_truthy {
        parts.push(encode_field_value(
            &Value::from(4),
            &Value::from(2),
            &metadata,
        )?);
    }

    // agentMessage(3, concatBuffers(...parts)) = encodeField(3, LEN, bytes)
    let inner = concat_value(&parts);
    let agent_msg = encode_field_value(&Value::from(3), &Value::from(2), &bytes_marker(inner))?;

    // wrapConnectRPCFrame(payload, compress=false): flags + BE32 len + payload
    let mut frame = Vec::with_capacity(5 + agent_msg.len());
    frame.push(0u8);
    let n = agent_msg.len() as u32;
    frame.push((n >> 24) as u8);
    frame.push((n >> 16) as u8);
    frame.push((n >> 8) as u8);
    frame.push(n as u8);
    frame.extend(agent_msg);
    Ok(bytes_marker(frame))
}

/// Port of `tailOnlyCursorMessages` (`open-sse/executors/cursor.js:399`).
pub fn tail_only_cursor_messages_value(
    messages: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `if (!Array.isArray(messages) || messages.length === 0) return messages || [];`
    let items: &[Value] = match &messages {
        Value::Array(a) => a.as_slice(),
        _ => {
            return Ok(if js_truthy_value(&messages) {
                messages
            } else {
                Value::Array(Vec::new())
            });
        }
    };
    if items.is_empty() {
        return Ok(if js_truthy_value(&messages) {
            messages
        } else {
            Value::Array(Vec::new())
        });
    }

    // systemMessages: role === "system" && !String(content || "").includes("[9router]")
    let mut system_out: Vec<Value> = Vec::new();
    let mut chat: Vec<&Value> = Vec::new();
    for m in items {
        if role_is_value(m, "system") {
            // `String(message?.content || "")` — content falsy → "".
            let content = opt_get_value(m, "content")
                .cloned()
                .unwrap_or_else(js::undefined);
            let hay = if js_truthy_value(&content) {
                js_to_string_units(&content).unwrap_or_default()
            } else {
                Vec::new()
            };
            let needle: Vec<u16> = "[9router]".encode_utf16().collect();
            if !units_contains(&hay, &needle) {
                system_out.push(m.clone());
            }
        } else {
            chat.push(m);
        }
    }

    // anchor: last index with role user|tool
    let mut anchor: i64 = chat.len() as i64 - 1;
    for i in (0..chat.len()).rev() {
        if role_is_value(chat[i], "user") || role_is_value(chat[i], "tool") {
            anchor = i as i64;
            break;
        }
    }
    let tail_start = if anchor > 0
        && chat
            .get((anchor - 1) as usize)
            .is_some_and(|m| role_is_value(m, "assistant"))
    {
        anchor - 1
    } else {
        anchor
    };
    let start = tail_start.max(0) as usize;
    let tail: Vec<Value> = chat[start..].iter().map(|m| (*m).clone()).collect();

    let note_content = format!(
        "[9router] Long session: {} messages trimmed to the latest turn. Answer the current request; re-read files if needed.",
        items.len()
    );
    let mut note = Map::new();
    note.insert("role".to_string(), Value::String("system".into()));
    note.insert("content".to_string(), Value::String(note_content));

    let mut out = system_out;
    out.push(Value::Object(note));
    out.extend(tail);
    Ok(Value::Array(out))
}

fn agent_field(field: u64, wire: u64, value: &serde_json::Value) -> Result<Vec<u8>, String> {
    encode_field_value(
        &serde_json::Value::from(field),
        &serde_json::Value::from(wire),
        value,
    )
}

fn agent_string(field: u64, value: &str) -> Result<Vec<u8>, String> {
    agent_field(field, 2, &serde_json::Value::String(value.to_string()))
}

fn agent_message(field: u64, payload: Vec<u8>) -> Result<Vec<u8>, String> {
    agent_field(field, 2, &bytes_marker(payload))
}

fn agent_bool(field: u64, value: bool) -> Result<Vec<u8>, String> {
    agent_field(field, 0, &serde_json::Value::from(u64::from(value)))
}

/// `textFromContent` (`cursor.js:69`): string as-is; array parts with
/// `type === "text"` joined by `\n`.
fn text_from_content(content: Option<&serde_json::Value>) -> String {
    match content {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Array(parts)) => parts
            .iter()
            .filter(|p| p.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn role_of(m: &serde_json::Value) -> &str {
    m.get("role").and_then(|r| r.as_str()).unwrap_or_default()
}

/// `encodeHistoryMessage` (`cursor.js:83`); `None` when no text body.
fn encode_history_message(message: &serde_json::Value) -> Result<Option<Vec<u8>>, String> {
    let content = text_from_content(message.get("content"));
    let mut extras: Vec<String> = Vec::new();
    if role_of(message) == "assistant"
        && let Some(tcs) = message.get("tool_calls").and_then(|t| t.as_array())
    {
        for tc in tcs {
            let id = tc.get("id").and_then(|v| v.as_str()).unwrap_or_default();
            let name = tc
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("tool");
            let args = tc
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(|v| v.as_str())
                .unwrap_or("{}");
            extras.push(format!("[tool_call id={id} name={name} args={args}]"));
        }
    }
    if role_of(message) == "tool" {
        let id = message
            .get("tool_call_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        extras.push(format!("[tool_result id={id}]"));
    }
    let text_body = [content]
        .into_iter()
        .chain(extras)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if text_body.is_empty() {
        return Ok(None);
    }
    let text = agent_string(1, &text_body)?;
    let inner = agent_message(1, agent_message(1, text)?)?;
    if role_of(message) == "assistant" {
        Ok(Some(agent_message(2, inner)?))
    } else {
        Ok(Some(agent_message(1, inner)?))
    }
}

/// Port of `buildAgentRunFrame` (`open-sse/executors/cursor.js:105`):
/// system text folds into the current user message, history is encoded,
/// MCP tools via `cursor_protobuf::encode_mcp_tools`, result wrapped in a
/// Connect-RPC frame (`wrapConnectRPCFrame`, uncompressed). Returns the
/// frame as a `$bytes` marker.
pub fn build_agent_run_frame(
    messages: serde_json::Value,
    model: serde_json::Value,
    tools: Option<serde_json::Value>,
    reasoning_effort: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let empty: Vec<serde_json::Value> = Vec::new();
    let msgs = messages.as_array().unwrap_or(&empty);
    let system = msgs
        .iter()
        .filter(|m| role_of(m) == "system")
        .map(|m| text_from_content(m.get("content")))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let chat: Vec<&serde_json::Value> = msgs.iter().filter(|m| role_of(m) != "system").collect();
    let current_index = chat.iter().rposition(|m| role_of(m) == "user");
    let current = match current_index {
        Some(i) => Some(chat[i]),
        None => chat.last().copied(),
    };
    let history_end = current_index.unwrap_or_else(|| chat.len().saturating_sub(1));
    let mut history: Vec<Vec<u8>> = Vec::new();
    for m in &chat[..history_end.min(chat.len())] {
        if let Some(enc) = encode_history_message(m)? {
            history.push(enc);
        }
    }
    let raw_user = current
        .map(|c| text_from_content(c.get("content")))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Continue.".to_string());
    let user_text = if system.is_empty() {
        raw_user
    } else {
        format!("{system}\n\n{raw_user}")
    };
    let mut user_message = Vec::new();
    user_message.extend(agent_string(1, &user_text)?);
    user_message.extend(agent_string(2, &crate::entropy::random_uuid())?);
    user_message.extend(agent_message(3, Vec::new())?);
    user_message.extend(agent_field(4, 0, &serde_json::Value::from(1u64))?);

    let mut user_action = agent_message(1, user_message)?;
    if !history.is_empty() {
        let mut hist = Vec::new();
        for entry in history {
            hist.extend(agent_message(1, entry)?);
        }
        user_action.extend(agent_message(7, hist)?);
    }
    let conversation_action = agent_message(1, user_action)?;

    let model_str = model.as_str().unwrap_or_default().to_string();
    let effort_raw = reasoning_effort
        .as_ref()
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_lowercase();
    let effort = match effort_raw.as_str() {
        "ultra" => "max",
        "minimal" => "low",
        other => other,
    };
    let mut requested_model = agent_string(1, &model_str)?;
    requested_model.extend(agent_bool(7, true)?);
    if !effort.is_empty() && effort != "none" {
        let key = if model_str.to_lowercase().contains("gpt-") {
            "reasoning"
        } else {
            "effort"
        };
        let mut param = agent_string(1, key)?;
        param.extend(agent_string(2, effort)?);
        requested_model.extend(agent_message(3, param)?);
    }
    let mut model_details = agent_string(1, &model_str)?;
    model_details.extend(agent_string(3, &model_str)?);
    model_details.extend(agent_string(4, &model_str)?);

    let tools_value = tools.unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
    let mcp = crate::cursor_protobuf::encode_mcp_tools(&tools_value)?;
    let mcp_bytes = marker_bytes(&mcp).unwrap_or_default();

    let mut run_request = agent_message(1, Vec::new())?;
    run_request.extend(agent_message(2, conversation_action)?);
    run_request.extend(agent_message(3, model_details)?);
    if !mcp_bytes.is_empty() {
        run_request.extend(agent_message(4, mcp_bytes)?);
    }
    run_request.extend(agent_message(9, requested_model)?);

    let payload = agent_message(1, run_request)?;
    // wrapConnectRPCFrame(payload, false): flags byte + BE u32 length.
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(0u8);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend(payload);
    Ok(bytes_marker(frame))
}
