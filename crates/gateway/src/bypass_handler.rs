//! Pure core ported from `open-sse/utils/bypassHandler.js`:
//! the bypass-pattern detection and response/chunk shaping.
//! `detectFormat`/translator translation and `Response`
//! construction stay JS — `should_bypass` signals the decision,
//! `openai_response`/`openai_streaming_chunks` reproduce the
//! OpenAI-format payloads, `merge_chunks_to_response` reproduces
//! the Claude/non-Claude final-chunk merge.

use serde_json::{Map, Value, json};

/// `DEFAULT_BYPASS_TEXT` (`bypassHandler.js:102`).
pub const DEFAULT_BYPASS_TEXT: &str = "CLI Command Execution: Clear Terminal";

/// `getText(content)` (`bypassHandler.js:16`): string as-is;
/// array → text blocks joined with `" "`; else `""`.
pub fn get_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter(|c| c.get("type") == Some(&Value::String("text".into())))
            .filter_map(|c| c.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// Bypass decision (`bypassHandler.js:11-90`): returns
/// `Some(true)` for a naming bypass, `Some(false)` for a plain
/// bypass, `None` when the request must go to the provider.
/// `skip_patterns` is the JS `SKIP_PATTERNS` config, injected.
pub fn should_bypass(
    body: &Value,
    user_agent: &str,
    cc_filter_naming: bool,
    skip_patterns: &[String],
) -> Option<bool> {
    if !user_agent.contains("claude-cli") {
        return None;
    }
    let messages = body.get("messages").and_then(Value::as_array)?;
    if messages.is_empty() {
        return None;
    }
    let first = messages.first();
    let last = messages.last();

    // Pattern 1: title extraction (assistant message = "{").
    // JS reads `content?.[0]?.text` — first element text only.
    let is_title_seed = last
        .and_then(|m| m.get("content"))
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("text"))
        == Some(&Value::String("{".into()));
    if last.is_some_and(|m| m.get("role") == Some(&Value::String("assistant".into())))
        && is_title_seed
    {
        return Some(false);
    }

    // Pattern 2: Warmup.
    if get_text(first.and_then(|m| m.get("content"))) == "Warmup" {
        return Some(false);
    }
    // Pattern 3: single user "count".
    if messages.len() == 1
        && first.is_some_and(|m| m.get("role") == Some(&Value::String("user".into())))
        && get_text(first.and_then(|m| m.get("content"))) == "count"
    {
        return Some(false);
    }
    // Pattern 4: skip patterns over joined user text.
    if !skip_patterns.is_empty() {
        let user_text = messages
            .iter()
            .filter(|m| m.get("role") == Some(&Value::String("user".into())))
            .map(|m| get_text(m.get("content")))
            .collect::<Vec<_>>()
            .join(" ");
        if skip_patterns.iter().any(|p| user_text.contains(p.as_str())) {
            return Some(false);
        }
    }
    // Pattern 5: CC naming request ("isNewTopic" in system text).
    if cc_filter_naming {
        let system_from_messages = messages
            .iter()
            .find(|m| m.get("role") == Some(&Value::String("system".into())))
            .map(|m| get_text(m.get("content")))
            .unwrap_or_default();
        let system_from_body = match body.get("system") {
            Some(Value::Array(_)) => get_text(body.get("system")),
            Some(Value::String(s)) => s.clone(),
            _ => String::new(),
        };
        let system_text = if !system_from_messages.is_empty() {
            system_from_messages
        } else {
            system_from_body
        };
        if system_text.contains("isNewTopic") {
            return Some(true);
        }
    }
    None
}

/// Naming-bypass title (`bypassHandler.js:94`): first three
/// whitespace-separated words of the first user message.
pub fn naming_title(body: &Value) -> String {
    let user_text = body
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|ms| {
            ms.iter()
                .find(|m| m.get("role") == Some(&Value::String("user".into())))
        })
        .map(|m| get_text(m.get("content")))
        .unwrap_or_default();
    user_text
        .split_whitespace()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ")
}

/// `createOpenAIResponse(model, text)` (`bypassHandler.js:105`)
/// with `id`/`created` injected (JS uses `Date.now()`).
pub fn openai_response(model: &str, text: &str, id: &str, created: i64) -> Value {
    json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    })
}

/// `createOpenAIStreamingChunks(completeResponse)`
/// (`bypassHandler.js:277`): content chunk + finish chunk.
pub fn openai_streaming_chunks(complete: &Value) -> Value {
    let id = complete.get("id").cloned().unwrap_or(Value::Null);
    let created = complete.get("created").cloned().unwrap_or(Value::Null);
    let model = complete.get("model").cloned().unwrap_or(Value::Null);
    let content = complete
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|ch| ch.get("message"))
        .and_then(|m| m.get("content"))
        .cloned()
        .unwrap_or(Value::Null);
    json!([
        {
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": {"role": "assistant", "content": content},
                "finish_reason": null
            }]
        },
        {
            "id": id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": model,
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
            "usage": complete.get("usage").cloned().unwrap_or(Value::Null)
        }
    ])
}

/// `mergeChunksToResponse(chunks, sourceFormat)`
/// (`bypassHandler.js:219`): empty → default OpenAI response;
/// Claude format reconstructs `message_start.message` with usage
/// merged from `message_delta` (cache/input fields preserved from
/// start); otherwise the last chunk.
pub fn merge_chunks_to_response(
    chunks: &[Value],
    is_claude_format: bool,
    fallback: &Value,
) -> Value {
    if chunks.is_empty() {
        return fallback.clone();
    }
    let mut final_chunk = chunks[chunks.len() - 1].clone();
    if is_claude_format {
        let find = |ty: &str| {
            chunks
                .iter()
                .find(|c| c.get("type") == Some(&Value::String(ty.into())))
        };
        if let Some(start) = find("message_start")
            && let Some(msg) = start.get("message")
            && msg.is_object()
        {
            let mut merged: Map<String, Value> = msg.as_object().unwrap().clone();
            let start_usage = msg.get("usage").and_then(Value::as_object).cloned();
            let delta_usage = find("message_delta")
                .and_then(|c| c.get("usage"))
                .and_then(Value::as_object)
                .cloned();
            if start_usage.is_some() || delta_usage.is_some() {
                let mut usage: Map<String, Value> = start_usage.clone().unwrap_or_default();
                if let Some(d) = &delta_usage {
                    usage.extend(d.clone());
                }
                if let Some(su) = &start_usage {
                    for key in [
                        "cache_read_input_tokens",
                        "cache_creation_input_tokens",
                        "input_tokens",
                    ] {
                        if let Some(v) = su.get(key) {
                            usage.insert(key.to_string(), v.clone());
                        }
                    }
                }
                merged.insert("usage".to_string(), Value::Object(usage));
            }
            final_chunk = Value::Object(merged);
        }
    }
    final_chunk
}
