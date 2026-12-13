//! The Rust port of `cli/src/cli/commands/xaiVideo.js` — the pure slice:
//! `sanitizeText` (Bearer-token redaction). `pollUntilDone` (http.request +
//! timers), `downloadToFile` (https/http streams + fs), `imageInputToUrl`
//! (fs.readFileSync + base64) and the already-not-wired `run`/`parseArgs`
//! stay in JS — none of their behavior crosses the JSON wire.

#![forbid(unsafe_code)]

use serde_json::Value;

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
            if marker(v, "$undefined").is_some() {
                "undefined"
            } else if marker(v, "$num").is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if marker(v, "$utf16").is_some() {
                "string"
            } else {
                "object"
            }
        }
    }
}

fn units_of(v: &Value) -> Vec<u16> {
    js_values::js::string_units(v).unwrap_or_default()
}

fn ascii_lower(u: u16) -> u16 {
    if (b'A' as u16..=b'Z' as u16).contains(&u) {
        u + 32
    } else {
        u
    }
}

fn is_js_ws(u: u16) -> bool {
    // JS `\s` (and String.prototype.trim's set).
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

/// `[A-Za-z0-9._~+/=-]` — the token class of the Bearer regex.
fn is_token_unit(u: u16) -> bool {
    is_ascii_alnum(u)
        || u == b'.' as u16
        || u == b'_' as u16
        || u == b'~' as u16
        || u == b'+' as u16
        || u == b'/' as u16
        || u == b'=' as u16
        || u == b'-' as u16
}

fn is_ascii_alnum(u: u16) -> bool {
    (b'0' as u16..=b'9' as u16).contains(&u)
        || (b'a' as u16..=b'z' as u16).contains(&u)
        || (b'A' as u16..=b'Z' as u16).contains(&u)
}

/// JS `String(x)` for the `text ?? ""` coercion — best effort over markers.
fn js_to_string_units(v: &Value) -> Vec<u16> {
    match js_typeof(v) {
        "undefined" => Vec::new(),
        "string" => units_of(v),
        "number" => {
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
                .encode_utf16()
                .collect()
        }
        "boolean" => {
            if matches!(v, Value::Bool(true)) {
                b"true".iter().map(|&b| b as u16).collect()
            } else {
                b"false".iter().map(|&b| b as u16).collect()
            }
        }
        "bigint" => marker(v, "$bigint")
            .and_then(Value::as_str)
            .unwrap_or("")
            .encode_utf16()
            .collect(),
        "object" => {
            if v.is_null() {
                return b"null".iter().map(|&b| b as u16).collect();
            }
            if marker(v, "$date").is_some()
                || marker(v, "$map").is_some()
                || marker(v, "$set").is_some()
            {
                return b"[object Object]".iter().map(|&b| b as u16).collect();
            }
            if let Value::Array(items) = v {
                // Array -> join(","); null/undefined elements -> "".
                let mut out: Vec<u16> = Vec::new();
                for (i, x) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(b',' as u16);
                    }
                    if x.is_null() || js_values::js::is_undefined(x) {
                        continue;
                    }
                    out.extend(js_to_string_units(x));
                }
                return out;
            }
            b"[object Object]".iter().map(|&b| b as u16).collect()
        }
        _ => Vec::new(),
    }
}

const BEARER: &[u16] = &[
    b'b' as u16,
    b'e' as u16,
    b'a' as u16,
    b'r' as u16,
    b'e' as u16,
    b'r' as u16,
];
const REDACTED: &[u16] = &[
    b'B' as u16,
    b'e' as u16,
    b'a' as u16,
    b'r' as u16,
    b'e' as u16,
    b'r' as u16,
    b' ' as u16,
    b'[' as u16,
    b'r' as u16,
    b'e' as u16,
    b'd' as u16,
    b'a' as u16,
    b'c' as u16,
    b't' as u16,
    b'e' as u16,
    b'd' as u16,
    b']' as u16,
];

/// `/Bearer\s+[A-Za-z0-9._~+/=-]{8,}/gi` -> `"Bearer [redacted]"`.
fn redact_bearer(units: &[u16]) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        // Try a match starting at i: "bearer" (ci) + \s+ + 8+ token units.
        let mut j = i;
        let mut k = 0;
        while k < BEARER.len() && j < units.len() && ascii_lower(units[j]) == BEARER[k] {
            j += 1;
            k += 1;
        }
        if k == BEARER.len() {
            // \s+
            let mut m = j;
            while m < units.len() && is_js_ws(units[m]) {
                m += 1;
            }
            if m > j {
                // token{8,}
                let mut n = m;
                while n < units.len() && is_token_unit(units[n]) {
                    n += 1;
                }
                if n - m >= 8 {
                    out.extend_from_slice(REDACTED);
                    i = n;
                    continue;
                }
            }
        }
        out.push(units[i]);
        i += 1;
    }
    out
}

/// Port of `sanitizeText` (`cli/src/cli/commands/xaiVideo.js:46`).
pub fn sanitize_text_value(text: Value) -> Result<Value, String> {
    // `String(text ?? "")` — null/undefined -> "".
    let source = if text.is_null() || js_values::js::is_undefined(&text) {
        Vec::new()
    } else {
        js_to_string_units(&text)
    };
    Ok(js_values::js::utf16_string(&redact_bearer(&source)))
}

/// `sanitizeText` (`cli/src/cli/commands/xaiVideo.js`) — replaces every
/// `/Bearer\s+[A-Za-z0-9._~+/=-]{8,}/gi` match with `"Bearer [redacted]"`.
///
/// The JS original coerces `String(text ?? "")` first; the typed API
/// takes `&str` for the supported path. Non-string coercions
/// (`null`/`undefined` -> `""`, objects -> `"[object Object]"`, arrays ->
/// `","`-join) stay expressible through [`sanitize_text_value`], which
/// accepts the `serde_json::Value` form.
pub fn sanitize_text(text: &str) -> String {
    sanitize_text_value(Value::String(text.to_string()))
        .ok()
        .and_then(|v| js_values::js::string_units(&v))
        .map(|u| String::from_utf16_lossy(&u))
        .unwrap_or_default()
}
