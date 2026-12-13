//! Pure core ported from `src/app/api/v1/messages/route.js:19` (OPTIONS CORS headers).
//!
//! POST is the Claude Messages endpoint: the oracle
//! (`src/app/api/v1/messages/route.js`) runs the same `handleChat`
//! pipeline as `/v1/chat/completions` — the client body arrives in
//! Claude format and the pipeline translates it. This core implements
//! that leg against an injected upstream transport: Claude request →
//! OpenAI request (`openproxy_translate::claude::claude_to_openai_request`)
//! → upstream chat completions → OpenAI response → Claude response
//! (`chat_core::translate_non_streaming_response`). Streaming
//! (`stream:true`) translates OpenAI SSE chunks to Claude Messages
//! SSE events ([`ClaudeStreamTranslator`]: `message_start`,
//! `content_block_start/delta/stop`, `message_delta`, `message_stop`),
//! matching the oracle pipeline where `handleChat` detects the Claude
//! client format (`src/app/api/v1/messages/route.js:19-23`) and the
//! translator emits Claude events. Text, reasoning (`thinking` block)
//! and tool-call (`tool_use` block, `input_json_delta`) deltas are
//! translated; unknown delta fields are dropped, as in the oracle
//! `openai-to-claude` response translator.

use std::future::Future;

use serde_json::{Value, json};

/// Minimal upstream transport for the v1 gateway cores (same shape
/// as `openproxy_http_api::v1::UpstreamTransport`, re-declared here
/// so this crate needs no new dependency). Implemented by the server
/// crate with `reqwest`; tests use an in-memory fake.
pub trait UpstreamTransport: Sync {
    fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> impl Future<Output = Result<UpstreamResponse, String>> + Send;
}

/// A single upstream HTTP round-trip result: raw status and body text.
#[derive(Clone, Debug)]
pub struct UpstreamResponse {
    pub status: u16,
    pub body: String,
}

/// Upstream endpoint config for a v1 gateway POST core.
#[derive(Clone, Debug, Default)]
pub struct UpstreamConfig {
    /// Base URL: a full endpoint (`…/chat/completions`), a version
    /// prefix (`…/v1`) or a host root.
    pub base_url: String,
    /// Bearer token; empty means no `Authorization` header is sent.
    pub api_key: String,
}

/// `…/chat/completions` for a base URL.
pub fn chat_completions_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}/chat/completions")
    } else {
        format!("{base}/v1/chat/completions")
    }
}

/// CORS headers (GET, POST, OPTIONS).
pub fn cors_headers() -> Value {
    json!({
        "Access-Control-Allow-Origin": "*",
        "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
        "Access-Control-Allow-Headers": "*",
    })
}

/// OPTIONS handler.
pub async fn options() -> Result<Value, String> {
    Ok(json!({"status": 200, "headers": cors_headers()}))
}

/// Translate a Claude Messages request body into the OpenAI
/// chat-completions body the upstream receives. The `model` value
/// may be `provider/model`; only the bare model is forwarded.
pub fn build_openai_request_body(request: &Value) -> Result<Value, String> {
    let model = request
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Model is required".to_string())?;
    if !request.get("messages").is_some_and(Value::is_array) {
        return Err("messages is required".to_string());
    }
    let bare = match model.split_once('/') {
        Some((_, rest)) if !rest.is_empty() => rest,
        _ => model,
    };
    let stream = request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    openproxy_translate::claude::claude_to_openai_request::claude_to_open_ai_request(
        &json!(bare),
        request,
        &json!(stream),
        &json!({}),
        &json!({}),
    )
}

/// POST handler — Claude Messages via the injected upstream. Returns
/// `{status, headers, body}`; `body` is the Claude-shaped response
/// for non-streaming calls and the raw upstream SSE text when
/// `stream:true`.
pub async fn post_with_upstream<U: UpstreamTransport>(
    request: Value,
    config: &UpstreamConfig,
    transport: &U,
) -> Result<Value, String> {
    let stream = request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let openai_body = build_openai_request_body(&request)?;
    let url = chat_completions_url(&config.base_url);
    let mut headers: Vec<(&str, &str)> = vec![("Content-Type", "application/json")];
    let auth;
    if !config.api_key.trim().is_empty() {
        auth = format!("Bearer {}", config.api_key.trim());
        headers.push(("Authorization", auth.as_str()));
    }
    let resp = transport.post_json(&url, &headers, &openai_body).await?;
    if stream {
        // Translate OpenAI SSE -> Claude SSE (error bodies pass through).
        let body = if (200..300).contains(&resp.status) {
            let model = request.get("model").and_then(Value::as_str).unwrap_or("");
            openai_sse_to_claude_sse(&resp.body, model)
        } else {
            resp.body.clone()
        };
        return Ok(json!({
            "status": resp.status,
            "headers": cors_headers(),
            "body": body,
        }));
    }
    let payload: Value = match serde_json::from_str(&resp.body) {
        Ok(v) => v,
        Err(_) => {
            if (200..300).contains(&resp.status) {
                return Err("Upstream returned a non-JSON response".to_string());
            }
            json!({"error": resp.body})
        }
    };
    let final_payload = if (200..300).contains(&resp.status) {
        // OpenAI response → Claude Messages shape. The dispatcher
        // argument order is (body, "openai", "claude") — the same
        // order the server uses in reverse for Claude→OpenAI
        // (`crates/server/src/lib.rs` `v1_post_chat_anthropic_native`).
        crate::chat_core::translate_non_streaming_response(
            &payload,
            &json!("openai"),
            &json!("claude"),
            None,
        )
        .map_err(|e| format!("OpenAI→Claude response translation failed: {e}"))?
    } else {
        payload
    };
    Ok(json!({
        "status": resp.status,
        "headers": cors_headers(),
        "body": final_payload,
    }))
}

/// POST handler — kept for the old signature; it cannot do IO without
/// an injected transport, so it errors and points at
/// [`post_with_upstream`].
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err(
        "upstream chat fetch not wired without an injected transport: use post_with_upstream"
            .to_string(),
    )
}

// ---------------------------------------------------------------------------
// OpenAI SSE -> Claude Messages SSE translation (stream:true)
// ---------------------------------------------------------------------------

/// Stateful OpenAI-chunk -> Claude-event translator. Feed parsed
/// `chat.completion.chunk` values with [`Self::push_chunk`], then
/// [`Self::finish`] at stream end. Events are returned as
/// `(event_name, data_json)` pairs in emission order.
#[derive(Debug, Default)]
pub struct ClaudeStreamTranslator {
    model: String,
    started: bool,
    finished: bool,
    /// Open content block: (index, kind) where kind is
    /// "text" | "thinking" | "tool_use".
    open_block: Option<(usize, &'static str)>,
    next_block_index: usize,
    /// OpenAI tool-call index -> Claude block index.
    tool_blocks: std::collections::HashMap<usize, usize>,
    input_tokens: i64,
    output_tokens: i64,
    stop_reason: Option<String>,
}

fn claude_stop_reason(finish: &str) -> &'static str {
    match finish {
        "stop" => "end_turn",
        "length" => "max_tokens",
        "tool_calls" | "function_call" => "tool_use",
        "content_filter" => "refusal",
        _ => "end_turn",
    }
}

impl ClaudeStreamTranslator {
    pub fn new(model: &str) -> Self {
        Self {
            model: model.to_string(),
            ..Default::default()
        }
    }

    fn ensure_started(&mut self, chunk: &Value, out: &mut Vec<(String, Value)>) {
        if self.started {
            return;
        }
        self.started = true;
        if let Some(u) = chunk.get("usage") {
            self.input_tokens = u.get("prompt_tokens").and_then(Value::as_i64).unwrap_or(0);
        }
        let id = chunk
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("msg_openproxy");
        let model = chunk
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
            .unwrap_or(&self.model)
            .to_string();
        out.push((
            "message_start".into(),
            json!({
                "type": "message_start",
                "message": {
                    "id": id, "type": "message", "role": "assistant", "model": model,
                    "content": [], "stop_reason": Value::Null, "stop_sequence": Value::Null,
                    "usage": {"input_tokens": self.input_tokens, "output_tokens": 0},
                },
            }),
        ));
        out.push(("ping".into(), json!({"type": "ping"})));
    }

    fn close_block(&mut self, out: &mut Vec<(String, Value)>) {
        if let Some((index, _)) = self.open_block.take() {
            out.push((
                "content_block_stop".into(),
                json!({"type": "content_block_stop", "index": index}),
            ));
        }
    }

    fn open_text_block(&mut self, kind: &'static str, out: &mut Vec<(String, Value)>) -> usize {
        if let Some((index, open_kind)) = self.open_block {
            if open_kind == kind {
                return index;
            }
            self.close_block(out);
        }
        let index = self.next_block_index;
        self.next_block_index += 1;
        let block = if kind == "thinking" {
            json!({"type": "thinking", "thinking": ""})
        } else {
            json!({"type": "text", "text": ""})
        };
        out.push((
            "content_block_start".into(),
            json!({"type": "content_block_start", "index": index, "content_block": block}),
        ));
        self.open_block = Some((index, kind));
        index
    }

    /// Translate one parsed OpenAI chunk into Claude events.
    pub fn push_chunk(&mut self, chunk: &Value) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        self.ensure_started(chunk, &mut out);
        if let Some(u) = chunk.get("usage") {
            if let Some(n) = u.get("prompt_tokens").and_then(Value::as_i64) {
                self.input_tokens = n;
            }
            if let Some(n) = u.get("completion_tokens").and_then(Value::as_i64) {
                self.output_tokens = n;
            }
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|c| c.first())
        else {
            return out;
        };
        let delta = choice.get("delta").cloned().unwrap_or(Value::Null);
        if let Some(text) = delta
            .get("reasoning_content")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            let index = self.open_text_block("thinking", &mut out);
            out.push((
                "content_block_delta".into(),
                json!({
                    "type": "content_block_delta", "index": index,
                    "delta": {"type": "thinking_delta", "thinking": text},
                }),
            ));
        }
        if let Some(text) = delta
            .get("content")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            let index = self.open_text_block("text", &mut out);
            out.push((
                "content_block_delta".into(),
                json!({
                    "type": "content_block_delta", "index": index,
                    "delta": {"type": "text_delta", "text": text},
                }),
            ));
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let tc_index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let func = call.get("function").cloned().unwrap_or(Value::Null);
                if !self.tool_blocks.contains_key(&tc_index) {
                    self.close_block(&mut out);
                    let index = self.next_block_index;
                    self.next_block_index += 1;
                    self.tool_blocks.insert(tc_index, index);
                    out.push((
                        "content_block_start".into(),
                        json!({
                            "type": "content_block_start", "index": index,
                            "content_block": {
                                "type": "tool_use",
                                "id": call.get("id").and_then(Value::as_str).unwrap_or(""),
                                "name": func.get("name").and_then(Value::as_str).unwrap_or(""),
                                "input": {},
                            },
                        }),
                    ));
                    self.open_block = Some((index, "tool_use"));
                }
                if let Some(args) = func
                    .get("arguments")
                    .and_then(Value::as_str)
                    .filter(|a| !a.is_empty())
                {
                    let index = self.tool_blocks[&tc_index];
                    out.push((
                        "content_block_delta".into(),
                        json!({
                            "type": "content_block_delta", "index": index,
                            "delta": {"type": "input_json_delta", "partial_json": args},
                        }),
                    ));
                }
            }
        }
        if let Some(finish) = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .filter(|f| !f.is_empty())
        {
            self.stop_reason = Some(claude_stop_reason(finish).to_string());
        }
        out
    }

    /// Emit the terminal events (`content_block_stop` for any open
    /// block, `message_delta`, `message_stop`). Idempotent.
    pub fn finish(&mut self) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        self.finished = true;
        if !self.started {
            self.ensure_started(&Value::Null, &mut out);
        }
        self.close_block(&mut out);
        out.push((
            "message_delta".into(),
            json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": self.stop_reason.clone().unwrap_or_else(|| "end_turn".into()),
                    "stop_sequence": Value::Null,
                },
                "usage": {"input_tokens": self.input_tokens, "output_tokens": self.output_tokens},
            }),
        ));
        out.push(("message_stop".into(), json!({"type": "message_stop"})));
        out
    }
}

/// Render `(event, data)` pairs as Claude SSE wire text.
pub fn render_claude_sse(events: &[(String, Value)]) -> String {
    let mut s = String::new();
    for (event, data) in events {
        s.push_str(&format!("event: {event}\ndata: {data}\n\n"));
    }
    s
}

/// Translate a whole OpenAI SSE body to Claude SSE text. Non-`data:`
/// lines and unparseable payloads are dropped; `[DONE]` terminates.
pub fn openai_sse_to_claude_sse(body: &str, model: &str) -> String {
    let mut tr = ClaudeStreamTranslator::new(model);
    let mut events = Vec::new();
    for line in body.lines() {
        let Some(data) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(chunk) = serde_json::from_str::<Value>(data) {
            events.extend(tr.push_chunk(&chunk));
        }
    }
    events.extend(tr.finish());
    render_claude_sse(&events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_completions_url_normalizes() {
        assert_eq!(
            chat_completions_url("http://h:1/v1"),
            "http://h:1/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("http://h:1/v1/chat/completions"),
            "http://h:1/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("http://h:1/"),
            "http://h:1/v1/chat/completions"
        );
    }

    #[test]
    fn claude_request_translates_to_openai() {
        let body = build_openai_request_body(&json!({
            "model": "anthropic/claude-sonnet-4-20250514",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .unwrap();
        // Claude → OpenAI: model is bare, messages carry over.
        assert_eq!(body["model"], "claude-sonnet-4-20250514");
        assert!(body["messages"].is_array());
    }

    #[test]
    fn build_openai_request_body_validates() {
        assert!(build_openai_request_body(&json!({})).is_err());
        assert!(build_openai_request_body(&json!({"model": "m"})).is_err());
    }

    #[test]
    fn openai_response_translates_back_to_claude() {
        // The exact leg `post_with_upstream` runs for non-streaming
        // calls: OpenAI chat.completion → Claude Messages shape.
        let openai = json!({
            "id": "chatcmpl-mock",
            "object": "chat.completion",
            "model": "claude-sonnet-4-20250514",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "Hello from mock"},
                "finish_reason": "stop",
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3},
        });
        let claude = crate::chat_core::translate_non_streaming_response(
            &openai,
            &json!("openai"),
            &json!("claude"),
            None,
        )
        .unwrap();
        assert!(
            claude.get("choices").is_none(),
            "not OpenAI-shaped: {claude}"
        );
        let content = claude["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "Hello from mock");
        assert_eq!(claude["stop_reason"], "end_turn");
    }

    #[test]
    fn openai_sse_translates_to_claude_events() {
        let sse = concat!(
            "data: {\"id\":\"chatcmpl-1\",\"model\":\"m\",\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n",
        );
        let out = openai_sse_to_claude_sse(sse, "m");
        assert!(out.contains("event: message_start"), "{out}");
        assert!(
            out.contains("\"text\":\"Hel\"") && out.contains("\"text\":\"lo\""),
            "{out}"
        );
        assert!(
            out.contains("event: message_delta") && out.contains("\"stop_reason\":\"end_turn\""),
            "{out}"
        );
        assert!(out.contains("\"output_tokens\":2"), "{out}");
        assert!(
            out.trim_end()
                .ends_with("event: message_stop\ndata: {\"type\":\"message_stop\"}"),
            "{out}"
        );
        assert!(!out.contains("[DONE]"));
    }

    #[test]
    fn claude_stream_tool_calls_and_thinking() {
        let mut tr = ClaudeStreamTranslator::new("m");
        let mut ev = tr.push_chunk(&json!({"id":"x","choices":[{"delta":{"reasoning_content":"hmm"},"finish_reason":null}]}));
        ev.extend(tr.push_chunk(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"f","arguments":"{\"a\":"}}]},"finish_reason":null}]})));
        ev.extend(tr.push_chunk(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"1}"}}]},"finish_reason":"tool_calls"}]})));
        ev.extend(tr.finish());
        let text = render_claude_sse(&ev);
        assert!(text.contains("thinking_delta"), "{text}");
        assert!(
            text.contains("\"type\":\"tool_use\"") && text.contains("input_json_delta"),
            "{text}"
        );
        assert!(text.contains("\"stop_reason\":\"tool_use\""), "{text}");
    }
}
