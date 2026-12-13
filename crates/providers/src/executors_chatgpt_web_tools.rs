#![forbid(unsafe_code)]

use serde_json::{Value, json};

/// `SSE_HEADERS` (`chatgptWebTools.js:17`).
pub fn sse_headers() -> Value {
    json!({
        "Content-Type": "text/event-stream",
        "Cache-Control": "no-cache",
        "X-Accel-Buffering": "no",
    })
}

/// `sseChunk(data)` (`chatgptWebTools.js:23`):
/// `data: {json}\n\n`.
pub fn sse_chunk(data: &Value) -> String {
    format!("data: {}\n\n", compact_json(data))
}

fn compact_json(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".to_string())
}

/// One `toolCompletionToSseStream` chunk (`chatgptWebTools.js:62`):
/// fixed `system_fingerprint: null`, `index: 0`, `logprobs: null`.
fn completion_chunk(
    cid: &str,
    created: &Value,
    model: &str,
    delta: Value,
    finish_reason: Value,
) -> Value {
    json!({
        "id": cid,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "system_fingerprint": null,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason, "logprobs": null}],
    })
}

/// The chunk texts of `toolCompletionToSseStream`
/// (`chatgptWebTools.js:54`): role chunk, one indexed chunk per
/// tool call (or the content chunk), terminal finish chunk,
/// `[DONE]`. Key order per chunk object matches JS insertion
/// order (serde `preserve_order` feature required).
pub fn tool_completion_sse_chunks(
    completion: &Value,
    cid: &str,
    created: &Value,
    model: &str,
) -> Vec<String> {
    let choice = completion
        .get("choices")
        .and_then(|c| c.get(0))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let message = choice.get("message").cloned().unwrap_or_else(|| json!({}));
    let finish = choice
        .get("finish_reason")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| json!("stop"));

    let mut out = vec![sse_chunk(&completion_chunk(
        cid,
        created,
        model,
        json!({"role": "assistant"}),
        Value::Null,
    ))];
    match message.get("tool_calls") {
        Some(Value::Array(calls)) if !calls.is_empty() => {
            for (index, call) in calls.iter().enumerate() {
                let mut entry = serde_json::Map::new();
                entry.insert("index".to_string(), json!(index));
                if let Some(obj) = call.as_object() {
                    entry.extend(obj.clone());
                }
                out.push(sse_chunk(&completion_chunk(
                    cid,
                    created,
                    model,
                    json!({"tool_calls": [Value::Object(entry)]}),
                    Value::Null,
                )));
            }
            out.push(sse_chunk(&completion_chunk(
                cid,
                created,
                model,
                json!({}),
                finish,
            )));
        }
        _ => {
            let content = message.get("content").cloned().unwrap_or_else(|| json!(""));
            out.push(sse_chunk(&completion_chunk(
                cid,
                created,
                model,
                json!({"content": content}),
                finish,
            )));
        }
    }
    out.push("data: [DONE]\n\n".to_string());
    out
}

/// The JSON rewrite inside `applyToolCallsToJsonResponse`
/// (`chatgptWebTools.js:32`): on parse success, tool calls replace
/// the message and finish reason; otherwise content is swapped.
/// On any failure the original body passes through untouched.
/// `parsed_result` is `buildToolAwareResult`'s
/// `{content, toolCalls, finishReason}` (from `web-tools`).
pub fn apply_tool_calls_to_json(body_text: &str, parsed_result: &Value) -> String {
    let Ok(mut json) = serde_json::from_str::<Value>(body_text) else {
        return body_text.to_string();
    };
    let tool_calls = parsed_result.get("toolCalls");
    let has_calls = tool_calls.is_some_and(|v| !v.is_null());
    let choice = json.get_mut("choices").and_then(|c| c.get_mut(0));
    let Some(choice) = choice else {
        return compact_json(&json);
    };
    if has_calls {
        choice["message"] = json!({
            "role": "assistant",
            "content": null,
            "tool_calls": tool_calls.unwrap().clone(),
        });
        if let Some(fr) = parsed_result.get("finishReason") {
            choice["finish_reason"] = fr.clone();
        }
    } else if let Some(content) = parsed_result.get("content")
        && let Some(msg) = choice.get_mut("message")
    {
        msg["content"] = content.clone();
    }
    compact_json(&json)
}
