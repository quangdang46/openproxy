#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// JS `ERR_INVALID_ARG_TYPE` message for a truthy non-string HMAC key.
pub const HMAC_KEY_TYPE_ERROR: &str = "The \"key\" argument must be of type string or an instance of ArrayBuffer, Buffer, TypedArray, DataView, KeyObject, or CryptoKey.";

/// V8 error for property access on `null`/`undefined` bodies.
pub const MESSAGES_TYPE_ERROR: &str = "Cannot read properties of null (reading 'messages')";

/// Parameters of `createIFlowSignature` (`iflow.js:29–35`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureInput {
    pub user_agent: String,
    pub session_id: String,
    pub timestamp: String,
    pub api_key: String,
}

impl SignatureInput {
    /// Typed constructor: the payload components are strings in real use.
    pub fn new(
        user_agent: impl Into<String>,
        session_id: impl Into<String>,
        timestamp: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self {
            user_agent: user_agent.into(),
            session_id: session_id.into(),
            timestamp: timestamp.into(),
            api_key: api_key.into(),
        }
    }

    /// Decode a recorded call, preserving the JS `ToString` coercions of
    /// the original template literal. `None` means a wire marker whose
    /// JS value is not representable as plain JSON (skip in replay).
    /// `$undefined` is honored as a falsy value.
    pub fn from_json(args: &[Value]) -> Option<Self> {
        let [user_agent, session_id, timestamp, api_key] = args else {
            return None;
        };
        fn js_string(v: &Value) -> Option<String> {
            match v {
                Value::Null => Some("null".into()),
                Value::Bool(b) => Some(b.to_string()),
                Value::Number(n) => Some(number_to_string(n.as_f64()?)),
                Value::String(s) => Some(s.clone()),
                Value::Array(a) => a
                    .iter()
                    .map(|item| {
                        if item.is_null() || is_undefined(item) {
                            Some(String::new())
                        } else {
                            js_string(item)
                        }
                    })
                    .collect::<Option<Vec<_>>>()
                    .map(|parts| parts.join(",")),
                Value::Object(o) if o.len() == 1 && o.contains_key("$undefined") => {
                    Some("undefined".into())
                }
                Value::Object(_) => Some("[object Object]".into()),
            }
        }
        Some(Self {
            user_agent: js_string(user_agent)?,
            session_id: js_string(session_id)?,
            timestamp: js_string(timestamp)?,
            api_key: js_string(api_key)?,
        })
    }
}

/// Falsy `apiKey` returns `""` in the original; truthy non-string keys
/// throw before the payload is built. `from_json` has already coerced
/// plain-JSON arguments, so this only rejects wire-level non-strings.
fn falsy_json(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64().is_none_or(|f| f == 0.0 || f.is_nan()),
        Value::String(s) => s.is_empty(),
        Value::Array(_) => false,
        Value::Object(o) => o.len() == 1 && o.contains_key("$undefined"),
    }
}

fn received_desc(v: &Value) -> Option<String> {
    match v {
        Value::Array(_) => Some("Received an instance of Array".into()),
        Value::Bool(b) => Some(format!("Received type boolean ({b})")),
        Value::Number(n) => Some(format!(
            "Received type number ({})",
            number_to_string(n.as_f64()?)
        )),
        Value::Object(o) if o.len() == 1 && o.contains_key("$undefined") => {
            Some("Received type undefined (undefined)".into())
        }
        Value::Object(_) => Some("Received an instance of Object".into()),
        _ => None,
    }
}

/// Replay-only variant: accepts the raw corpus arguments and reproduces
/// the original's falsy-key and `ERR_INVALID_ARG_TYPE` behavior.
pub fn signature_from_json(args: &[Value]) -> Result<Option<String>, String> {
    let Some(api_key) = args.get(3) else {
        return Ok(None);
    };
    if falsy_json(api_key) {
        return Ok(Some(String::new()));
    }
    if !matches!(api_key, Value::String(_)) {
        return Err(format!(
            "{HMAC_KEY_TYPE_ERROR} {}",
            received_desc(api_key).unwrap_or_else(|| "Received an instance of Object".into())
        ));
    }
    SignatureInput::from_json(args)
        .map(|input| Ok(Some(create_iflow_signature(&input))))
        .unwrap_or(Ok(None))
}

/// HMAC-SHA256 (RFC 2104), lowercase hex — key longer than one block is
/// first hashed (Node's `createHmac("sha256", key)` semantics).
fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = Sha256::digest(key);
        k[..32].copy_from_slice(&digest);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Port of `createIFlowSignature` (`iflow.js:29–35`).
///
/// An empty `api_key` returns `""` (the original's `if (!apiKey)`).
/// Otherwise the payload is `"<user_agent>:<session_id>:<timestamp>"`.
pub fn create_iflow_signature(input: &SignatureInput) -> String {
    if input.api_key.is_empty() {
        return String::new();
    }
    let payload = format!(
        "{}:{}:{}",
        input.user_agent, input.session_id, input.timestamp
    );
    hmac_sha256_hex(input.api_key.as_bytes(), payload.as_bytes())
}

/// Port of `transformRequest` (`iflow.js:99–105`).
///
/// `stream && body.messages && !body.stream_options` → insert
/// `{ include_usage: true }`. Plain-JSON truthiness; `null` body with
/// truthy `stream` reproduces the original's V8 property-access throw.
pub fn transform_request(body: Value, stream: bool) -> Result<Value, String> {
    if !stream {
        return Ok(body);
    }
    let messages = match &body {
        Value::Null => return Err(MESSAGES_TYPE_ERROR.into()),
        Value::Object(_) if is_undefined(&body) => {
            return Err("Cannot read properties of undefined (reading 'messages')".into());
        }
        Value::Object(o) => o.get("messages"),
        _ => None,
    };
    if !messages.is_some_and(js_truthy) {
        return Ok(body);
    }
    if body
        .as_object()
        .is_some_and(|o| o.get("stream_options").is_some_and(js_truthy))
    {
        return Ok(body);
    }
    // JSON.parse(JSON.stringify(body)) — the input is already JSON.
    let mut clone = body.clone();
    if let Value::Object(o) = &mut clone {
        let mut stream_options = Map::new();
        stream_options.insert("include_usage".into(), json!(true));
        o.insert("stream_options".into(), Value::Object(stream_options));
    }
    Ok(clone)
}

/// Replay helper: decode the corpus's `stream` marker and body, then
/// call [`transform_request`]. `None` means an unrepresentable wire
/// marker in an argument.
pub fn transform_request_from_json(args: &[Value]) -> Option<Result<Value, String>> {
    let [_, body, stream, _] = args else {
        return None;
    };
    if has_unsupported_marker(body) || has_unsupported_marker(stream) {
        return None;
    }
    let stream = match stream {
        Value::Object(o) if o.len() == 1 && o.contains_key("$undefined") => false,
        _ => js_truthy(stream),
    };
    let body = if is_undefined(body) {
        Value::Null
    } else {
        body.clone()
    };
    Some(transform_request(body, stream))
}

fn is_undefined(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)))
}

fn has_unsupported_marker(v: &Value) -> bool {
    match v {
        Value::Object(o) => {
            if o.len() == 1
                && o.keys()
                    .next()
                    .is_some_and(|k| k.starts_with('$') && k != "$undefined")
            {
                return true;
            }
            o.values().any(has_unsupported_marker)
        }
        Value::Array(a) => a.iter().any(has_unsupported_marker),
        _ => false,
    }
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => !is_undefined(v),
    }
}

fn number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if n == 0.0 {
        return "0".into();
    }
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        return (n as i64).to_string();
    }
    let json = serde_json::to_string(&n).unwrap_or_default();
    let (sign, json) = match json.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", json.as_str()),
    };
    let (mantissa, exponent) = match json.find(['e', 'E']) {
        Some(i) => (&json[..i], json[i + 1..].parse::<i64>().unwrap_or(0)),
        None => (json, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{int}{frac}");
    let lead = all.len() - all.trim_start_matches('0').len();
    let digits = all[lead..].trim_end_matches('0');
    let exp = exponent + (int.len() - lead - 1) as i64;
    if (-6..21).contains(&exp) {
        let point = lead as i64 + exp;
        if point <= 0 {
            format!("{sign}0.{}{}", "0".repeat((-point) as usize), digits)
        } else if (point as usize) >= digits.len() {
            format!(
                "{sign}{}{}",
                digits,
                "0".repeat(point as usize - digits.len())
            )
        } else {
            let point = point as usize;
            format!("{sign}{}.{}", &digits[..point], &digits[point..])
        }
    } else {
        let mantissa = if digits.len() == 1 {
            digits.to_string()
        } else {
            format!("{}.{}", &digits[..1], &digits[1..])
        };
        format!("{sign}{mantissa}e{}{exp}", if exp >= 0 { "+" } else { "" })
    }
}

// ---- ported engine section ----

use js_values::js;
/// JS truthiness of a JSON value (undefined marker counts as falsy).
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        // Arrays and objects are always truthy in JS, even when empty.
        Value::Array(_) => true,
        Value::Object(o) => !(o.len() == 1 && o.contains_key("$undefined")),
    }
}

/// JS `ToString` for template-literal interpolation.
fn to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|item| {
                // Array#join renders null/undefined as "" and recurses.
                if item.is_null() || js::is_undefined(item) {
                    String::new()
                } else {
                    to_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if o.len() == 1 && o.contains_key("$undefined") {
                "undefined".to_string()
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

/// Node ERR_INVALID_ARG_TYPE "Received …" clause for the observed types.
fn received_desc_value(v: &Value) -> String {
    match v {
        Value::Array(_) => "Received an instance of Array".to_string(),
        Value::Object(o) => {
            if o.len() == 1 && o.contains_key("$undefined") {
                "Received type undefined (undefined)".to_string()
            } else {
                "Received an instance of Object".to_string()
            }
        }
        Value::Bool(b) => format!("Received type boolean ({b})"),
        Value::Number(n) => format!(
            "Received type number ({})",
            js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
        ),
        // Unreachable: strings returned earlier, null/undefined are falsy.
        Value::String(_) | Value::Null => "Received an instance of Object".to_string(),
    }
}

/// HMAC-SHA256 (RFC 2104) keyed by `key`, message `msg`, lowercase hex.
fn hmac_sha256_hex_value(key: &[u8], msg: &[u8]) -> String {
    const BLOCK_ENGINE: usize = 64;
    let mut k = [0u8; BLOCK_ENGINE];
    if key.len() > BLOCK_ENGINE {
        let d = Sha256::digest(key);
        k[..32].copy_from_slice(&d);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_ENGINE];
    let mut opad = [0x5cu8; BLOCK_ENGINE];
    for i in 0..BLOCK_ENGINE {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Port of `createIFlowSignature` (`oracle.mjs`): `!apiKey` → `""`;
/// payload is the template literal `${userAgent}:${sessionID}:${timestamp}`;
/// HMAC key/message are the JS string forms (UTF-8).
pub fn create_i_flow_signature(
    user_agent: Value,
    session_id: Value,
    timestamp: Value,
    api_key: Value,
) -> Result<Value, String> {
    if !truthy(&api_key) {
        return Ok(json!(""));
    }
    // `crypto.createHmac("sha256", apiKey)` throws ERR_INVALID_ARG_TYPE for a
    // truthy non-string key before any hashing happens.
    if !matches!(api_key, Value::String(_)) {
        return Err(format!(
            "The \"key\" argument must be of type string or an instance of ArrayBuffer, Buffer, TypedArray, DataView, KeyObject, or CryptoKey. {}",
            received_desc_value(&api_key)
        ));
    }
    let payload = format!(
        "{}:{}:{}",
        to_string(&user_agent),
        to_string(&session_id),
        to_string(&timestamp)
    );
    Ok(json!(hmac_sha256_hex_value(
        to_string(&api_key).as_bytes(),
        payload.as_bytes()
    )))
}

/// Port of `transformRequest` (`oracle.mjs`): clone, then
/// `if (stream && body.messages && !body.stream_options)
///    body.stream_options = { include_usage: true }`.
pub fn transform_request_value(
    model: Value,
    body: Value,
    stream: Value,
    credentials: Value,
) -> Result<Value, String> {
    let _ = (&model, &credentials);
    // JSON.parse(JSON.stringify(body)) — the wire value is already JSON, so a
    // deep clone is the observable equivalent.
    let mut clone = body.clone();
    if truthy(&stream) {
        // `body.messages` — null/undefined throw the V8 TypeError; other
        // primitives box and yield undefined(falsy).
        let messages = match &clone {
            Value::Null => return Err("Cannot read properties of null (reading 'messages')".into()),
            Value::Object(o) if o.len() == 1 && o.contains_key("$undefined") => {
                return Err("Cannot read properties of undefined(reading 'messages')".into());
            }
            Value::Object(o) => o.get("messages").cloned(),
            _ => None,
        };
        if messages.as_ref().map(truthy).unwrap_or(false)
            && let Value::Object(o) = &mut clone
        {
            let has_stream_options = o.get("stream_options").map(|v| !truthy(v)).unwrap_or(true);
            if has_stream_options {
                let mut so = Map::new();
                so.insert("include_usage".to_string(), json!(true));
                o.insert("stream_options".to_string(), Value::Object(so));
            }
        }
    }
    Ok(clone)
}
