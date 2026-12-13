//! PKCE challenge + console UI printers (`oauth/utils/pkce.js`, `ui.js`).

use serde_json::Value;
use sha2::Digest;

// ---- ported exports ------------------------------------------------------------

/// Port of `generateCodeChallenge` (`src/lib/oauth/utils/pkce.js:15`).
pub fn generate_code_challenge(verifier: &Value) -> Result<String, String> {
    let bytes = update_bytes(verifier).ok_or_else(|| {
        format!(
            "The \"data\" argument must be of type string or an instance of Buffer, TypedArray, or DataView. {}",
            invalid_data_received(verifier)
        )
    })?;
    let digest = sha2::Sha256::digest(&bytes);
    Ok(base64url_encode(&digest))
}

/// Port of `success` (`src/lib/oauth/utils/ui.js:8`) — `chalk.green` is
/// the identity without color; `console.log` appends one `\n`.
pub fn success(message: &Value) -> String {
    format!("\n\u{2713} {}\n\n", js_to_string(message))
}

/// Port of `error` (`src/lib/oauth/utils/ui.js:12`).
pub fn error(message: &Value) -> String {
    format!("\n\u{2717} {}\n\n", js_to_string(message))
}

/// Port of `info` (`src/lib/oauth/utils/ui.js:16`).
pub fn info(message: &Value) -> String {
    format!("\n{}\n\n", js_to_string(message))
}

/// Port of `warn` (`src/lib/oauth/utils/ui.js:20`).
pub fn warn(message: &Value) -> String {
    format!("\n\u{26a0} {}\n\n", js_to_string(message))
}

/// Port of `gray` (`src/lib/oauth/utils/ui.js:24`).
pub fn gray(message: &Value) -> String {
    format!("{}\n", js_to_string(message))
}

/// Port of `printSection` (`src/lib/oauth/utils/ui.js:32`) — same shape
/// as `info` (`chalk.blue` is also the identity without color).
pub fn print_section(title: &Value) -> String {
    format!("\n{}\n\n", js_to_string(title))
}

/// Port of `printKeyValue` (`src/lib/oauth/utils/ui.js:36`). `isSuccess`
/// only selected chalk colors — dropped (see module docs).
pub fn print_key_value(key: &Value, value: &Value) -> String {
    format!("  {}: {}\n", js_to_string(key), js_to_string(value))
}

/// Port of `printList` (`src/lib/oauth/utils/ui.js:41`). `is_success` is
/// the JS-truthy flag picking the ✓/✗ glyph.
pub fn print_list(items: &Value, is_success: bool) -> Result<String, String> {
    if is_nullish(items) {
        let name = if items.is_null() { "null" } else { "undefined" };
        return Err(format!(
            "Cannot read properties of {name} (reading 'forEach')"
        ));
    }
    let Value::Array(list) = items else {
        return Err("items.forEach is not a function".to_string());
    };
    let symbol = if is_success { '\u{2713}' } else { '\u{2717}' };
    let mut out = String::new();
    for item in list {
        out.push_str("  ");
        out.push(symbol);
        out.push(' ');
        out.push_str(&js_to_string(item));
        out.push('\n');
    }
    Ok(out)
}

// ---- JS-semantics helpers (marker-aware, from port.rs) ------------------------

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
            if string_units(v).is_some() {
                "string"
            } else if as_number(v).is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if is_undefined(v) {
                "undefined"
            } else {
                "object"
            }
        }
    }
}

fn is_undef(v: &Value) -> bool {
    is_undefined(v)
}

fn is_nullish(v: &Value) -> bool {
    v.is_null() || is_undef(v)
}

/// `String(v)` / template `${v}` for the JSON-representable subset, as UTF-16
/// units so lone surrogates survive until the final (lossy) UTF-8 write —
/// `stdout` is a Rust `String` and cannot hold them anyway.
fn js_to_string_units(v: &Value) -> Option<Vec<u16>> {
    match js_typeof(v) {
        "undefined" => Some("undefined".encode_utf16().collect()),
        "object" => {
            if v.is_null() {
                Some("null".encode_utf16().collect())
            } else if let Some(units) = string_units(v) {
                Some(units)
            } else if marker(v, "$date").is_some() {
                Some("Invalid Date".encode_utf16().collect())
            } else if marker(v, "$map").is_some() {
                Some("[object Map]".encode_utf16().collect())
            } else if marker(v, "$set").is_some() {
                Some("[object Set]".encode_utf16().collect())
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .map(|s| s.encode_utf16().collect())
            } else if marker(v, "$bytes").is_some() || marker(v, "$buffer").is_some() {
                let bytes = marker(v, "$bytes")
                    .or_else(|| marker(v, "$buffer"))
                    .and_then(|b| b.as_array())
                    .cloned()
                    .unwrap_or_default();
                Some(
                    bytes
                        .iter()
                        .map(|b| {
                            as_number(b)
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
            } else {
                match v {
                    Value::Array(items) => {
                        // Array#toString = join(",") — null/undefined → "".
                        let mut out = String::new();
                        for (i, x) in items.iter().enumerate() {
                            if i > 0 {
                                out.push(',');
                            }
                            if !is_nullish(x) {
                                out.push_str(&js_to_string(x));
                            }
                        }
                        Some(out.encode_utf16().collect())
                    }
                    Value::Object(_) => Some("[object Object]".encode_utf16().collect()),
                    _ => None,
                }
            }
        }
        "number" => Some(
            number_to_string(as_number(v).unwrap_or(f64::NAN))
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
        "string" => Some(string_units(v).unwrap_or_default()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(|s| s.encode_utf16().collect()),
        _ => None,
    }
}

fn js_to_string(v: &Value) -> String {
    js_to_string_units(v)
        .map(|u| String::from_utf16_lossy(&u))
        .unwrap_or_default()
}

/// Node's `ERR_INVALID_ARG_TYPE` "Received …" tail for `Hash.update(data)`
/// when `data` is not string/Buffer/TypedArray/DataView.
fn invalid_data_received(v: &Value) -> String {
    match js_typeof(v) {
        "undefined" => "Received undefined".to_string(),
        "object" => {
            if v.is_null() {
                "Received null".to_string()
            } else if matches!(v, Value::Array(_)) {
                "Received an instance of Array".to_string()
            } else {
                "Received an instance of Object".to_string()
            }
        }
        "boolean" => format!(
            "Received type boolean ({})",
            if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            }
        ),
        "number" => {
            let n = as_number(v).unwrap_or(f64::NAN);
            // util.inspect prints -0 as "-0" (String(-0) is "0").
            let s = if n == 0.0 && n.is_sign_negative() {
                "-0".to_string()
            } else {
                number_to_string(n)
            };
            format!("Received type number ({s})")
        }
        "bigint" => {
            let digits = marker(v, "$bigint").and_then(|b| b.as_str()).unwrap_or("");
            format!("Received type bigint ({digits}n)")
        }
        // INFALLIBLE: `update_bytes` accepts every string, so
        // `invalid_data_received` is only reached for non-strings.
        "string" => unreachable!("strings are valid `data`"),
        _ => "Received an instance of Object".to_string(),
    }
}

/// The raw bytes `crypto.createHash().update(data)` consumes: UTF-8 for
/// strings (Node replaces lone surrogates with U+FFFD, as `from_utf16_lossy`
/// does), the element bytes for Buffer/TypedArray/DataView markers.
fn update_bytes(v: &Value) -> Option<Vec<u8>> {
    match js_typeof(v) {
        "string" => {
            Some(String::from_utf16_lossy(&string_units(v).unwrap_or_default()).into_bytes())
        }
        "object" => {
            if v.is_null() {
                return None;
            }
            marker(v, "$bytes")
                .or_else(|| marker(v, "$buffer"))
                .map(|bytes| {
                    bytes
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .map(|b| {
                                    as_number(b)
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
                })
        }
        _ => None,
    }
}

/// RFC 4648 base64url without padding — Node's `digest("base64url")`.
fn base64url_encode(bytes: &[u8]) -> String {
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

// ---- wire-marker JS-semantics helpers (plain-JSON + recorded markers) -------

/// `{"$undefined":true}` — the JS `undefined` marker.
fn is_undefined(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.get("$undefined") == Some(&Value::Bool(true)))
}

/// The UTF-16 code units of a string value, plain or `{"$utf16":[…]}`.
fn string_units(value: &Value) -> Option<Vec<u16>> {
    match value {
        Value::String(s) => Some(s.encode_utf16().collect()),
        Value::Object(o) if o.len() == 1 => o
            .get("$utf16")?
            .as_array()?
            .iter()
            .map(|u| u.as_u64().and_then(|u| u16::try_from(u).ok()))
            .collect(),
        _ => None,
    }
}

/// `{"$num": "…"}` → f64 (NaN/±Infinity/-0), plus plain JSON numbers.
fn as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::Object(o) if o.len() == 1 => match o.get("$num")?.as_str()? {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            "-0" => Some(-0.0),
            _ => None,
        },
        _ => None,
    }
}

/// JS `Number.prototype.toString()` — copied from the scaffold's
/// `src/js.rs` (same implementation used across crates).
fn number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if x == 0.0 {
        return "0".into();
    }
    if x.fract() == 0.0 && x.abs() < 9007199254740992.0 {
        return (x as i64).to_string();
    }
    let json = serde_json::to_string(&x).unwrap_or_default();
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
    let k = digits.len() as i64;
    let n = int.len() as i64 - lead as i64 + exponent;
    let mut out = String::with_capacity(digits.len() + 8);
    out.push_str(sign);
    if k <= n && n <= 21 {
        out.push_str(digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        out.push_str(digits);
    } else {
        let e = n - 1;
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if e < 0 { '-' } else { '+' });
        out.push_str(&e.abs().to_string());
    }
    out
}
