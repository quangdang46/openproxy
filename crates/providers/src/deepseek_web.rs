#![forbid(unsafe_code)]

use serde_json::{Value, json};

fn as_str(v: &Value, what: &str) -> Result<String, String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        _ => Err(format!("TypeError: {what}.toLowerCase is not a function")),
    }
}

/// `isThinkingModel` (`stream-format.js:6`): lowercase includes
/// `think`/`r1`/`reason`.
pub fn is_thinking_model(model: Value) -> Result<Value, String> {
    let m = as_str(&model, "model")?.to_lowercase();
    Ok(Value::Bool(
        m.contains("think") || m.contains("r1") || m.contains("reason"),
    ))
}

/// `isSearchModel` (`stream-format.js:10`): lowercase includes
/// `search`/`fold`.
pub fn is_search_model(model: Value) -> Result<Value, String> {
    let m = as_str(&model, "model")?.to_lowercase();
    Ok(Value::Bool(m.contains("search") || m.contains("fold")))
}

/// `cleanDeepSeekToken`.
pub fn clean_deep_seek_token(text: Value) -> Result<Value, String> {
    let t = as_str(&text, "text")?;
    Ok(json!(crate::deepseek_stream_format::clean_deep_seek_token(
        &t
    )))
}

/// `formatStreamContent`.
pub fn format_stream_content(raw: Value, model: Value) -> Result<Value, String> {
    let raw_s = as_str(&raw, "text")?;
    let model_s = as_str(&model, "model")?;
    Ok(json!(crate::deepseek_stream_format::format_stream_content(
        &raw_s, &model_s
    )))
}

/// `appendSearchCitations`.
pub fn append_search_citations(search_results: Value, model: Value) -> Result<Value, String> {
    let model_s = as_str(&model, "model")?;
    let arr = search_results.as_array().cloned().unwrap_or_default();
    Ok(json!(
        crate::deepseek_stream_format::append_search_citations(&arr, &model_s)?
    ))
}

/// PoW challenge request descriptor (`deepseek-web/pow.js:6-17`).
pub fn pow_challenge_request(arg: &Value) -> Value {
    let mut headers = arg
        .get("headers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    headers.insert("Content-Type".into(), json!("application/json"));
    let token = arg
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or_default();
    headers.insert("Authorization".into(), json!(format!("Bearer {token}")));
    crate::handler_seam::http_request(
        "POST",
        "https://chat.deepseek.com/api/v0/chat/create_pow_challenge",
        Value::Object(headers),
        Some(json!({"target_path": arg.get("targetPath").cloned().unwrap_or(Value::Null)})),
    )
}

fn is_safe_int(v: Option<&Value>, min: i64) -> bool {
    v.and_then(Value::as_i64)
        .is_some_and(|n| n >= min && n.unsigned_abs() <= 9_007_199_254_740_991)
}

/// Validate/extract a PoW challenge response (`pow.js:19-35`).
pub fn parse_pow_challenge(resp: &Value, target_path: &Value) -> Result<Value, String> {
    let status = crate::handler_seam::status_of(resp);
    if status >= 400 {
        return Err(format!("create_pow_challenge HTTP {status}"));
    }
    let body = crate::handler_seam::json_of(resp);
    let challenge = body
        .get("data")
        .and_then(|d| d.get("biz_data"))
        .and_then(|b| b.get("challenge"))
        .or_else(|| body.get("biz_data").and_then(|b| b.get("challenge")))
        .cloned()
        .unwrap_or(Value::Null);
    let mut candidate = challenge.as_object().cloned().unwrap_or_default();
    candidate.insert("target_path".into(), target_path.clone());
    let valid = ["algorithm", "challenge", "salt", "signature", "target_path"]
        .iter()
        .all(|k| candidate.get(*k).is_some_and(Value::is_string))
        && is_safe_int(candidate.get("difficulty"), 1)
        && is_safe_int(candidate.get("expire_at"), 0);
    if !valid {
        return Err("Invalid DeepSeek PoW challenge".to_string());
    }
    Ok(Value::Object(candidate))
}

/// PoW challenge core with injected transport.
pub fn request_pow_challenge_with(
    transport: crate::handler_seam::Transport,
    arg: &Value,
) -> Result<Value, String> {
    let resp = transport(&pow_challenge_request(arg))?;
    parse_pow_challenge(&resp, arg.get("targetPath").unwrap_or(&Value::Null))
}

/// PoW challenge — real reqwest fetch.
pub async fn request_deep_seek_pow_challenge(arg: Value) -> Result<Value, String> {
    let resp = crate::handler_seam::execute_http(&pow_challenge_request(&arg)).await?;
    parse_pow_challenge(&resp, arg.get("targetPath").unwrap_or(&Value::Null))
}
