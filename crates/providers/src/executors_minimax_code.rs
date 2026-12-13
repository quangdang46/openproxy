#![forbid(unsafe_code)]

use serde_json::{Value, json};

/// Quota-marker check (`minimax-code.js:12`), case-insensitive:
/// ASCII words + CJK markers.
pub fn quota_re_matches(text: &str) -> bool {
    let lower = text.to_lowercase();
    const WORDS: &[&str] = &[
        "insufficient",
        "balance",
        "credit",
        "quota",
        "exhaust",
        "limit",
        "\u{4f59}\u{989d}",
        "\u{79ef}\u{5206}",
        "\u{989d}\u{5ea6}",
        "\u{4e0d}\u{8db3}",
        "\u{7528}\u{5b8c}",
        "\u{4e0a}\u{9650}",
    ];
    WORDS.iter().any(|w| lower.contains(w))
}

fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// `classifyQuotaResponse(status, text)` (`oracle.mjs:19` /
/// `minimax-code.js:17-41` minus Response assembly):
/// non-{402,403,429} → `{"kind":"input"}`; 429 or no quota
/// marker → passthrough; else rate-limit with the JSON error
/// body (`error.message || message || msg || base_resp.status_msg`,
/// else trimmed text).
pub fn classify_quota_response(status: Value, text: Value) -> Result<Value, String> {
    let st = status.as_i64();
    if !matches!(st, Some(402) | Some(403) | Some(429)) {
        return Ok(json!({"kind": "input"}));
    }
    let status_num = st.unwrap();
    let text_s = js_string(&text);
    if status_num == 429 || !quota_re_matches(&text_s) {
        return Ok(json!({"kind": "passthrough", "status": status_num}));
    }
    let mut msg = text_s.trim().to_string();
    if let Ok(v) = serde_json::from_str::<Value>(&text_s) {
        let pick = v
            .get("error")
            .and_then(|e| e.get("message"))
            .or_else(|| v.get("message"))
            .or_else(|| v.get("msg"))
            .or_else(|| v.get("base_resp").and_then(|b| b.get("status_msg")));
        // JS `??`: null/undefined fall through, other values kept.
        if let Some(p) = pick.filter(|p| !p.is_null()) {
            msg = js_string(p);
        }
    }
    let body = json!({"type": "error", "error": {"type": "rate_limit_error",
        "message": format!("usage limit reached: {msg}")}})
    .to_string();
    Ok(
        json!({"kind": "rate-limit", "status": 429, "statusText": "Too Many Requests", "body": body}),
    )
}
