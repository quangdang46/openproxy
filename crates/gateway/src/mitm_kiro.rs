#![forbid(unsafe_code)]

//! Kiro MITM intercept transform — port of oracle
//! `js/9router/src/mitm/handlers/kiro.js` (+ the SSE line pump in
//! `handlers/base.js:pipeTransformedEventStream`).
//!
//! Oracle flow (`kiro.js:intercept`, ~line 500): the Kiro IDE posts a
//! CodeWhisperer JSON body to one of the kiro hosts
//! (`q.us-east-1.amazonaws.com`, `codewhisperer.us-east-1.amazonaws.com`,
//! `runtime.us-east-1.kiro.dev` — `config.js:TARGET_HOSTS` /
//! `getToolForHost`), either at legacy path `/generateAssistantResponse`
//! or `POST /` with `x-amz-target:
//! KiroRuntimeService.GenerateAssistantResponse` (`config.js:isChatRequest`).
//! When the extracted `conversationState...modelId` maps through the
//! persisted `mitmAlias` table, the handler rewrites the body to an
//! OpenAI chat-completions request for the local router
//! (`/v1/chat/completions`, `stream: true`, tools forwarded with
//! `tool_choice: "auto"`), then re-encodes the router's OpenAI SSE
//! stream as AWS EventStream binary frames for the IDE. No auth header
//! is injected into the IDE request itself; the router call carries
//! `Authorization: Bearer <ROUTER_API_KEY>` when configured
//! (`base.js:fetchRouter`), which the server's forward path already
//! does. Unmapped models / non-chat requests pass through untouched
//! (decision layer in [`crate::mitm::mitm_decision`]).

use openproxy_core::upstream_body::{BodyReadError, SseLineBuffer};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

// ─── CRC32 (standard, polynomial 0xEDB88320 — same as AWS EventStream) ───────

const fn crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut n = 0usize;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = crc32_table();

/// `crc32(buf)`.
pub fn crc32(buf: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in buf {
        crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ u32::from(b)) & 0xff) as usize];
    }
    crc ^ 0xffff_ffff
}

// ─── AWS EventStream frame builder ────────────────────────────────────────────

/// `encodeHeader(name, value)`: string header, type 7.
fn encode_header(name: &str, value: &str) -> Vec<u8> {
    let mut buf = Vec::with_capacity(1 + name.len() + 1 + 2 + value.len());
    buf.push(name.len() as u8);
    buf.extend_from_slice(name.as_bytes());
    buf.push(7); // string type
    buf.extend_from_slice(&(value.len() as u16).to_be_bytes());
    buf.extend_from_slice(value.as_bytes());
    buf
}

/// `buildEventStreamFrame(eventType, payload, contentType)`.
/// Layout: `[totalLen 4B][headersLen 4B][preludeCRC 4B][headers][payload]
/// [messageCRC 4B]`, all big-endian, with the three Smithy system headers.
pub fn build_event_stream_frame(event_type: &str, payload: &Value, content_type: &str) -> Vec<u8> {
    let payload_buf = match payload {
        Value::String(s) => s.clone().into_bytes(),
        other => other.to_string().into_bytes(),
    };
    let mut headers_buf = Vec::new();
    headers_buf.extend(encode_header(":message-type", "event"));
    headers_buf.extend(encode_header(":event-type", event_type));
    headers_buf.extend(encode_header(":content-type", content_type));
    let headers_len = headers_buf.len();
    let total_len = 4 + 4 + 4 + headers_len + payload_buf.len() + 4;
    let mut frame = vec![0u8; total_len];
    frame[0..4].copy_from_slice(&(total_len as u32).to_be_bytes());
    frame[4..8].copy_from_slice(&(headers_len as u32).to_be_bytes());
    let prelude_crc = crc32(&frame[0..8]);
    frame[8..12].copy_from_slice(&prelude_crc.to_be_bytes());
    frame[12..12 + headers_len].copy_from_slice(&headers_buf);
    frame[12 + headers_len..12 + headers_len + payload_buf.len()].copy_from_slice(&payload_buf);
    let message_crc = crc32(&frame[..total_len - 4]);
    frame[total_len - 4..].copy_from_slice(&message_crc.to_be_bytes());
    frame
}

/// `buildInitialResponseFrame(conversationId)`.
pub fn build_initial_response_frame(conversation_id: &str) -> Vec<u8> {
    build_event_stream_frame(
        "initial-response",
        &json!({ "conversationId": conversation_id }),
        "application/x-amz-json-1.0",
    )
}

// ─── CodeWhisperer → OpenAI conversion ───────────────────────────────────────

fn inline_image_mime(format: &str) -> Option<&'static str> {
    match format {
        "png" => Some("image/png"),
        "jpeg" | "jpg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// `safeArgsString(value)`.
fn safe_args_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        None | Some(Value::Null) => "{}".to_string(),
        Some(other) => other.to_string(),
    }
}

fn js_truthy_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// `convertUserInputMessage(uim)`.
pub fn convert_user_input_message(uim: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let tool_results = uim
        .pointer("/userInputMessageContext/toolResults")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for tr in &tool_results {
        let text = tr
            .get("content")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .map(|c| c.get("text").and_then(Value::as_str).unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        out.push(json!({
            "role": "tool",
            "tool_call_id": tr.get("toolUseId").and_then(Value::as_str).unwrap_or(""),
            "content": text,
        }));
    }
    let image_parts: Vec<Value> = uim
        .get("images")
        .and_then(Value::as_array)
        .map(|images| {
            images
                .iter()
                .filter_map(|image| {
                    let mime = inline_image_mime(image.get("format")?.as_str()?)?;
                    let bytes = image.pointer("/source/bytes")?.as_str()?;
                    if bytes.is_empty() {
                        return None;
                    }
                    Some(json!({
                        "type": "image_url",
                        "image_url": { "url": format!("data:{mime};base64,{bytes}") },
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    let text = uim
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !image_parts.is_empty() {
        let mut content = Vec::new();
        if !text.is_empty() {
            content.push(json!({ "type": "text", "text": text }));
        }
        content.extend(image_parts);
        out.push(json!({ "role": "user", "content": content }));
    } else if !text.is_empty() || tool_results.is_empty() {
        out.push(json!({ "role": "user", "content": text }));
    }
    out
}

/// `convertAssistantResponseMessage(arm)`.
pub fn convert_assistant_response_message(arm: &Value) -> Value {
    let tool_uses = arm
        .get("toolUses")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if !tool_uses.is_empty() {
        let tool_calls: Vec<Value> = tool_uses
            .iter()
            .map(|tu| {
                let id = js_truthy_str(tu.get("toolUseId"))
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        let millis = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis())
                            .unwrap_or(0);
                        format!("call_{millis}")
                    });
                json!({
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": tu.get("name").and_then(Value::as_str).unwrap_or(""),
                        "arguments": safe_args_string(tu.get("input")),
                    },
                })
            })
            .collect();
        let content = match js_truthy_str(arm.get("content")) {
            Some(c) => Value::String(c.to_string()),
            None => Value::Null,
        };
        return json!({ "role": "assistant", "content": content, "tool_calls": tool_calls });
    }
    json!({
        "role": "assistant",
        "content": arm.get("content").and_then(Value::as_str).unwrap_or(""),
    })
}

/// `codeWhispererToMessages(body)`.
pub fn code_whisperer_to_messages(body: &Value) -> Vec<Value> {
    let cs = body
        .get("conversationState")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mut messages = Vec::new();
    if let Some(history) = cs.get("history").and_then(Value::as_array) {
        for item in history {
            if let Some(uim) = item.get("userInputMessage") {
                messages.extend(convert_user_input_message(uim));
            } else if let Some(arm) = item.get("assistantResponseMessage") {
                messages.push(convert_assistant_response_message(arm));
            }
        }
    }
    if let Some(uim) = cs.pointer("/currentMessage/userInputMessage") {
        messages.extend(convert_user_input_message(uim));
    }
    messages
}

/// `extractTools(body)`.
pub fn extract_tools(body: &Value) -> Vec<Value> {
    let cs = body
        .get("conversationState")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let from_current = cs
        .pointer("/currentMessage/userInputMessage/userInputMessageContext/tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let cw_tools = if !from_current.is_empty() {
        from_current
    } else {
        cs.get("history")
            .and_then(Value::as_array)
            .and_then(|history| {
                history.iter().find_map(|h| {
                    h.pointer("/userInputMessage/userInputMessageContext/tools")
                        .and_then(Value::as_array)
                        .cloned()
                })
            })
            .unwrap_or_default()
    };
    cw_tools
        .iter()
        .map(|item| {
            let spec = item.get("toolSpecification").unwrap_or(item);
            let name = spec.get("name").and_then(Value::as_str).unwrap_or("");
            let description = js_truthy_str(spec.get("description"))
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!("Tool: {}", if name.is_empty() { "unknown" } else { name })
                });
            let parameters = spec
                .pointer("/inputSchema/json")
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {}, "required": [] }));
            json!({
                "type": "function",
                "function": { "name": name, "description": description, "parameters": parameters },
            })
        })
        .collect()
}

// ─── OpenAI SSE → EventStream binary conversion ───────────────────────────────

/// `initKiroState(modelId)`.
#[derive(Debug, Clone, Default)]
pub struct KiroState {
    pub model_id: Option<String>,
    pub tool_call_init: BTreeMap<i64, (String, String)>, // index → (id, name)
    pub has_tool_calls: bool,
    pub finish_sent: bool,
    pub usage: Option<Value>,
    pub in_think: bool,
    pub think_buf: String,
    pub initial_sent: bool,
}

impl KiroState {
    pub fn new(model_id: Option<String>) -> Self {
        Self {
            model_id: model_id.filter(|m| !m.is_empty()),
            ..Self::default()
        }
    }

    /// `withInitialFrame(state, frames)`.
    fn with_initial_frame(&mut self, frames: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
        if self.initial_sent {
            return frames;
        }
        self.initial_sent = true;
        let mut out = vec![build_initial_response_frame("")];
        out.extend(frames);
        out
    }
}

/// `extractThinking(text, state)`. Returns
/// `(thinking, text)`; replicates the oracle recursion, which keeps
/// only the first thinking block's content.
pub fn extract_thinking(text: &str, state: &mut KiroState) -> (Option<String>, Option<String>) {
    if text.is_empty() {
        return (None, None);
    }
    let mut working = text.to_string();
    if state.in_think && !state.think_buf.is_empty() {
        working = format!("{}{working}", state.think_buf);
        state.think_buf.clear();
        state.in_think = false;
    }
    let lower = working.to_lowercase();
    let (start_idx, tag) = match (lower.find("<thinking>"), lower.find("<think>")) {
        (Some(a), Some(b)) if b < a => (b, "<think>"),
        (Some(a), _) => (a, "<thinking>"),
        (None, Some(b)) => (b, "<think>"),
        (None, None) => return (None, Some(working)),
    };
    let close_tag = if tag == "<think>" {
        "</think>"
    } else {
        "</thinking>"
    };
    let Some(rel_end) = lower[start_idx + tag.len()..].find(close_tag) else {
        state.in_think = true;
        state.think_buf = working[start_idx..].to_string();
        let before = working[..start_idx].trim().to_string();
        return (
            None,
            if before.is_empty() {
                None
            } else {
                Some(before)
            },
        );
    };
    let end_idx = start_idx + tag.len() + rel_end;
    let thinking = working[start_idx + tag.len()..end_idx].to_string();
    let before = working[..start_idx].trim().to_string();
    let after = working[end_idx + close_tag.len()..].trim().to_string();
    let rest = [before, after]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("");
    let recurse_text = if rest.is_empty() {
        None
    } else {
        let mut fresh = KiroState::default();
        extract_thinking(&rest, &mut fresh).1
    };
    (
        if thinking.is_empty() {
            None
        } else {
            Some(thinking)
        },
        recurse_text,
    )
}

/// `emitFinish(state)`.
fn emit_finish(state: &mut KiroState) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    if state.has_tool_calls {
        // JS Object.keys on integer indices: ascending numeric order.
        for (id, name) in state.tool_call_init.values() {
            frames.push(build_event_stream_frame(
                "toolUseEvent",
                &json!({ "name": name, "stop": true, "toolUseId": id }),
                "application/json",
            ));
        }
    } else {
        frames.push(build_event_stream_frame(
            "messageStopEvent",
            &json!({}),
            "application/json",
        ));
    }
    state.finish_sent = true;
    if let Some(usage) = &state.usage {
        frames.push(build_event_stream_frame(
            "usageEvent",
            &json!({
                "inputTokens": usage.get("prompt_tokens").cloned().unwrap_or_else(|| json!(0)),
                "outputTokens": usage.get("completion_tokens").cloned().unwrap_or_else(|| json!(0)),
            }),
            "application/json",
        ));
    }
    state.tool_call_init.clear();
    frames
}

/// `convertOpenAIToKiro(chunk, state)`; `None` chunk is
/// the flush signal from `base.js:pipeTransformedEventStream`.
pub fn convert_openai_to_kiro(chunk: Option<&Value>, state: &mut KiroState) -> Vec<Vec<u8>> {
    let Some(chunk) = chunk else {
        if state.finish_sent {
            return Vec::new();
        }
        if state.in_think && !state.think_buf.is_empty() {
            state.in_think = false;
            let thinking = std::mem::take(&mut state.think_buf);
            let frame = build_event_stream_frame(
                "reasoningContentEvent",
                &json!({
                    "content": thinking,
                    "modelId": state.model_id.clone().unwrap_or_else(|| "kiro-unknown".into()),
                }),
                "application/json",
            );
            return state.with_initial_frame(vec![frame]);
        }
        let frame = build_event_stream_frame("messageStopEvent", &json!({}), "application/json");
        return state.with_initial_frame(vec![frame]);
    };

    let mut frames = Vec::new();
    let choice = chunk
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first());
    let delta = choice
        .and_then(|c| c.get("delta"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    if state.model_id.is_none()
        && let Some(m) = js_truthy_str(chunk.get("model"))
    {
        state.model_id = Some(m.to_string());
    }
    let model_id = state
        .model_id
        .clone()
        .unwrap_or_else(|| "unknown".to_string());
    if let Some(usage) = chunk.get("usage").filter(|u| !u.is_null()) {
        state.usage = Some(usage.clone());
    }

    if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
        state.has_tool_calls = true;
        for tc in tool_calls {
            let idx = tc.get("index").and_then(Value::as_i64).unwrap_or(0);
            let tc_id = js_truthy_str(tc.get("id"));
            let tc_name = js_truthy_str(tc.pointer("/function/name"));
            if let (Some(id), Some(name)) = (tc_id, tc_name)
                && !state.tool_call_init.contains_key(&idx)
            {
                state
                    .tool_call_init
                    .insert(idx, (id.to_string(), name.to_string()));
                frames.push(build_event_stream_frame(
                    "toolUseEvent",
                    &json!({ "name": name, "toolUseId": id }),
                    "application/json",
                ));
            }
            if let Some(args) = js_truthy_str(tc.pointer("/function/arguments")) {
                let (init_id, init_name) = state
                    .tool_call_init
                    .get(&idx)
                    .map(|(i, n)| (i.as_str(), n.as_str()))
                    .unwrap_or(("", ""));
                frames.push(build_event_stream_frame(
                    "toolUseEvent",
                    &json!({
                        "input": args,
                        "name": if init_name.is_empty() { tc_name.unwrap_or("") } else { init_name },
                        "toolUseId": if init_id.is_empty() { tc_id.unwrap_or("") } else { init_id },
                    }),
                    "application/json",
                ));
            }
        }
    }

    if let Some(reasoning) = js_truthy_str(delta.get("reasoning_content")) {
        frames.push(build_event_stream_frame(
            "reasoningContentEvent",
            &json!({ "content": reasoning, "modelId": model_id }),
            "application/json",
        ));
    }

    if let Some(content) = js_truthy_str(delta.get("content")) {
        let (thinking, text) = extract_thinking(content, state);
        if let Some(thinking) = thinking {
            frames.push(build_event_stream_frame(
                "reasoningContentEvent",
                &json!({ "content": thinking, "modelId": model_id }),
                "application/json",
            ));
        }
        if let Some(text) = text {
            frames.push(build_event_stream_frame(
                "assistantResponseEvent",
                &json!({ "content": text, "modelId": model_id }),
                "application/json",
            ));
        }
    }

    if choice
        .and_then(|c| c.get("finish_reason"))
        .is_some_and(|f| !f.is_null() && f.as_str() != Some(""))
    {
        frames.extend(emit_finish(state));
    }

    if frames.is_empty() && !state.initial_sent {
        return state.with_initial_frame(Vec::new());
    }
    state.with_initial_frame(frames)
}

/// Incremental OpenAI-SSE → EventStream decoder mirroring
/// `base.js:pipeTransformedEventStream`: `data:` lines only, `[DONE]`
/// skipped, unparseable lines skipped, flush on [`Self::finish`].
#[derive(Debug, Default)]
pub struct KiroSseDecoder {
    state: KiroState,
    buffer: SseLineBuffer,
    /// Oversize-line error deferred until frames completed
    /// before it have been returned (see `SseLineBuffer`).
    pending_error: Option<BodyReadError>,
}

impl KiroSseDecoder {
    pub fn new(mapped_model: &str) -> Self {
        Self {
            state: KiroState::new(Some(mapped_model.to_string())),
            buffer: SseLineBuffer::new(),
            pending_error: None,
        }
    }

    /// Feed one network chunk; returns concatenated EventStream
    /// frames. A line over
    /// [`openproxy_core::upstream_body::MAX_SSE_LINE_BYTES`] is
    /// an error (never a truncated frame); frames completed
    /// before it are returned first and the error surfaces on
    /// the next `push`/`finish`.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<u8>, BodyReadError> {
        if let Some(error) = self.pending_error.take() {
            return Err(error);
        }
        let push = self.buffer.push(&String::from_utf8_lossy(chunk));
        let mut out = Vec::new();
        for line in &push.lines {
            out.extend(self.handle_line(line));
        }
        match push.error {
            Some(error) if out.is_empty() => Err(error),
            Some(error) => {
                self.pending_error = Some(error);
                Ok(out)
            }
            None => Ok(out),
        }
    }

    /// Stream end: oracle flushes `transformFn(null, state)`.
    /// An oversize line fails the flush instead of emitting the
    /// terminal frames as if the stream had ended cleanly.
    pub fn finish(&mut self) -> Result<Vec<u8>, BodyReadError> {
        if let Some(error) = self.pending_error.take() {
            return Err(error);
        }
        let mut out = Vec::new();
        if let Some(rest) = self.buffer.finish()? {
            out.extend(self.handle_line(&rest));
        }
        for frame in convert_openai_to_kiro(None, &mut self.state) {
            out.extend(frame);
        }
        Ok(out)
    }

    fn handle_line(&mut self, line: &str) -> Vec<u8> {
        let trimmed = line.trim();
        let Some(data) = trimmed.strip_prefix("data:") else {
            return Vec::new();
        };
        let data = data.trim();
        if data == "[DONE]" {
            return Vec::new();
        }
        let Ok(parsed) = serde_json::from_str::<Value>(data) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for frame in convert_openai_to_kiro(Some(&parsed), &mut self.state) {
            out.extend(frame);
        }
        out
    }
}

// ─── MITM intercept entry point (request rewrite) ─────────────────────────────

/// `isBinaryEventStream(buffer)`.
pub fn is_binary_event_stream(buffer: &[u8]) -> bool {
    if buffer.len() < 12 {
        return false;
    }
    let total_len = u32::from_be_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]) as usize;
    let headers_len = u32::from_be_bytes([buffer[4], buffer[5], buffer[6], buffer[7]]) as usize;
    total_len > 12 && total_len < 1_000_000 && headers_len < total_len.saturating_sub(12)
}

/// Request rewrite of `intercept(req, res, bodyBuffer, mappedModel)`
/// CodeWhisperer body → OpenAI body for
/// `POST /v1/chat/completions`. Errors carry the oracle messages; the
/// caller answers 500 with [`kiro_mitm_error_body`].
pub fn kiro_openai_body(body_buffer: &[u8], mapped_model: &str) -> Result<Value, String> {
    if is_binary_event_stream(body_buffer) {
        return Err(format!(
            "Binary EventStream format detected ({}B) - request should use passthrough instead of intercept",
            body_buffer.len()
        ));
    }
    let body: Value = serde_json::from_slice(body_buffer).map_err(|e| e.to_string())?;
    let messages = code_whisperer_to_messages(&body);
    if messages.is_empty() {
        return Err("codeWhispererToMessages produced 0 messages — check request body".to_string());
    }
    let tools = extract_tools(&body);
    let mut openai_body = Map::new();
    openai_body.insert("model".into(), json!(mapped_model));
    openai_body.insert("messages".into(), Value::Array(messages));
    openai_body.insert("stream".into(), json!(true));
    if !tools.is_empty() {
        openai_body.insert("tools".into(), Value::Array(tools));
        openai_body.insert("tool_choice".into(), json!("auto"));
    }
    Ok(Value::Object(openai_body))
}

/// Oracle intercept error envelope: HTTP 500,
/// `{error:{message,type:"mitm_error",handler:"kiro"}}`.
pub fn kiro_mitm_error_body(message: &str) -> Value {
    json!({ "error": { "message": message, "type": "mitm_error", "handler": "kiro" } })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parse one frame back: (event_type, content_type, payload JSON).
    fn parse_frame(frame: &[u8]) -> (String, String, Value) {
        let total = u32::from_be_bytes(frame[0..4].try_into().unwrap()) as usize;
        let headers_len = u32::from_be_bytes(frame[4..8].try_into().unwrap()) as usize;
        assert_eq!(total, frame.len());
        assert_eq!(
            u32::from_be_bytes(frame[8..12].try_into().unwrap()),
            crc32(&frame[0..8]),
            "prelude CRC"
        );
        assert_eq!(
            u32::from_be_bytes(frame[total - 4..].try_into().unwrap()),
            crc32(&frame[..total - 4]),
            "message CRC"
        );
        let mut headers = std::collections::HashMap::new();
        let mut o = 12;
        let end = 12 + headers_len;
        while o < end {
            let name_len = frame[o] as usize;
            let name = String::from_utf8(frame[o + 1..o + 1 + name_len].to_vec()).unwrap();
            assert_eq!(frame[o + 1 + name_len], 7);
            let vlen = u16::from_be_bytes(
                frame[o + 2 + name_len..o + 4 + name_len]
                    .try_into()
                    .unwrap(),
            ) as usize;
            let value =
                String::from_utf8(frame[o + 4 + name_len..o + 4 + name_len + vlen].to_vec())
                    .unwrap();
            headers.insert(name, value);
            o += 4 + name_len + vlen;
        }
        let payload: Value = serde_json::from_slice(&frame[end..total - 4]).unwrap();
        (
            headers[":event-type"].clone(),
            headers[":content-type"].clone(),
            payload,
        )
    }

    fn parse_frames(bytes: &[u8]) -> Vec<(String, String, Value)> {
        let mut out = Vec::new();
        let mut o = 0;
        while o < bytes.len() {
            let total = u32::from_be_bytes(bytes[o..o + 4].try_into().unwrap()) as usize;
            out.push(parse_frame(&bytes[o..o + total]));
            o += total;
        }
        out
    }

    #[test]
    fn crc32_known_vector() {
        // Standard CRC-32 check value for "123456789".
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn initial_frame_shape() {
        let (event, ct, payload) = parse_frame(&build_initial_response_frame(""));
        assert_eq!(event, "initial-response");
        assert_eq!(ct, "application/x-amz-json-1.0");
        assert_eq!(payload, json!({ "conversationId": "" }));
    }

    #[test]
    fn rewrite_messages_tools_images_tool_results() {
        let body = json!({
            "conversationState": {
                "history": [
                    { "userInputMessage": { "content": "hi", "userInputMessageContext": { "tools": [
                        { "toolSpecification": { "name": "read", "description": "Read file",
                          "inputSchema": { "json": { "type": "object" } } } }
                    ] } } },
                    { "assistantResponseMessage": { "content": null, "toolUses": [
                        { "toolUseId": "t1", "name": "read", "input": { "path": "a" } }
                    ] } },
                    { "userInputMessage": { "content": "", "userInputMessageContext": { "toolResults": [
                        { "toolUseId": "t1", "content": [{ "text": "file body" }] }
                    ] } } }
                ],
                "currentMessage": { "userInputMessage": {
                    "content": "look", "modelId": "claude-sonnet-4.5",
                    "images": [{ "format": "png", "source": { "bytes": "AAAA" } },
                               { "format": "bmp", "source": { "bytes": "BBBB" } }]
                } }
            }
        });
        let out = kiro_openai_body(body.to_string().as_bytes(), "provider/model").unwrap();
        assert_eq!(out["model"], "provider/model");
        assert_eq!(out["stream"], true);
        assert_eq!(out["tool_choice"], "auto");
        assert_eq!(out["tools"][0]["function"]["name"], "read");
        let msgs = out["messages"].as_array().unwrap();
        assert_eq!(msgs[0], json!({ "role": "user", "content": "hi" }));
        assert_eq!(
            msgs[1]["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"a\"}"
        );
        assert_eq!(
            msgs[2],
            json!({ "role": "tool", "tool_call_id": "t1", "content": "file body" })
        );
        // bmp image filtered out; png becomes data URL part after text.
        assert_eq!(
            msgs[3]["content"][0],
            json!({ "type": "text", "text": "look" })
        );
        assert_eq!(
            msgs[3]["content"][1]["image_url"]["url"],
            "data:image/png;base64,AAAA"
        );
        assert_eq!(msgs.len(), 4);
    }

    #[test]
    fn rewrite_rejects_binary_and_empty() {
        let frame = build_initial_response_frame("");
        let err = kiro_openai_body(&frame, "m").unwrap_err();
        assert!(
            err.starts_with("Binary EventStream format detected"),
            "{err}"
        );
        assert!(is_binary_event_stream(&frame));
        assert!(!is_binary_event_stream(b"{\"a\":1}"));
        let err = kiro_openai_body(b"{}", "m").unwrap_err();
        assert!(err.contains("produced 0 messages"), "{err}");
        assert_eq!(
            kiro_mitm_error_body("x"),
            json!({ "error": { "message": "x", "type": "mitm_error", "handler": "kiro" } })
        );
    }

    #[test]
    fn sse_to_eventstream_text_thinking_usage() {
        let mut dec = KiroSseDecoder::new("provider/model");
        let mut bytes = Vec::new();
        // Split mid-line to prove incremental buffering.
        bytes.extend(dec.push(b"data: {\"model\":\"provider/model\",\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\nda").unwrap());
        bytes.extend(
            dec.push(
                b"ta: {\"choices\":[{\"delta\":{\"content\":\"<thinking>plan</thinking>hello\"}}]}\n",
            )
            .unwrap(),
        );
        bytes.extend(dec.push(b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5}}\n").unwrap());
        bytes.extend(dec.push(b"data: [DONE]\n").unwrap());
        bytes.extend(dec.finish().unwrap());
        let frames = parse_frames(&bytes);
        let events: Vec<&str> = frames.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(
            events,
            [
                "initial-response",
                "reasoningContentEvent",
                "assistantResponseEvent",
                "messageStopEvent",
                "usageEvent"
            ]
        );
        assert_eq!(frames[1].2["content"], "plan");
        assert_eq!(frames[2].2["content"], "hello");
        assert_eq!(frames[2].2["modelId"], "provider/model");
        assert_eq!(frames[4].2, json!({ "inputTokens": 3, "outputTokens": 5 }));
    }

    #[test]
    fn sse_to_eventstream_tool_calls() {
        let mut dec = KiroSseDecoder::new("m");
        let mut bytes = Vec::new();
        bytes.extend(dec.push(b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"p\\\":\"}}]}}]}\n").unwrap());
        bytes.extend(dec.push(b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n").unwrap());
        bytes.extend(dec.finish().unwrap());
        let frames = parse_frames(&bytes);
        let events: Vec<&str> = frames.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(
            events,
            [
                "initial-response",
                "toolUseEvent",
                "toolUseEvent",
                "toolUseEvent",
                "toolUseEvent"
            ]
        );
        assert_eq!(frames[1].2, json!({ "name": "read", "toolUseId": "c1" }));
        assert_eq!(frames[2].2["input"], "{\"p\":");
        assert_eq!(
            frames[4].2,
            json!({ "name": "read", "stop": true, "toolUseId": "c1" })
        );
    }

    #[test]
    fn flush_without_finish_emits_stop_once() {
        let mut dec = KiroSseDecoder::new("m");
        let mut bytes = dec.push(b"not sse\ndata: {bad json}\n").unwrap();
        bytes.extend(dec.finish().unwrap());
        let frames = parse_frames(&bytes);
        let events: Vec<&str> = frames.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(events, ["initial-response", "messageStopEvent"]);
    }

    #[test]
    fn thinking_split_across_chunks() {
        let mut state = KiroState::new(Some("m".into()));
        let f1 = convert_openai_to_kiro(
            Some(&json!({ "choices": [{ "delta": { "content": "pre <thinking>par" } }] })),
            &mut state,
        );
        let frames: Vec<_> = f1.iter().map(|f| parse_frame(f)).collect();
        assert_eq!(frames[1].0, "assistantResponseEvent");
        assert_eq!(frames[1].2["content"], "pre");
        let f2 = convert_openai_to_kiro(
            Some(&json!({ "choices": [{ "delta": { "content": "tial</thinking>done" } }] })),
            &mut state,
        );
        let frames: Vec<_> = f2.iter().map(|f| parse_frame(f)).collect();
        assert_eq!(frames[0].0, "reasoningContentEvent");
        assert_eq!(frames[0].2["content"], "partial");
        assert_eq!(frames[1].2["content"], "done");
    }
    #[test]
    fn oversize_sse_line_errors() {
        use openproxy_core::upstream_body::MAX_SSE_LINE_BYTES;
        let mut dec = KiroSseDecoder::new("m");
        let err = dec.push(&vec![b'x'; MAX_SSE_LINE_BYTES + 1]).unwrap_err();
        assert!(err.is_too_large(), "{err}");
        assert!(dec.finish().is_err());
    }
}
