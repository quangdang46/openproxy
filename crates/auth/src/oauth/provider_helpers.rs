//! JWT decoding, xAI endpoint validation, Codex account info (`providerHelpers.js`).

// The real API above is `unsafe`-free and uses no JS-semantics helpers.
// scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value};

/// `BASE64_BLOCK_SIZE` — kept for parity with the JS module export.
pub const BASE64_BLOCK_SIZE: usize = 4;

/// JS `String.prototype.trim` — WhiteSpace + LineTerminator. Unlike
/// Rust's `char::is_whitespace`, JS trims U+FEFF and does NOT trim
/// U+0085.
fn is_js_trim(c: char) -> bool {
    matches!(
        c,
        '\u{0009}' | '\u{000B}' | '\u{000C}' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    ) || c.is_whitespace() && !matches!(c, '\u{0085}')
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_trim)
}

/// JS truthiness on plain JSON.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `obj.key` / `obj?.key` — objects only; primitives yield `undefined`.
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key),
        _ => None,
    }
}

/// Node's `Buffer.from(str, "base64")` is lenient: it ignores characters
/// outside the alphabet and tolerates missing padding.
fn b64_decode_lenient(input: &str) -> Option<Vec<u8>> {
    let filtered: String = input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '+' || *c == '/' || *c == '=')
        .collect();
    // '=' padding is stripped then re-added below.
    let body: String = filtered.chars().filter(|c| *c != '=').collect();
    let pad = (BASE64_BLOCK_SIZE - (body.len() % BASE64_BLOCK_SIZE)) % BASE64_BLOCK_SIZE;
    let padded = format!("{body}{}", "=".repeat(pad));
    STANDARD.decode(padded.as_bytes()).ok()
}

/// Decode a JWT's payload segment to a `Value`; `None` where the JS
/// original's try/catch yields `null`/`undefined`.
fn decode_jwt_payload_value(token: &str) -> Option<Value> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let b64 = parts[1].replace('-', "+").replace('_', "/");
    let bytes = b64_decode_lenient(&b64)?;
    // `Buffer.toString("utf8")` is lossy on invalid sequences —
    // `from_utf8_lossy` matches.
    let text = String::from_utf8_lossy(&bytes);
    serde_json::from_str::<Value>(&text).ok()
}

/// `payload.email || payload.preferred_username || payload.sub ||
/// undefined` — first truthy claim, verbatim.
fn email_or_sub(payload: &Value) -> Option<Value> {
    for key in ["email", "preferred_username", "sub"] {
        if let Some(v) = prop(payload, key)
            && js_truthy(v)
        {
            return Some(v.clone());
        }
    }
    None
}

/// Decode a JWT and return its payload claims object.
///
/// Port of `decodeJwtPayload`
/// (`src/lib/oauth/providerHelpers.js`). `jwt` is the raw token string;
/// `None` models the JS `null` return (non-string/empty input, wrong
/// segment count, undecodable payload).
pub fn decode_jwt_payload(jwt: &str) -> Option<Value> {
    if jwt.is_empty() {
        return None;
    }
    decode_jwt_payload_value(jwt)
}

/// Extract the email-ish claim (`email || preferred_username || sub`)
/// from an xAI ID token.
///
/// Port of `decodeXaiIdTokenEmail`
/// (`src/lib/oauth/providerHelpers.js`). `None` models JS `undefined`.
pub fn decode_xai_id_token_email(id_token: &str) -> Option<Value> {
    if id_token.is_empty() {
        return None;
    }
    let payload = decode_jwt_payload_value(id_token)?;
    email_or_sub(&payload)
}

/// Extract the email-ish claim from an OAuth access token.
///
/// Port of `extractEmailFromAccessToken`
/// (`src/lib/oauth/providerHelpers.js`). `None` models JS `undefined`;
/// a decoded-but-falsy payload (`0`, `""`, `false`, `null`) also yields
/// `None`, matching `if (!payload) return undefined`.
pub fn extract_email_from_access_token(access_token: &str) -> Option<Value> {
    let payload = decode_jwt_payload(access_token)?;
    if !js_truthy(&payload) {
        return None;
    }
    email_or_sub(&payload)
}

/// Codex account claims extracted from an ID-token payload — the
/// `{email, chatgptAccountId, chatgptPlanType}` object the JS original
/// returns (`{}` when the payload is missing/falsy).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CodexAccountInfo {
    /// `payload.email` verbatim — `None` = JS `undefined`.
    pub email: Option<Value>,
    /// `chatgpt.chatgpt_account_id || payload.account_id`.
    pub chatgpt_account_id: Option<Value>,
    /// `chatgpt.chatgpt_plan_type || payload.plan_type`.
    pub chatgpt_plan_type: Option<Value>,
}

impl CodexAccountInfo {
    /// The JS-shaped object; `None` fields (JS `undefined`) are omitted,
    /// matching `JSON.stringify`.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        if let Some(v) = &self.email {
            m.insert("email".into(), v.clone());
        }
        if let Some(v) = &self.chatgpt_account_id {
            m.insert("chatgptAccountId".into(), v.clone());
        }
        if let Some(v) = &self.chatgpt_plan_type {
            m.insert("chatgptPlanType".into(), v.clone());
        }
        Value::Object(m)
    }
}

/// Extract Codex account info from an ID token.
///
/// Port of `extractCodexAccountInfo`
/// (`src/lib/oauth/providerHelpers.js`). Returns the default (all
/// `None`) info where JS returns `{}`.
pub fn extract_codex_account_info(id_token: &str) -> CodexAccountInfo {
    let Some(payload) = decode_jwt_payload(id_token) else {
        return CodexAccountInfo::default();
    };
    if !js_truthy(&payload) {
        return CodexAccountInfo::default();
    }
    // `payload["https://api.openai.com/auth"] || {}` — truthy check;
    // non-object truthy values yield no props, like JS boxed reads.
    let chatgpt = prop(&payload, "https://api.openai.com/auth")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));

    // `chatgpt.chatgpt_account_id || payload.account_id`
    let chatgpt_account_id = [
        prop(&chatgpt, "chatgpt_account_id"),
        prop(&payload, "account_id"),
    ]
    .into_iter()
    .flatten()
    .find(|v| js_truthy(v))
    .cloned();
    // `chatgpt.chatgpt_plan_type || payload.plan_type`
    let chatgpt_plan_type = [
        prop(&chatgpt, "chatgpt_plan_type"),
        prop(&payload, "plan_type"),
    ]
    .into_iter()
    .flatten()
    .find(|v| js_truthy(v))
    .cloned();

    CodexAccountInfo {
        // `email: payload.email` — verbatim, no `||` fallback.
        email: prop(&payload, "email").cloned(),
        chatgpt_account_id,
        chatgpt_plan_type,
    }
}

/// Validate an xAI OAuth discovery endpoint URL.
///
/// Port of `validateXaiOAuthEndpoint`
/// (`src/lib/oauth/providerHelpers.js`). `raw_url` is the already
/// stringified input (JS `String(rawUrl || "")`); `field` is the
/// already stringified field name interpolated into error messages.
/// Returns the trimmed URL on success; errors carry the same message
/// text the JS original threw.
pub fn validate_xai_o_auth_endpoint(raw_url: &str, field: &str) -> Result<String, String> {
    let value = js_trim(raw_url).to_string();
    if value.is_empty() {
        return Err(format!("xai discovery {field} is empty"));
    }
    let parsed = match url::Url::parse(&value) {
        Ok(u) => u,
        Err(_) => {
            return Err(format!("xai discovery {field} is invalid: Invalid URL"));
        }
    };
    if parsed.scheme() != "https" {
        return Err(format!("xai discovery {field} must use https: {value}"));
    }
    let host = parsed.host_str().unwrap_or("").to_lowercase();
    let host = js_trim(&host).to_string();
    if host != "x.ai" && !host.ends_with(".x.ai") {
        return Err(format!("xai discovery {field} host {host} is not on x.ai"));
    }
    Ok(value)
}
