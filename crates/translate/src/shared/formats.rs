#![forbid(unsafe_code)]

use serde_json::Value;

/// The format identifiers `detectFormatByEndpoint` can return — a subset
/// of `FORMATS` in `formats.js`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DetectedFormat {
    /// `"openai"` — `/v1/chat/completions` with an array `body.input`.
    Openai,
    /// `"openai-responses"` — any path containing `/v1/responses`.
    OpenaiResponses,
    /// `"claude"` — any path containing `/v1/messages`.
    Claude,
}

impl DetectedFormat {
    /// The `FORMATS` string value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::OpenaiResponses => "openai-responses",
            Self::Claude => "claude",
        }
    }
}

/// Port of `detectFormatByEndpoint` (`open-sse/translator/formats.js:22`).
///
/// `pathname` is the request URL's pathname; `body` is the parsed request
/// JSON (only `body.input`'s array-ness is consulted). Returns `None`
/// when no endpoint rule matches — the JS `null` fall-through.
pub fn detect_format_by_endpoint(pathname: &str, body: &Value) -> Option<DetectedFormat> {
    if pathname.contains("/v1/responses") {
        return Some(DetectedFormat::OpenaiResponses);
    }
    if pathname.contains("/v1/messages") {
        return Some(DetectedFormat::Claude);
    }
    if pathname.contains("/v1/chat/completions") && body.get("input").is_some_and(Value::is_array) {
        return Some(DetectedFormat::Openai);
    }
    None
}
