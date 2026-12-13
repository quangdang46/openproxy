//! Video generation/status shaping: provider video configs, adapter
//! dispatch, secret sanitization, and per-route CORS headers.
//! `handleVideoProxyCore` (fetch/token refresh/executor IO) stays JS-side.

// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::{Map, Value};

/// A provider's `videoConfig`, verbatim from the registry.
///
/// Source (`open-sse/providers/index.js:33-40`): `PROVIDER_MEDIA[provider]
/// ?.videoConfig`; seven registry entries declare one. Empty objects
/// mean "present but no fields".
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VideoConfig {
    pub base_url: Option<String>,
    /// `HTTP-Referer`/`X-Title`-style headers; only `openrouter` sets them.
    pub headers: Vec<(String, String)>,
    /// Browser-executor providers produce video as base64 instead of
    /// calling the upstream HTTP API (`videoCore.js:24-26,165-170`).
    pub executor_driven: bool,
}

impl VideoConfig {
    /// JS-shaped `videoConfig` object (`{}` when all fields are absent).
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        if let Some(base) = &self.base_url {
            out.insert("baseUrl".into(), Value::String(base.clone()));
        }
        if !self.headers.is_empty() {
            let mut headers = Map::new();
            for (name, value) in &self.headers {
                headers.insert(name.clone(), Value::String(value.clone()));
            }
            out.insert("headers".into(), Value::Object(headers));
        }
        if self.executor_driven {
            out.insert("executorDriven".into(), Value::Bool(true));
        }
        Value::Object(out)
    }
}

/// `PROVIDER_MEDIA[provider]?.videoConfig || null`.
///
/// Provider key lookup is exact and case-sensitive (JS object own-key
/// semantics for these literal ASCII keys). `None` means no registered
/// video config — `handleVideoProxyCore` turns that into HTTP 400.
pub fn video_config(provider: &str) -> Option<VideoConfig> {
    match provider {
        "grok-web" | "muse-web" | "veoaifree-web" | "uc-web" => Some(VideoConfig {
            executor_driven: true,
            ..VideoConfig::default()
        }),
        "openrouter" => Some(VideoConfig {
            base_url: Some("https://openrouter.ai/api/v1/videos".into()),
            headers: vec![
                ("HTTP-Referer".into(), "https://endpoint-proxy.local".into()),
                ("X-Title".into(), "Endpoint Proxy".into()),
            ],
            ..VideoConfig::default()
        }),
        "vertex" => Some(VideoConfig {
            base_url: Some("https://aiplatform.googleapis.com".into()),
            ..VideoConfig::default()
        }),
        "xai" => Some(VideoConfig {
            base_url: Some("https://api.x.ai/v1/videos".into()),
            ..VideoConfig::default()
        }),
        _ => None,
    }
}

/// Credential fields redacted by `sanitizeSecrets` (`videoCore.js:100-104`).
/// Only string values of at least 8 UTF-16 units are used as needles.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretStrings {
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub api_key: Option<String>,
}

/// JS `\s` (ES whitespace + BOM) as a Rust predicate, matching
/// `js/9router/open-sse/handlers/videoCore.js:98` regex semantics.
fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000a}'
            | '\u{000b}'
            | '\u{000c}'
            | '\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `[A-Za-z0-9._~+/=-]` — the bearer token character class.
fn is_bearer_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '+' | '/' | '=' | '-')
}

/// Case-insensitive literal `String::replace` over `char` boundaries.
/// JS `split(secret).join(...)` is a UTF-16 substring search; a well-formed
/// UTF-8 needle can only match on `char` boundaries, so the results agree.
fn replace_all(text: &str, needle: &str, replacement: &str) -> String {
    text.replace(needle, replacement)
}

/// Strip bearer tokens and known credential values from error text.
///
/// JS truthiness passthrough from `sanitizeSecrets` (`videoCore.js:100`):
/// falsy input (`""`, `0`, `false`, `null`, `undefined`) is returned
/// unchanged rather than coerced to a string.
///
/// The bearer regex is
/// global/case-insensitive: `Bearer` plus JS whitespace plus at least 8
/// token characters becomes `Bearer [redacted]`. Each credential value is
/// then literally replaced with `[redacted]`; values shorter than 8
/// characters are ignored, as in the original.
pub fn sanitize_text(text: &str, credentials: &SecretStrings) -> String {
    if text.is_empty() || text == "0" || text == "false" || text == "null" || text == "undefined" {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i..]
            .iter()
            .copied()
            .flat_map(char::to_lowercase)
            .take(6)
            .eq("bearer".chars())
        {
            let mut j = i + 6;
            let ws_start = j;
            while j < chars.len() && is_js_whitespace(chars[j]) {
                j += 1;
            }
            if j > ws_start {
                let token_start = j;
                while j < chars.len() && is_bearer_token_char(chars[j]) {
                    j += 1;
                }
                if j - token_start >= 8 {
                    out.push_str("Bearer [redacted]");
                    i = j;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }

    for secret in [
        &credentials.access_token,
        &credentials.refresh_token,
        &credentials.api_key,
    ] {
        if let Some(secret) = secret
            && secret.chars().count() >= 8
        {
            out = replace_all(&out, secret, "[redacted]");
        }
    }
    out
}

// ---- adapter dispatch (`videoProviders/index.js`) ----

/// The video adapter `getVideoAdapter` selects for a provider id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoAdapter {
    /// `"openrouter"` — `buildRequest` only.
    OpenRouter,
    /// `"vertex"` — `buildRequest` + `transformResponse`
    /// (`fromVertexOperation`).
    Vertex,
}

/// Port of `getVideoAdapter` (`open-sse/handlers/videoProviders/index.js:11`).
///
/// Case-sensitive own-key lookup on `ADAPTERS`; returns `None` where the
/// JS original yields `null` (and for `Object.prototype` member keys —
/// see divergences).
pub fn get_video_adapter(provider: &str) -> Option<VideoAdapter> {
    match provider {
        "openrouter" => Some(VideoAdapter::OpenRouter),
        "vertex" => Some(VideoAdapter::Vertex),
        _ => None,
    }
}

pub mod generations_cors {
    use serde_json::{Value, json};

    /// CORS headers (`route.js:6-8`).
    pub fn cors_headers() -> Value {
        json!({
            "Access-Control-Allow-Origin": "*",
            "Access-Control-Allow-Methods": "POST, OPTIONS",
            "Access-Control-Allow-Headers": "*",
        })
    }
}

pub mod status_cors {
    use serde_json::{Value, json};

    /// CORS headers (GET, OPTIONS).
    pub fn cors_headers() -> Value {
        json!({
            "Access-Control-Allow-Origin": "*",
            "Access-Control-Allow-Methods": "GET, OPTIONS",
            "Access-Control-Allow-Headers": "*",
        })
    }
}

pub mod extensions_cors {
    use serde_json::{Value, json};

    /// CORS headers (`route.js:6-8`).
    pub fn cors_headers() -> Value {
        json!({
            "Access-Control-Allow-Origin": "*",
            "Access-Control-Allow-Methods": "POST, OPTIONS",
            "Access-Control-Allow-Headers": "*",
        })
    }
}
