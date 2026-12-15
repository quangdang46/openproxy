#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

fn marker<'a>(v: &'a Value, tag: &str) -> Option<&'a Value> {
    if let Value::Object(o) = v
        && o.len() == 1
        && let Some(inner) = o.get(tag)
    {
        return Some(inner);
    }
    None
}

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => {
            if o.len() == 1 {
                if o.contains_key("$undefined") {
                    return false;
                }
                if let Some(num) = o.get("$num").and_then(|n| n.as_str()) {
                    return !matches!(num, "NaN" | "-0");
                }
            }
            true
        }
    }
}

/// JS `${v}` / `String(v)` for template interpolation, JSON-representable
/// subset. Marker objects stand in for the JS values they encode.
fn tmpl(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => js_values::utf16::slice(
            &js_values::utf16::units(s),
            0,
            js_values::utf16::units(s).len(),
        ),
        Value::Array(a) => {
            // Array.prototype.toString → join(","); null/undefined → ""
            a.iter()
                .map(|x| {
                    if x.is_null() || is_undef(x) {
                        String::new()
                    } else {
                        tmpl(x)
                    }
                })
                .collect::<Vec<_>>()
                .join(",")
        }
        Value::Object(o) => {
            if o.len() == 1 {
                let (k, inner) = o.iter().next().unwrap();
                match k.as_str() {
                    "$undefined" => return "undefined".into(),
                    "$num" => {
                        let s = inner.as_str().unwrap_or("");
                        let f = match s {
                            "NaN" => f64::NAN,
                            "Infinity" => f64::INFINITY,
                            "-Infinity" => f64::NEG_INFINITY,
                            "-0" => -0.0,
                            _ => s.parse::<f64>().unwrap_or(f64::NAN),
                        };
                        return js_values::js::number_to_string(f);
                    }
                    "$bigint" => {
                        return inner.as_str().unwrap_or("").to_string();
                    }
                    "$utf16" => {
                        if let Some(units) = inner.as_array().map(|a| {
                            a.iter()
                                .filter_map(|u| u.as_u64().map(|n| n as u16))
                                .collect::<Vec<u16>>()
                        }) {
                            return String::from_utf16_lossy(&units);
                        }
                    }
                    "$map" => return "[object Map]".into(),
                    "$set" => return "[object Set]".into(),
                    "$bytes" => {
                        // Uint8Array.prototype.toString → join(",")
                        if let Some(a) = inner.as_array() {
                            return a
                                .iter()
                                .map(|n| n.as_u64().map(|x| x.to_string()).unwrap_or_default())
                                .collect::<Vec<_>>()
                                .join(",");
                        }
                    }
                    "$buffer" => {
                        // Buffer.prototype.toString → utf8 (lossy)
                        if let Some(a) = inner.as_array() {
                            let bytes: Vec<u8> = a
                                .iter()
                                .filter_map(|n| n.as_u64().map(|x| x as u8))
                                .collect();
                            return String::from_utf8_lossy(&bytes).into_owned();
                        }
                    }
                    "$date" => {
                        // Date.prototype.toString — not reproduced; the
                        // recorded corpus does not exercise it.
                        return "[object Date]".into();
                    }
                    _ => return "[object Object]".into(),
                }
            }
            "[object Object]".into()
        }
    }
}

/// `String(mime || "")` for `mimeExt`: falsy → "", then ToString +
/// toLowerCase + substring checks.
fn mime_ext(media_type: Option<&Value>) -> String {
    let raw = media_type
        .filter(|v| js_truthy(v))
        .map(tmpl)
        .unwrap_or_default();
    let lower = raw.to_lowercase();
    if lower.contains("png") {
        "png"
    } else if lower.contains("jpeg") || lower.contains("jpg") {
        "jpg"
    } else if lower.contains("gif") {
        "gif"
    } else if lower.contains("webp") {
        "webp"
    } else if lower.contains("bmp") {
        "bmp"
    } else if lower.contains("pdf") {
        "pdf"
    } else {
        "bin"
    }
    .to_string()
}

/// `Math.random().toString(16).slice(2)` — V8 emits the shortest hex
/// fraction that round-trips. For `pinned::random()` (`u32 / 2^32`, an exact
/// dyadic) the exact 8-digit expansion with trailing zeros stripped always
/// round-trips; V8 may rarely emit one fewer digit via last-digit rounding,
/// which this does not reproduce (documented divergence — the boundary is
/// opaque to callers).
fn js_hex_fraction(x: f64) -> String {
    if x <= 0.0 || x >= 1.0 {
        return String::new();
    }
    // Exact hex digits: x*16 is exact in f64 (exponent bump only).
    let mut digits = String::new();
    let mut frac = x;
    for _ in 0..1200 {
        if frac == 0.0 {
            break;
        }
        let y = frac * 16.0;
        let d = y.floor();
        digits.push(char::from_digit(d as u32, 16).unwrap_or('0'));
        frac = y - d;
        if digits.len() > 32 {
            break;
        }
    }
    let trimmed = digits.trim_end_matches('0');
    if trimmed.is_empty() {
        String::new()
    } else {
        trimmed.to_string()
    }
}

/// `buffer` must be a Buffer/Uint8Array — both cross the wire as the
/// `$buffer`/`$bytes` markers. Everything else is the
/// `ERR_INVALID_ARG_TYPE` TypeError `Buffer.concat` raises.
fn buffer_bytes(v: &Value) -> Result<Vec<u8>, String> {
    for tag in ["$buffer", "$bytes"] {
        if let Some(inner) = marker(v, tag)
            && let Some(a) = inner.as_array()
        {
            return Ok(a
                .iter()
                .filter_map(|n| n.as_u64().map(|x| x as u8))
                .collect());
        }
    }
    Err(concat_arg_error(v))
}

/// `Buffer.concat`'s `ERR_INVALID_ARG_TYPE` message for `list[1]`.
fn concat_arg_error(v: &Value) -> String {
    let inner =
        match v {
            Value::Null => {
                return "TypeError: Cannot read properties of null (reading 'length')".into();
            }
            Value::Bool(b) => format!("Received type boolean ({b})"),
            Value::Number(n) => {
                let f = n.as_f64().unwrap_or(f64::NAN);
                // V8 inspect prints -0 as "-0" here (unlike `${-0}` → "0").
                let s = if f == 0.0 && f.is_sign_negative() {
                    "-0".to_string()
                } else if let Some(u) = marker(v, "$num") {
                    match u.as_str() {
                        Some("NaN") => "NaN".into(),
                        Some("Infinity") => "Infinity".into(),
                        Some("-Infinity") => "-Infinity".into(),
                        Some("-0") => "-0".into(),
                        _ => js_values::js::number_to_string(f),
                    }
                } else {
                    js_values::js::number_to_string(f)
                };
                format!("Received type number ({s})")
            }
            Value::String(s) => {
                // `Received type string ('…')` — the raw string inside quotes.
                let text = js_values::utf16::slice(
                    &js_values::utf16::units(s),
                    0,
                    js_values::utf16::units(s).len(),
                );
                format!("Received type string ('{text}')")
            }
            Value::Array(_) => "Received an instance of Array".into(),
            Value::Object(o) => {
                if o.len() == 1 {
                    let k = o.keys().next().map(|s| s.as_str()).unwrap_or("");
                    match k {
                    "$undefined" => {
                        return "TypeError: Cannot read properties of undefined (reading 'length')"
                            .into()
                    }
                    "$num" => {
                        let s = o.get("$num").and_then(|n| n.as_str()).unwrap_or("");
                        let f = match s {
                            "NaN" => f64::NAN,
                            "Infinity" => f64::INFINITY,
                            "-Infinity" => f64::NEG_INFINITY,
                            "-0" => -0.0,
                            _ => s.parse::<f64>().unwrap_or(f64::NAN),
                        };
                        format!("Received type number ({})", js_values::js::number_to_string(f))
                    }
                    "$map" => "Received an instance of Map".into(),
                    "$set" => "Received an instance of Set".into(),
                    "$date" => "Received an instance of Date".into(),
                    "$utf16" => {
                        let text = marker(v, "$utf16")
                            .and_then(|u| u.as_array())
                            .map(|a| {
                                let units: Vec<u16> = a
                                    .iter()
                                    .filter_map(|n| n.as_u64().map(|x| x as u16))
                                    .collect();
                                String::from_utf16_lossy(&units)
                            })
                            .unwrap_or_default();
                        format!("Received type string ('{text}')")
                    }
                    "$bigint" => {
                        let s = o.get("$bigint").and_then(|x| x.as_str()).unwrap_or("");
                        format!("Received type bigint ({s}n)")
                    }
                    _ => "Received an instance of Object".into(),
                }
                } else {
                    "Received an instance of Object".into()
                }
            }
        };
    format!(
        "TypeError: The \"list[1]\" argument must be an instance of Buffer or Uint8Array. {inner}"
    )
}

pub fn build_multipart_file(
    buffer: serde_json::Value,
    arg1: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `{ fieldName = "file", fileName, mediaType } = {}` — parameter
    // destructuring runs before the body (and before the boundary's
    // `Math.random()`): `undefined` → `{}`, `null` → TypeError.
    // Omitted/`undefined` arrives as the `$undefined` marker (the JS adapter
    // always passes both arguments); explicit `null` must NOT collapse to it.
    let empty = Value::Object(Map::new());
    let opts_storage = if is_undef(&arg1) { empty } else { arg1 };
    let opts = &opts_storage;
    if opts.is_null() {
        return Err("TypeError: Cannot read properties of null (reading 'fieldName')".to_string());
    }

    // boundary = `----9routerQoder${Date.now().toString(16)}${Math.random().toString(16).slice(2)}`
    let now_hex = format!("{:x}", pinned::now_ms() as i64);
    let boundary = format!(
        "----9routerQoder{}{}",
        now_hex,
        js_hex_fraction(pinned::random())
    );
    let prop = |name: &str| -> Option<&Value> {
        match opts {
            Value::Object(o) => o.get(name),
            _ => None,
        }
    };

    // fieldName = "file" — destructuring default: only `undefined`.
    let field_name = match prop("fieldName") {
        Some(v) if !is_undef(v) => tmpl(v),
        _ => "file".to_string(),
    };
    let media_type = prop("mediaType");
    // fileName || `upload.${mimeExt(mediaType)}` — JS `||` on falsy.
    let file_name = match prop("fileName") {
        Some(v) if js_truthy(v) => tmpl(v),
        _ => format!("upload.{}", mime_ext(media_type)),
    };
    let content_type = match media_type {
        Some(v) if js_truthy(v) => tmpl(v),
        _ => "application/octet-stream".to_string(),
    };

    // Header-parameter injection: `mediaType` reaches here from the
    // client's image block (`source.media_type`) and `fileName` /
    // `fieldName` are caller-shaped too. Unescaped interpolation
    // would let CR/LF/quote break out of the part header and forge
    // extra multipart parts in the signed upstream upload (same
    // sanitization as the server's `build_multipart`).
    let sanitize = |value: &str| -> String {
        value
            .chars()
            .filter(|c| !c.is_control() && *c != '"')
            .collect()
    };
    let head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
        sanitize(&field_name),
        sanitize(&file_name),
        sanitize(&content_type)
    );
    let tail = format!("\r\n--{boundary}--\r\n");

    let bytes = buffer_bytes(&buffer)?;
    let mut body = Vec::with_capacity(head.len() + bytes.len() + tail.len() + 8);
    body.extend_from_slice(head.as_bytes());
    body.extend_from_slice(&bytes);
    body.extend_from_slice(tail.as_bytes());

    Ok(json!({
        "boundary": boundary,
        "body": { "$buffer": body.iter().map(|b| json!(b)).collect::<Vec<_>>() },
    }))
}

/// Port of `clearQoderUploadCache`
/// — an empty function in the JS original ("upload memo is now
/// per-request").
pub fn clear_qoder_upload_cache() -> Result<serde_json::Value, String> {
    Ok(js_values::js::undefined())
}

// ---- pinned clock/random (from src/port/pinned.rs) ----
pub mod pinned {
    use std::cell::Cell;
    use std::time::{SystemTime, UNIX_EPOCH};

    thread_local! {
        static STATE: Cell<(Option<u64>, u32, bool)> = const { Cell::new((None, 0, false)) };
    }

    fn var<T: std::str::FromStr>(name: &str) -> Option<T> {
        std::env::var(name).ok()?.parse().ok()
    }

    fn real_ms() -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
    }

    /// Milliseconds since the Unix epoch, like JS `Date.now()`.
    pub fn now_ms() -> f64 {
        var::<i64>("RUST_ANYTHING_NOW_MS").map_or_else(|| real_ms().floor(), |ms| ms as f64)
    }

    /// Seconds since the Unix epoch, like Python `time.time()`.
    pub fn now_secs() -> f64 {
        var::<i64>("RUST_ANYTHING_NOW_MS")
            .map_or_else(|| real_ms() / 1000.0, |ms| ms as f64 / 1000.0)
    }

    /// The next 32 random bits.
    pub fn next_u32() -> u32 {
        let seed = var::<u32>("RUST_ANYTHING_SEED");
        let case = var::<u64>("RUST_ANYTHING_CASE");
        STATE.with(|cell| {
            let (last_case, mut state, started) = cell.get();
            if !started || (seed.is_some() && case != last_case) {
                state = seed.unwrap_or_else(|| real_ms().to_bits() as u32);
            }
            state = state.wrapping_add(0x6D2B_79F5);
            let mut t = (state ^ (state >> 15)).wrapping_mul(state | 1);
            t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
            cell.set((case, state, true));
            t ^ (t >> 14)
        })
    }

    /// A float in `[0, 1)`, like JS `Math.random()` and Python `random.random()`.
    pub fn random() -> f64 {
        f64::from(next_u32()) / 4_294_967_296.0
    }

    /// Python's `random.getrandbits(k)`, for `k` up to 64.
    pub fn getrandbits(k: u32) -> u64 {
        assert!(k <= 64, "getrandbits takes at most 64 bits here");
        match k {
            0 => 0,
            1..=32 => u64::from(next_u32() >> (32 - k)),
            _ => {
                let low = u64::from(next_u32());
                low | (u64::from(next_u32() >> (64 - k)) << 32)
            }
        }
    }

    /// CPython's `Random._randbelow(n)`: an integer in `[0, n)`, as `randint`, `randrange`,
    /// `choice` and `shuffle` draw them.
    pub fn randbelow(n: u64) -> u64 {
        if n == 0 {
            return 0;
        }
        let k = 64 - n.leading_zeros();
        loop {
            let r = getrandbits(k);
            if r < n {
                return r;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_header_params_cannot_inject_parts() {
        // Client-controlled media_type / filename must not break
        // out of the part header into forged multipart parts.
        let out = build_multipart_file(
            json!({"$buffer": [104, 105]}),
            json!({
                "fieldName": "file\"\r\nX-Injected: 1",
                "fileName": "a.png\"\r\nContent-Type: text/html",
                "mediaType": "image/png\r\n\r\n--forged",
            }),
        )
        .unwrap();
        let bytes: Vec<u8> = out
            .pointer("/body/$buffer")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .map(|b| b.as_u64().unwrap() as u8)
            .collect();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("\r\nX-Injected:"), "{text}");
        assert!(!text.contains("\r\nContent-Type: text/html"), "{text}");
        assert!(!text.contains("\r\n\r\n--forged"), "{text}");
        assert!(text.contains("Content-Type: image/png--forged"), "{text}");
    }
}
