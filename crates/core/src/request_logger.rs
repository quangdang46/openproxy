#![forbid(unsafe_code)]

//! Pure helpers ported from `open-sse/utils/requestLogger.js`
//! (`formatTimestamp`, the `safeModel` slug rule in
//! `createLogSession`, `maskSensitiveHeaders` — currently a
//! pass-through); session/file IO stays JS.

use serde_json::Value;

/// `formatTimestamp(date)` (`requestLogger.js:24`): local-time
/// `YYYYMMDD_HHMMSS_mmm`. The date parts arrive pre-broken-down
/// (JS `Date` getters) so the helper stays deterministic.
pub fn format_timestamp(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    ms: u32,
) -> String {
    format!("{year}{month:02}{day:02}_{hour:02}{minute:02}{second:02}_{ms:03}")
}

/// `(model || "unknown").replace(/[/:]/g, "-")` (`requestLogger.js:47`).
pub fn safe_model(model: Option<&str>) -> String {
    model
        .filter(|m| !m.is_empty())
        .unwrap_or("unknown")
        .chars()
        .map(|c| if c == '/' || c == ':' { '-' } else { c })
        .collect()
}

/// `maskSensitiveHeaders(headers)` (`requestLogger.js:73`):
/// masking is disabled upstream — falsy gives `{}`, otherwise a
/// shallow copy of the headers object.
pub fn mask_sensitive_headers(headers: Option<&Value>) -> Value {
    match headers {
        None | Some(Value::Null) => Value::Object(Default::default()),
        Some(v) => v.clone(),
    }
}
