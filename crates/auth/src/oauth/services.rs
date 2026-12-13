//! Kimchi auth URL, xAI endpoint validation, ID-token email (`oauth/services/`).

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

const BASE64_BLOCK_SIZE: usize = 4;

/// `KIMCHI_CONFIG.webAppUrl` — `PROVIDER_OAUTH["kimchi"].webAppUrl` from
/// `open-sse/providers/registry/kimchi.js:43` via
/// `src/lib/oauth/constants/oauth.js:124`.
const KIMCHI_WEB_APP_URL: &str = "https://app.kimchi.dev";

/// Port of `buildKimchiAuthUrl` (`src/lib/oauth/services/kimchi.js:19`).
///
/// `new URLSearchParams({ callback: callbackUrl, state })` then
/// `${KIMCHI_CONFIG.webAppUrl}/cli-auth?${params.toString()}`.
pub fn build_kimchi_auth_url(callback_url: &Value, state: &Value) -> String {
    format!(
        "{KIMCHI_WEB_APP_URL}/cli-auth?callback={}&state={}",
        urlencoded(&js_to_string(callback_url)),
        urlencoded(&js_to_string(state))
    )
}

/// Port of `validateOAuthEndpoint` (`src/lib/oauth/services/xai.js:26`).
pub fn validate_o_auth_endpoint(raw_url: &Value, field: &Value) -> Result<String, String> {
    let value = js_string(raw_url);
    let value = value.trim().to_string();
    let field_str = js_to_string(field);
    if value.is_empty() {
        return Err(format!("xai discovery {field_str} is empty"));
    }

    let parsed = match url::Url::parse(&value) {
        Ok(u) => u,
        Err(_) => {
            // Node `new URL` throws `TypeError: Invalid URL`; `.message`
            // is "Invalid URL".
            return Err(format!("xai discovery {field_str} is invalid: Invalid URL"));
        }
    };

    if parsed.scheme() != "https" {
        return Err(format!("xai discovery {field_str} must use https: {value}"));
    }

    // `parsed.hostname.toLowerCase().trim()` — the url crate already
    // returns a normalized host; keep the explicit calls to mirror the
    // source.
    let host = parsed.host_str().unwrap_or("").to_lowercase();
    let host = host.trim().to_string();
    if host != "x.ai" && !host.ends_with(".x.ai") {
        return Err(format!(
            "xai discovery {field_str} host {host} is not on x.ai"
        ));
    }

    Ok(value)
}

/// Port of `decodeIdTokenEmail` (`src/lib/oauth/services/xai.js:82`).
///
/// `idToken.split(".")` must give exactly 3 parts; part[1] is
/// base64url→base64 decoded (Node `Buffer.from` leniency: ignore
/// non-alphabet chars, tolerate missing padding) and JSON.parsed.
/// Returns the first truthy of `email`/`preferred_username`/`sub`,
/// else `None` (JS `undefined`).
pub fn decode_id_token_email(id_token: &str) -> Option<Value> {
    let parts: Vec<&str> = id_token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let b64 = parts[1].replace('-', "+").replace('_', "/");
    let bytes = b64_decode_lenient(&b64)?;
    let text = String::from_utf8_lossy(&bytes);
    let payload: Value = serde_json::from_str(&text).ok()?;
    for key in ["email", "preferred_username", "sub"] {
        if let Some(v) = prop(&payload, key)
            && js_truthy(v)
        {
            return Some(v.clone());
        }
    }
    None
}

// ---- plain-JSON JS-semantics helpers -----------------------------------------

fn is_undef_marker(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.contains_key("$undefined"))
}

/// JS truthiness over plain JSON (+ the `$undefined` wire marker kept
/// for recorded-corpus parity): `null`, `false`, `0`, `""` falsy;
/// objects/arrays truthy.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true,
        Value::Object(_) => !is_undef_marker(v),
    }
}

/// `obj[key]` on a plain JSON object; `None` for non-objects/missing or
/// the `$undefined` marker (JS `undefined` property value).
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !is_undef_marker(x)),
        _ => None,
    }
}

/// JS `ToString` for the values `URLSearchParams`/template literals
/// see: `undefined` → `"undefined"`, `null` → `"null"`, objects →
/// `"[object Object]"`, arrays join with `","` (nullish elements → `""`).
fn js_to_string(v: &Value) -> String {
    if is_undef_marker(v) {
        return "undefined".to_string();
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() || is_undef_marker(x) {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// JS `String(x || "")` — the `rawUrl || ""` guard.
fn js_string(v: &Value) -> String {
    if !js_truthy(v) {
        return String::new();
    }
    js_to_string(v)
}

/// Node's `Buffer.from(str, "base64")` is lenient: it ignores characters
/// outside the alphabet and tolerates missing padding.
fn b64_decode_lenient(input: &str) -> Option<Vec<u8>> {
    let filtered: String = input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '+' || *c == '/' || *c == '=')
        .collect();
    let body: String = filtered.chars().filter(|c| *c != '=').collect();
    let pad = (BASE64_BLOCK_SIZE - (body.len() % BASE64_BLOCK_SIZE)) % BASE64_BLOCK_SIZE;
    let padded = format!("{body}{}", "=".repeat(pad));
    STANDARD.decode(padded.as_bytes()).ok()
}

/// `application/x-www-form-urlencoded` percent-encode, as
/// `URLSearchParams.prototype.toString` produces: ASCII alphanumerics
/// and `*`, `-`, `.`, `_` pass through, space becomes `+`, everything
/// else is UTF-8 percent-encoded.
fn urlencoded(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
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
