//! Precise-501 IDE transports: cursor (Connect/protobuf
//! legacy StreamUnifiedChatWithTools + AgentService run-frame
//! builder), qoder/qoder-cn (COSY-signed agent SSE), devin-cli
//! (ACP JSON-RPC over stdio subprocess).
//!
//! Oracle sources: `js/9router/open-sse/executors/{cursor,qoder,
//! devin-cli}.js`, `utils/.cursorProtobuf.orig.js`,
//! `utils/cursorChecksum.js`, `shared/qoder/{cosy,encoding}.js`.
//! Pure shaping already ported is reused (`cursor_protobuf`,
//! `cursor_checksum`, `qoder_cosy::build_cosy_headers`,
//! `qoder_encoding::qoder_encode_body`, `executors_qoder::*`,
//! `executors_devin_cli::{build_prompt_text,extract_result_text}`).
//!
//! Cursor AgentService (`agent.api5.cursor.sh`) bidirectional
//! HTTP/2 streaming (mid-stream exec/KV replies) lives in
//! [`crate::cursor_agent`]; the legacy Connect path below is the
//! oracle's non-agent route (`makeFetchRequest`). Devin
//! client-tools MCP bridge: [`crate::devin_mcp_bridge`]. Qoder
//! attachment upload rewrite: [`crate::qoder_attachment_rewrite`].

#![forbid(unsafe_code)]

use crate::cursor_protobuf::{FieldValue, WireType, encode_field, encode_varint};
use crate::precise_chat::ChatOutcome;
use crate::precise_media::{
    MAX_DECOMPRESSED_FRAME_BYTES, TransportError, TransportResult, read_decompressed_capped,
};
use openproxy_core::upstream_body::{MAX_UPSTREAM_BODY_BYTES, read_body_capped, read_text_capped};
use serde_json::{Value, json};
use std::time::Duration;

fn upstream(message: impl Into<String>) -> TransportError {
    TransportError::new(502, message)
}

fn len_field(field: u32, data: &[u8]) -> Vec<u8> {
    encode_field(field, WireType::Len, &FieldValue::Len(data.to_vec()))
}
fn str_field(field: u32, text: &str) -> Vec<u8> {
    len_field(field, text.as_bytes())
}
fn varint_field(field: u32, value: u64) -> Vec<u8> {
    encode_field(field, WireType::Varint, &FieldValue::Varint(value))
}
fn concat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.iter().flat_map(|p| p.iter().copied()).collect()
}

// ---------------------------------------------------------------------------
// cursor
// ---------------------------------------------------------------------------

pub const CURSOR_BASE: &str = "https://api2.cursor.sh";
pub const CURSOR_CHAT_PATH: &str = "/aiserver.v1.ChatService/StreamUnifiedChatWithTools";
pub const CURSOR_AGENT_PATH: &str = "/agent.v1.AgentService/Run";

pub fn connect_frame(payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(0x00);
    frame.extend((payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

/// One decoded Connect frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectFrame {
    pub flags: u8,
    pub payload: Vec<u8>,
}

/// Oracle `readCursorFrame`/`decompressPayload` over a full buffer:
/// flags 0x01 gzip, 0x02 trailer, 0x03 both (zlib/raw-deflate
/// fallbacks for trailer frames).
pub fn cursor_parse_frames(body: &[u8]) -> Vec<ConnectFrame> {
    let mut frames = Vec::new();
    let mut offset = 0usize;
    while offset + 5 <= body.len() {
        let flags = body[offset];
        let len = u32::from_be_bytes([
            body[offset + 1],
            body[offset + 2],
            body[offset + 3],
            body[offset + 4],
        ]) as usize;
        if offset + 5 + len > body.len() {
            break;
        }
        let raw = &body[offset + 5..offset + 5 + len];
        offset += 5 + len;
        let payload = if flags & 0x01 != 0 || flags == 0x02 {
            decompress_cursor_payload(raw).unwrap_or_else(|_| raw.to_vec())
        } else {
            raw.to_vec()
        };
        frames.push(ConnectFrame { flags, payload });
    }
    frames
}

fn decompress_cursor_payload(raw: &[u8]) -> std::io::Result<Vec<u8>> {
    // JSON error frames are never compressed (oracle byte guard).
    if raw.len() > 10 && raw[0] == b'{' && raw[1] == b'"' {
        return Ok(raw.to_vec());
    }
    // Every decoder attempt is capped: an over-cap frame errors
    // out of all three and the caller falls back to the raw
    // (input-bounded) bytes, never an unbounded allocation.
    if let Ok(out) = read_decompressed_capped(
        flate2::read::GzDecoder::new(raw),
        MAX_DECOMPRESSED_FRAME_BYTES,
    ) {
        return Ok(out);
    }
    if let Ok(out) = read_decompressed_capped(
        flate2::read::ZlibDecoder::new(raw),
        MAX_DECOMPRESSED_FRAME_BYTES,
    ) {
        return Ok(out);
    }
    read_decompressed_capped(
        flate2::read::DeflateDecoder::new(raw),
        MAX_DECOMPRESSED_FRAME_BYTES,
    )
}

fn format_tool_name(name: &str) -> String {
    let base = if name.is_empty() { "tool" } else { name };
    if let Some(rest) = base.strip_prefix("mcp__") {
        if let Some(idx) = rest.find("__") {
            let server = if idx == 0 { "custom" } else { &rest[..idx] };
            let tool = &rest[idx + 2..];
            let tool = if tool.is_empty() { "tool" } else { tool };
            return format!("mcp_{server}_{tool}");
        }
        return format!("mcp_custom_{}", if rest.is_empty() { "tool" } else { rest });
    }
    if base.starts_with("mcp_") {
        base.to_string()
    } else {
        format!("mcp_custom_{base}")
    }
}

fn parse_tool_name(formatted: &str) -> (String, String) {
    let Some(tail) = formatted.strip_prefix("mcp_") else {
        return (
            "custom".to_string(),
            if formatted.is_empty() {
                "tool".to_string()
            } else {
                formatted.to_string()
            },
        );
    };
    match tail.find('_') {
        None => (
            "custom".to_string(),
            if tail.is_empty() {
                "tool".to_string()
            } else {
                tail.to_string()
            },
        ),
        Some(idx) => (
            if idx == 0 {
                "custom".to_string()
            } else {
                tail[..idx].to_string()
            },
            {
                let tool = &tail[idx + 1..];
                if tool.is_empty() {
                    "tool".to_string()
                } else {
                    tool.to_string()
                }
            },
        ),
    }
}

fn parse_tool_id(id: &str) -> (String, Option<String>) {
    match id.find("\nmc_") {
        Some(idx) => (id[..idx].to_string(), Some(id[idx + 4..].to_string())),
        None => (id.to_string(), None),
    }
}

/// Oracle `encodeToolResult` (ConversationMessage.ToolResult).
pub fn cursor_encode_tool_result(tool_result: &Value) -> Vec<u8> {
    let original_name = tool_result
        .get("tool_name")
        .or_else(|| tool_result.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let tool_name = format_tool_name(original_name);
    let raw_args = tool_result
        .get("raw_args")
        .and_then(Value::as_str)
        .unwrap_or("{}");
    let result_content = tool_result
        .get("result_content")
        .or_else(|| tool_result.get("result"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let (tool_call_id, model_call_id) = parse_tool_id(
        tool_result
            .get("tool_call_id")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    let tool_index = tool_result
        .get("tool_index")
        .or_else(|| tool_result.get("index"))
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .unwrap_or(1);
    let (server_name, selected_tool) = parse_tool_name(&tool_name);

    let mcp_result = concat(&[str_field(1, &selected_tool), str_field(2, result_content)]);
    let mut cv2_result = vec![
        varint_field(1, 19),
        len_field(28, &mcp_result),
        str_field(35, &tool_call_id),
    ];
    if let Some(mc) = &model_call_id {
        cv2_result.push(str_field(48, mc));
    }
    cv2_result.push(varint_field(49, tool_index));

    let mcp_params_tool = concat(&[
        str_field(1, &selected_tool),
        str_field(3, raw_args),
        str_field(4, &server_name),
    ]);
    let mcp_params = len_field(1, &mcp_params_tool);
    let mut cv2_call = vec![
        varint_field(1, 19),
        len_field(27, &mcp_params),
        str_field(3, &tool_call_id),
        str_field(9, &tool_name),
        str_field(10, raw_args),
        varint_field(48, tool_index),
    ];
    if let Some(mc) = &model_call_id {
        cv2_call.push(str_field(49, mc));
    }

    let mut parts = vec![
        str_field(1, &tool_call_id),
        str_field(2, &tool_name),
        varint_field(3, tool_index),
    ];
    if let Some(mc) = &model_call_id {
        parts.push(str_field(12, mc));
    }
    parts.push(str_field(5, raw_args));
    parts.push(len_field(8, &concat(&cv2_result)));
    parts.push(len_field(11, &concat(&cv2_call)));
    concat(&parts)
}

fn cursor_encode_message(
    content: &str,
    role: u64,
    message_id: &str,
    is_last: bool,
    has_tools: bool,
    tool_results: &[Value],
) -> Vec<u8> {
    let mut parts = vec![
        str_field(1, content),
        varint_field(2, role),
        str_field(13, message_id),
    ];
    for tr in tool_results {
        parts.push(len_field(18, &cursor_encode_tool_result(tr)));
    }
    parts.push(varint_field(29, u64::from(has_tools)));
    parts.push(varint_field(47, if has_tools { 2 } else { 1 }));
    if is_last && has_tools {
        parts.push(len_field(51, &encode_varint(1)));
    }
    concat(&parts)
}

fn cursor_encode_metadata() -> Vec<u8> {
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "/".to_string());
    let timestamp = crate::handler_seam::iso_from_ms(crate::entropy::now_ms() as i64);
    concat(&[
        str_field(1, platform),
        str_field(2, arch),
        str_field(3, "v20.0.0"),
        str_field(4, &cwd),
        str_field(5, &timestamp),
    ])
}

fn cursor_encode_mcp_tool(tool: &Value) -> Vec<u8> {
    let function = tool.get("function").unwrap_or(tool);
    let name = function.get("name").and_then(Value::as_str).unwrap_or("");
    let description = function
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    let schema = function
        .get("parameters")
        .or_else(|| function.get("input_schema"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mut parts = Vec::new();
    if !name.is_empty() {
        parts.push(str_field(1, name));
    }
    if !description.is_empty() {
        parts.push(str_field(2, description));
    }
    if schema.as_object().is_some_and(|o| !o.is_empty()) {
        parts.push(str_field(3, &schema.to_string()));
    }
    parts.push(str_field(4, "custom"));
    concat(&parts)
}

/// Oracle `generateCursorBody` = Connect frame around
/// `buildChatRequest` (field 1 = StreamUnifiedChatRequest).
/// Messages are the already-translated cursor shape
/// (`{role, content, tool_calls?, tool_results?}`).
pub fn cursor_generate_body(
    messages: &[Value],
    model: &str,
    tools: &[Value],
    reasoning_effort: Option<&str>,
    force_agent_mode: bool,
) -> Vec<u8> {
    let has_tools = !tools.is_empty();
    let is_agentic = has_tools || force_agent_mode;

    // Guardrail: split mixed assistant tool_calls+tool_results.
    let mut normalized: Vec<Value> = Vec::new();
    for (i, msg) in messages.iter().enumerate() {
        let has_calls = msg
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let has_results = msg
            .get("tool_results")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        if msg.get("role").and_then(Value::as_str) == Some("assistant") && has_calls && has_results
        {
            let mut kept = msg.clone();
            kept["tool_results"] = json!([]);
            normalized.push(kept);
            let next = messages.get(i + 1);
            let next_has_results = next.is_some_and(|n| {
                n.get("role").and_then(Value::as_str) == Some("assistant")
                    && n.get("tool_results")
                        .and_then(Value::as_array)
                        .is_some_and(|a| !a.is_empty())
            });
            let ids = |m: &Value| -> std::collections::HashSet<String> {
                m.get("tool_results")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|tr| {
                                tr.get("tool_call_id")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let same_ids = next.is_some_and(|n| {
                let (a, b) = (ids(msg), ids(n));
                !a.is_empty() && a == b
            });
            if !(next_has_results && same_ids) {
                normalized.push(json!({
                    "role": "assistant",
                    "content": "",
                    "tool_results": msg.get("tool_results").cloned().unwrap_or(json!([])),
                }));
            }
            continue;
        }
        normalized.push(msg.clone());
    }

    let thinking_level: u64 = match reasoning_effort {
        Some("medium") => 1,
        Some("high") => 2,
        _ => 0,
    };

    let mut parts: Vec<Vec<u8>> = Vec::new();
    let mut message_ids: Vec<(String, u64)> = Vec::new();
    for (i, msg) in normalized.iter().enumerate() {
        let role: u64 = if msg.get("role").and_then(Value::as_str) == Some("user") {
            1
        } else {
            2
        };
        let msg_id = crate::entropy::random_uuid();
        let is_last = i + 1 == normalized.len();
        let content = match msg.get("content") {
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => String::new(),
        };
        let tool_results = msg
            .get("tool_results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        parts.push(len_field(
            1,
            &cursor_encode_message(&content, role, &msg_id, is_last, has_tools, &tool_results),
        ));
        message_ids.push((msg_id, role));
    }
    parts.push(varint_field(2, 1));
    parts.push(len_field(
        3,
        &crate::cursor_protobuf::encode_instruction(""),
    ));
    parts.push(varint_field(4, 1));
    parts.push(len_field(5, &crate::cursor_protobuf::encode_model(model)));
    parts.push(str_field(8, ""));
    parts.push(varint_field(13, 1));
    parts.push(len_field(
        15,
        &crate::cursor_protobuf::encode_cursor_setting(),
    ));
    parts.push(varint_field(19, 1));
    parts.push(str_field(23, &crate::entropy::random_uuid()));
    parts.push(len_field(26, &cursor_encode_metadata()));
    parts.push(varint_field(27, u64::from(is_agentic)));
    if is_agentic {
        parts.push(len_field(29, &encode_varint(1)));
    }
    for (msg_id, role) in &message_ids {
        parts.push(len_field(
            30,
            &crate::cursor_protobuf::encode_message_id(msg_id, *role as u32, None),
        ));
    }
    for tool in tools {
        parts.push(len_field(34, &cursor_encode_mcp_tool(tool)));
    }
    parts.push(varint_field(35, 0));
    parts.push(varint_field(38, 0));
    parts.push(varint_field(46, if is_agentic { 2 } else { 1 }));
    parts.push(str_field(47, ""));
    parts.push(varint_field(48, u64::from(!is_agentic)));
    parts.push(varint_field(49, thinking_level));
    parts.push(varint_field(51, 0));
    parts.push(varint_field(53, 1));
    parts.push(str_field(54, if is_agentic { "Agent" } else { "Ask" }));

    connect_frame(&len_field(1, &concat(&parts)))
}

/// Oracle `buildCursorHeaders` (utils/cursorChecksum.js).
pub fn cursor_build_headers(
    access_token: &str,
    machine_id: Option<&str>,
    ghost_mode: bool,
) -> TransportResult<Vec<(String, String)>> {
    let clean_token = access_token
        .split_once("::")
        .map(|(_, rest)| rest)
        .unwrap_or(access_token);
    let effective_machine_id = match machine_id.filter(|m| !m.is_empty()) {
        Some(m) => m.to_string(),
        None => crate::cursor_checksum::generate_hashed_64_hex(
            &Value::String(clean_token.to_string()),
            Some(&Value::String("machineId".to_string())),
        )
        .map_err(upstream)?,
    };
    let session_id =
        crate::cursor_checksum::generate_session_id(&Value::String(clean_token.to_string()))
            .map_err(upstream)?;
    let client_key = crate::cursor_checksum::generate_hashed_64_hex(
        &Value::String(clean_token.to_string()),
        None,
    )
    .map_err(upstream)?;
    let checksum = crate::cursor_checksum::generate_cursor_checksum(
        &Value::String(effective_machine_id),
        crate::entropy::now_ms() as f64,
    )
    .map_err(upstream)?;
    let os = match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "macos",
        _ => "linux",
    };
    let arch = if std::env::consts::ARCH == "aarch64" {
        "aarch64"
    } else {
        "x64"
    };
    Ok(vec![
        ("authorization".into(), format!("Bearer {clean_token}")),
        ("connect-accept-encoding".into(), "gzip".into()),
        ("connect-protocol-version".into(), "1".into()),
        ("content-type".into(), "application/connect+proto".into()),
        ("user-agent".into(), "connect-es/1.6.1".into()),
        (
            "x-amzn-trace-id".into(),
            format!("Root={}", crate::entropy::random_uuid()),
        ),
        ("x-client-key".into(), client_key),
        ("x-cursor-checksum".into(), checksum),
        ("x-cursor-client-version".into(), "3.12.17".into()),
        (
            "x-cursor-client-commit".into(),
            "0fb762053c34788bb7760d5673f8a6d4c8589d50".into(),
        ),
        ("x-cursor-client-type".into(), "ide".into()),
        ("x-cursor-client-os".into(), os.into()),
        ("x-cursor-client-arch".into(), arch.into()),
        ("x-cursor-client-device-type".into(), "desktop".into()),
        (
            "x-cursor-config-version".into(),
            crate::entropy::random_uuid(),
        ),
        (
            "x-cursor-timezone".into(),
            std::env::var("TZ").unwrap_or_else(|_| "UTC".to_string()),
        ),
        (
            "x-ghost-mode".into(),
            if ghost_mode { "true" } else { "false" }.into(),
        ),
        ("x-request-id".into(), crate::entropy::random_uuid()),
        ("x-session-id".into(), session_id),
    ])
}

/// Parse a legacy Cursor response buffer (oracle
/// `transformProtobufToJSON` core): text/thinking accumulation,
/// tool-call accumulation by id, JSON error frames, composer
/// thinking fallback.
pub fn cursor_parse_response(body: &[u8], model: &str) -> TransportResult<ChatOutcome> {
    let mut outcome = ChatOutcome {
        finish_reason: "stop".to_string(),
        ..Default::default()
    };
    let mut tool_map: Vec<(String, Value, bool)> = Vec::new();
    for frame in cursor_parse_frames(body) {
        let payload = &frame.payload;
        if payload.first() == Some(&b'{')
            && let Ok(text) = std::str::from_utf8(payload)
            && text.contains("\"error\"")
        {
            if !outcome.content.is_empty() || !tool_map.is_empty() {
                break;
            }
            let parsed: Value =
                openproxy_core::json_depth::parse_guarded_json_str(text).unwrap_or(Value::Null);
            let message = parsed
                .pointer("/error/details/0/debug/details/title")
                .and_then(Value::as_str)
                .or_else(|| {
                    parsed
                        .pointer("/error/details/0/debug/details/detail")
                        .and_then(Value::as_str)
                })
                .or_else(|| parsed.pointer("/error/message").and_then(Value::as_str))
                .unwrap_or("API Error")
                .to_string();
            let rate_limited =
                parsed.pointer("/error/code").and_then(Value::as_str) == Some("resource_exhausted");
            return Err(TransportError::new(
                if rate_limited { 429 } else { 400 },
                message,
            ));
        }
        let result = crate::cursor_protobuf::extract_text_from_response(payload);
        if let Some(tool_call) = result.tool_call {
            if let Some(entry) = tool_map.iter_mut().find(|(id, _, _)| *id == tool_call.id) {
                let args = entry.1["function"]["arguments"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                entry.1["function"]["arguments"] =
                    Value::String(format!("{args}{}", tool_call.arguments));
                entry.2 = tool_call.is_last;
            } else {
                tool_map.push((
                    tool_call.id.clone(),
                    json!({
                        "id": tool_call.id,
                        "type": "function",
                        "function": {
                            "name": tool_call.name,
                            "arguments": tool_call.arguments,
                        }
                    }),
                    tool_call.is_last,
                ));
            }
        }
        if let Some(text) = result.text
            && !text.is_empty()
        {
            outcome.deltas.push(text.clone());
            outcome.content.push_str(&text);
        }
        if let Some(thinking) = result.thinking {
            outcome.reasoning.push_str(&thinking);
            outcome.reasoning_deltas.push(thinking);
        }
    }
    outcome.tool_calls = tool_map.into_iter().map(|(_, call, _)| call).collect();
    if !outcome.tool_calls.is_empty() {
        outcome.finish_reason = "tool_calls".to_string();
    }
    // Composer models hide visible content inside thinking.
    let model_id = model.rsplit('/').next().unwrap_or(model);
    if outcome.content.is_empty()
        && model_id.to_lowercase().starts_with("composer")
        && outcome.reasoning.contains("</think>")
        && let Some(idx) = outcome.reasoning.rfind("</think>")
    {
        outcome.content = outcome.reasoning[idx + 8..].trim_start().to_string();
    }
    Ok(outcome)
}

/// Legacy Cursor turn over plain HTTPS Connect (oracle fetch path;
/// upstream also accepts HTTP/2 — same frames either way).
#[allow(clippy::too_many_arguments)]
pub async fn cursor_chat(
    access_token: &str,
    machine_id: Option<&str>,
    ghost_mode: bool,
    model: &str,
    messages: &[Value],
    tools: &[Value],
    reasoning_effort: Option<&str>,
    base_url_override: Option<&str>,
) -> TransportResult<ChatOutcome> {
    let machine_id = machine_id
        .filter(|m| !m.is_empty())
        .ok_or_else(|| TransportError::new(400, "Machine ID is required for Cursor API"))?;
    let headers = cursor_build_headers(access_token, Some(machine_id), ghost_mode)?;
    let body = cursor_generate_body(messages, model, tools, reasoning_effort, false);
    let url = match base_url_override {
        Some(base) => format!("{}{CURSOR_CHAT_PATH}", base.trim_end_matches('/')),
        None => format!("{CURSOR_BASE}{CURSOR_CHAT_PATH}"),
    };
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| upstream(e.to_string()))?;
    let mut req = http.post(&url).body(body);
    for (name, value) in headers {
        req = req.header(name, value);
    }
    let res = req.send().await.map_err(|e| upstream(e.to_string()))?;
    let status = res.status().as_u16();
    let bytes = read_body_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    if status != 200 {
        return Err(TransportError::new(
            status,
            format!(
                "[{status}]: {}",
                String::from_utf8_lossy(&bytes[..bytes.len().min(500)])
            ),
        ));
    }
    cursor_parse_response(&bytes, model)
}

/// AgentService RunRequest frame.
/// Carried by the bidi h2 transport in [`crate::cursor_agent`].
pub fn cursor_build_agent_run_frame(
    messages: &[Value],
    model: &str,
    tools: &[Value],
    reasoning_effort: Option<&str>,
) -> TransportResult<Vec<u8>> {
    fn text_of(msg: &Value) -> String {
        match msg.get("content") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(parts)) => parts
                .iter()
                .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        }
    }
    let system = messages
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("system"))
        .map(text_of)
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let chat: Vec<&Value> = messages
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) != Some("system"))
        .collect();
    let current_idx = chat
        .iter()
        .rposition(|m| m.get("role").and_then(Value::as_str) == Some("user"));
    let current = match current_idx {
        Some(idx) => Some(chat[idx]),
        None => chat.last().copied(),
    };
    let history_end = current_idx.unwrap_or_else(|| chat.len().saturating_sub(1));
    let mut history: Vec<Vec<u8>> = Vec::new();
    for msg in &chat[..history_end.min(chat.len())] {
        let mut extras = Vec::new();
        if msg.get("role").and_then(Value::as_str) == Some("assistant")
            && let Some(calls) = msg.get("tool_calls").and_then(Value::as_array)
        {
            for tc in calls {
                extras.push(format!(
                    "[tool_call id={} name={} args={}]",
                    tc.get("id").and_then(Value::as_str).unwrap_or(""),
                    tc.pointer("/function/name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool"),
                    tc.pointer("/function/arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("{}")
                ));
            }
        }
        if msg.get("role").and_then(Value::as_str) == Some("tool") {
            extras.push(format!(
                "[tool_result id={}]",
                msg.get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
            ));
        }
        let text_body = [text_of(msg), extras.join("\n")]
            .into_iter()
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if text_body.is_empty() {
            continue;
        }
        let text = str_field(1, &text_body);
        let entry = if msg.get("role").and_then(Value::as_str) == Some("assistant") {
            len_field(2, &len_field(1, &len_field(1, &text)))
        } else {
            len_field(1, &len_field(1, &len_field(1, &text)))
        };
        history.push(entry);
    }
    let raw_user = current.map(text_of).unwrap_or_default();
    let raw_user = if raw_user.is_empty() {
        "Continue.".to_string()
    } else {
        raw_user
    };
    let user_text = if system.is_empty() {
        raw_user
    } else {
        format!("{system}\n\n{raw_user}")
    };
    let user_message = concat(&[
        str_field(1, &user_text),
        str_field(2, &crate::entropy::random_uuid()),
        len_field(3, &[]),
        varint_field(4, 1),
    ]);
    let mut user_action = vec![len_field(1, &user_message)];
    if !history.is_empty() {
        let conversation_history = concat(
            &history
                .iter()
                .map(|entry| len_field(1, entry))
                .collect::<Vec<_>>(),
        );
        user_action.push(len_field(7, &conversation_history));
    }
    let conversation_action = len_field(1, &concat(&user_action));
    let effort = reasoning_effort.unwrap_or_default().to_lowercase();
    let effort_value = match effort.as_str() {
        "ultra" => "max",
        "minimal" => "low",
        other => other,
    };
    let mut requested_model = vec![str_field(1, model), varint_field(7, 1)];
    if !effort_value.is_empty() && effort_value != "none" {
        let key = if model.to_lowercase().contains("gpt-") {
            "reasoning"
        } else {
            "effort"
        };
        requested_model.push(len_field(
            3,
            &concat(&[str_field(1, key), str_field(2, effort_value)]),
        ));
    }
    let model_details = concat(&[
        str_field(1, model),
        str_field(3, model),
        str_field(4, model),
    ]);
    let mcp_tools = crate::cursor_protobuf::encode_mcp_tools(&Value::Array(tools.to_vec()))
        .map_err(upstream)?;
    let mcp_bytes: Vec<u8> = mcp_tools
        .get("$bytes")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|n| n.as_u64().map(|b| b as u8))
                .collect()
        })
        .unwrap_or_default();
    let mut run_request = vec![
        len_field(1, &[]),
        len_field(2, &conversation_action),
        len_field(3, &model_details),
    ];
    if !mcp_bytes.is_empty() {
        run_request.push(len_field(4, &mcp_bytes));
    }
    run_request.push(len_field(9, &concat(&requested_model)));
    Ok(connect_frame(&len_field(1, &concat(&run_request))))
}

// ---------------------------------------------------------------------------
// qoder / qoder-cn (executors/qoder.js)
// ---------------------------------------------------------------------------

pub const QODER_CHAT_SIG_PATH: &str = "/api/v2/service/pro/sse/agent_chat_generation";

#[derive(Debug, Clone, Default)]
pub struct QoderCredentials {
    pub user_id: String,
    pub access_token: String,
    pub name: String,
    pub email: String,
    pub machine_id: Option<String>,
    /// `"cn"` for qoder-cn, anything else intl.
    pub region: Option<String>,
}

pub fn qoder_chat_url(creds: &QoderCredentials, base_override: Option<&str>) -> String {
    let base = match base_override {
        Some(base) => base.trim_end_matches('/').to_string(),
        None => {
            let credentials = json!({"accessToken": creds.access_token});
            let region = creds.region.as_ref().map(|r| Value::String(r.clone()));
            crate::qoder_constants::qoder_inference_base(&credentials, region.as_ref())
                .unwrap_or("https://api3.qoder.sh")
                .to_string()
        }
    };
    format!(
        "{base}/algo{QODER_CHAT_SIG_PATH}?FetchKeys=llm_model_result&AgentId=agent_common&Encode=1"
    )
}

/// Oracle `buildQoderRequestBody` payload (model_config supplied by
/// the caller — live catalog fetch / static fallback stays with the
/// server's model resolver). Attachment upload rewrite runs in
/// [`qoder_chat`] before this (oracle order: rewrite, then
/// normalize).
pub fn qoder_build_payload(
    model: &str,
    body: &Value,
    user_id: &str,
    model_config: &Value,
) -> TransportResult<(String, Value)> {
    let qoder_key = model.strip_prefix("qoder/").unwrap_or(model).to_string();
    let incoming = body.get("messages").cloned().unwrap_or_else(|| json!([]));
    let normalized = crate::executors_qoder::normalize_messages(incoming).map_err(upstream)?;
    let messages = normalized
        .get("messages")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let system_text = normalized
        .get("systemText")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let tools = body.get("tools").cloned().unwrap_or(Value::Null);
    let is_reasoning = model_config
        .get("is_reasoning")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let max_output = model_config
        .get("max_output_tokens")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let mut max_tokens: f64 = if max_output > 0.0 {
        max_output
    } else {
        32_768.0
    };
    for key in ["max_tokens", "max_completion_tokens"] {
        if let Some(limit) = body.get(key).and_then(Value::as_f64)
            && limit > 0.0
            && limit < max_tokens
        {
            max_tokens = limit;
        }
    }
    let last_user = crate::executors_qoder::last_user_text(messages.clone())
        .map_err(upstream)?
        .as_str()
        .unwrap_or_default()
        .to_string();
    let session_id = crate::executors_qoder::stable_hash(
        Value::String("qoder-session".to_string()),
        Some(vec![
            Value::String(user_id.to_string()),
            Value::String(qoder_key.clone()),
        ]),
    )
    .map_err(upstream)?;
    let record_id = crate::executors_qoder::stable_chat_record_id(
        Value::String(qoder_key.clone()),
        messages.clone(),
        tools.clone(),
        json!(max_tokens),
    )
    .map_err(upstream)?;
    let truncate = |s: &str, n: usize| -> String { s.chars().take(n).collect() };
    let payload = json!({
        "request_id": crate::entropy::random_uuid(),
        "request_set_id": record_id,
        "chat_record_id": record_id,
        "session_id": session_id,
        "stream": true,
        "chat_task": "FREE_INPUT",
        "is_reply": true,
        "is_retry": false,
        "source": 1,
        "version": "3",
        "session_type": "qodercli",
        "agent_id": "agent_common",
        "task_id": "common",
        "code_language": "",
        "chat_prompt": "",
        "image_urls": null,
        "aliyun_user_type": "",
        "system": system_text,
        "messages": messages,
        "tools": if tools.is_array() { tools } else { json!([]) },
        "parameters": {"max_tokens": max_tokens},
        "chat_context": {
            "chatPrompt": "",
            "imageUrls": null,
            "extra": {
                "context": [],
                "modelConfig": {"key": qoder_key, "is_reasoning": is_reasoning},
                "originalContent": last_user,
            },
            "features": [],
            "text": last_user,
        },
        "model_config": model_config,
        "business": {
            "product": "cli",
            "version": "1.0.0",
            "type": "agent",
            "stage": "start",
            "id": crate::entropy::random_uuid(),
            "name": truncate(&last_user, 30),
            "begin_at": crate::entropy::now_ms(),
        },
    });
    Ok((qoder_key, payload))
}

/// Unwrap Qoder `{statusCodeValue, body}` SSE envelopes into OpenAI
/// chunks. Billing blocks (code 110/112, pricingUrl) → 403;
/// model-queue bodies are reported via `queued` for caller replay.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QoderOutcome {
    pub outcome: ChatOutcome,
    pub queued: bool,
    pub chunks: Vec<Value>,
}

pub fn qoder_parse_sse(sse_text: &str) -> TransportResult<QoderOutcome> {
    let mut result = QoderOutcome::default();
    result.outcome.finish_reason = "stop".to_string();
    for raw_line in sse_text.lines() {
        let line = raw_line.trim();
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim_start();
        if data == "[DONE]" {
            break;
        }
        let Ok(envelope) = openproxy_core::json_depth::parse_guarded_json_str(data) else {
            continue;
        };
        let status = envelope
            .get("statusCodeValue")
            .and_then(|v| match v {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.parse().ok(),
                _ => None,
            })
            .unwrap_or(200.0);
        let inner = match envelope.get("body") {
            Some(Value::String(s)) => s.clone(),
            Some(other) if !other.is_null() => other.to_string(),
            _ => String::new(),
        };
        if crate::qoder_queue::is_qoder_queued_body(&Value::String(inner.clone())) {
            result.queued = true;
            continue;
        }
        let billing = crate::executors_qoder::is_billing_block(Value::String(inner.clone()))
            .unwrap_or(Value::Bool(false))
            .as_bool()
            .unwrap_or(false);
        if billing {
            return Err(TransportError::new(
                403,
                format!("qoder billing block: {}", &inner[..inner.len().min(300)]),
            ));
        }
        if status != 200.0 {
            return Err(TransportError::new(
                status as u16,
                format!(
                    "qoder upstream status {status}: {}",
                    &inner[..inner.len().min(300)]
                ),
            ));
        }
        if inner.trim() == "[DONE]" {
            break;
        }
        let Ok(chunk) = openproxy_core::json_depth::parse_guarded_json_str(&inner) else {
            continue;
        };
        if let Some(delta) = chunk
            .pointer("/choices/0/delta/content")
            .and_then(Value::as_str)
            && !delta.is_empty()
        {
            result.outcome.deltas.push(delta.to_string());
            result.outcome.content.push_str(delta);
        }
        if let Some(reasoning) = chunk
            .pointer("/choices/0/delta/reasoning_content")
            .and_then(Value::as_str)
        {
            result.outcome.reasoning.push_str(reasoning);
            result.outcome.reasoning_deltas.push(reasoning.to_string());
        }
        if let Some(calls) = chunk
            .pointer("/choices/0/delta/tool_calls")
            .and_then(Value::as_array)
        {
            result.outcome.tool_calls.extend(calls.iter().cloned());
            result.outcome.finish_reason = "tool_calls".to_string();
        }
        if let Some(usage) = chunk.get("usage") {
            result.outcome.prompt_tokens = usage
                .get("prompt_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(result.outcome.prompt_tokens);
            result.outcome.completion_tokens = usage
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(result.outcome.completion_tokens);
        }
        result.chunks.push(chunk);
    }
    Ok(result)
}

/// Full Qoder turn: encode body → COSY-sign → POST → unwrap SSE.
/// PAT (`pt-…`) exchange and live model_config fetch stay with the
/// server credential/model resolvers (oracle
/// `resolveQoderCredentials`/`getQoderModelConfig`); a missing
/// model_config falls back to the static Sonus/Cantus blocks, else
/// the oracle's hard error. Queued responses replay with fresh
/// signatures up to `max_queue_replays` (oracle queue budget).
pub async fn qoder_chat(
    creds: &QoderCredentials,
    model: &str,
    body: &Value,
    model_config: Option<&Value>,
    base_url_override: Option<&str>,
    max_queue_replays: u32,
    queue_delay: Duration,
) -> TransportResult<ChatOutcome> {
    if creds.user_id.is_empty() {
        return Err(TransportError::new(
            401,
            "qoder credential is missing userId; reconnect the account",
        ));
    }
    if creds.access_token.is_empty() {
        return Err(TransportError::new(
            401,
            "qoder credential is missing accessToken; reconnect the account",
        ));
    }
    let qoder_key = model.strip_prefix("qoder/").unwrap_or(model);
    let static_config;
    let model_config = match model_config {
        Some(config) => config,
        None => {
            static_config = crate::qoder_constants::get_qoder_static_model_config(
                &Value::String(qoder_key.to_string()),
            )
            .ok_or_else(|| {
                TransportError::new(
                    400,
                    format!(
                        "qoder: model_config for \"{qoder_key}\" not yet known (run a model list fetch or check upstream connectivity)"
                    ),
                )
            })?;
            &static_config
        }
    };
    // Oracle buildQoderRequestBody: clone messages, rewrite
    // attachments (upload data-URI images to the file API, stub
    // huge files), warn-and-continue on failure, then normalize.
    let mut body = body.clone();
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        crate::qoder_attachment_rewrite::rewrite_qoder_message_attachments(
            messages,
            creds,
            base_url_override,
        )
        .await;
    }
    let (qoder_key, payload) = qoder_build_payload(model, &body, &creds.user_id, model_config)?;
    let url = qoder_chat_url(creds, base_url_override);
    let machine_id = match &creds.machine_id {
        Some(m) if !m.is_empty() => Value::String(m.clone()),
        _ => crate::qoder_cosy::derive_machine_id(Value::String(creds.user_id.clone()), None)
            .map_err(upstream)?,
    };
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| upstream(e.to_string()))?;

    for attempt in 0..=max_queue_replays {
        let plain = payload.to_string().into_bytes();
        let encoded = crate::qoder_encoding::qoder_encode_body(&plain);
        // Encoded body is latin1 bytes (oracle Buffer.from(str,"latin1")).
        let encoded_bytes: Vec<u8> = encoded.chars().map(|c| c as u32 as u8).collect();
        let cosy = crate::qoder_cosy::build_cosy_headers(
            json!({"$buffer": encoded_bytes.iter().map(|b| Value::from(*b)).collect::<Vec<_>>() }),
            Value::String(url.clone()),
            json!({
                "userId": creds.user_id,
                "authToken": creds.access_token,
                "name": creds.name,
                "email": creds.email,
                "machineId": machine_id,
            }),
            None,
        )
        .map_err(|e| TransportError::new(401, format!("qoder cosy signing failed: {e}")))?;
        let model_source = payload
            .pointer("/model_config/source")
            .and_then(Value::as_str)
            .unwrap_or("system");
        let mut req = http
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .header("Cache-Control", "no-cache")
            .header("X-Model-Key", &qoder_key)
            .header("X-Model-Source", model_source)
            .header("Accept-Encoding", "identity")
            .body(encoded_bytes);
        if let Some(headers) = cosy.as_object() {
            for (name, value) in headers {
                if let Some(value) = value.as_str() {
                    req = req.header(name, value);
                }
            }
        }
        let res = req.send().await.map_err(|e| upstream(e.to_string()))?;
        let status = res.status().as_u16();
        let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| upstream(e.to_string()))?;
        if status != 200 {
            return Err(TransportError::new(
                status,
                format!(
                    "qoder upstream HTTP {status}: {}",
                    &text[..text.len().min(300)]
                ),
            ));
        }
        let parsed = qoder_parse_sse(&text)?;
        if parsed.queued && attempt < max_queue_replays {
            tokio::time::sleep(queue_delay).await;
            continue;
        }
        if parsed.queued {
            return Err(TransportError::new(
                429,
                "qoder model queue did not drain within the replay budget",
            ));
        }
        return Ok(parsed.outcome);
    }
    Err(upstream("qoder queue replay exhausted"))
}

// ---------------------------------------------------------------------------
// devin-cli (executors/devin-cli.js — ACP stdio)
// ---------------------------------------------------------------------------

/// `CLI_DEVIN_BIN` → installer paths → PATH.
pub fn devin_resolve_bin() -> String {
    if let Ok(env_bin) = std::env::var("CLI_DEVIN_BIN") {
        let env_bin = env_bin.trim();
        if !env_bin.is_empty() {
            return env_bin.to_string();
        }
    }
    // Windows usually has no HOME; the profile dir is USERPROFILE.
    let home = std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var("USERPROFILE").ok())
        .unwrap_or_default();
    let candidates: Vec<std::path::PathBuf> = if cfg!(target_os = "windows") {
        let local =
            std::env::var("LOCALAPPDATA").unwrap_or_else(|_| format!("{home}\\AppData\\Local"));
        vec![
            format!("{local}\\devin\\cli\\bin\\devin.exe").into(),
            format!("{home}\\.local\\bin\\devin.exe").into(),
            format!("{home}\\scoop\\shims\\devin.exe").into(),
            format!("{local}\\Programs\\devin\\devin.exe").into(),
        ]
    } else {
        vec![
            format!("{home}/.local/share/devin/bin/devin").into(),
            format!("{home}/.devin/bin/devin").into(),
            format!("{home}/.local/bin/devin").into(),
            "/opt/homebrew/bin/devin".into(),
            "/usr/local/bin/devin".into(),
            "/usr/bin/devin".into(),
        ]
    };
    for candidate in candidates {
        if candidate.exists() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    if cfg!(target_os = "windows") {
        "devin.exe".to_string()
    } else {
        "devin".to_string()
    }
}

#[derive(Debug, Clone, Default)]
pub struct DevinOptions {
    /// Explicit binary (tests / `CLI_DEVIN_BIN` equivalent).
    pub bin: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    /// `session/new` mcpServers passthrough. When the client-tools
    /// bridge is active (body tools present) the oracle sends `[]`
    /// here and spawns servers via the throwaway MCP config dir
    /// instead (see `devin_mcp_bridge`).
    pub mcp_servers: Value,
    pub timeout: Duration,
}

impl DevinOptions {
    pub fn new() -> Self {
        Self {
            timeout: Duration::from_secs(600),
            mcp_servers: json!([]),
            ..Default::default()
        }
    }
}

/// Synchronous ACP turn: spawn `devin acp`, initialize →
/// session/new → session/prompt, collect `session/update`
/// notifications, auto-approve permission requests (oracle
/// headless behaviour). Callers should `spawn_blocking`.
/// Messages-only entry (no client tools); prefer
/// [`devin_acp_chat_with_body`] so `body.tools` reach the
/// client-tools MCP bridge.
pub fn devin_acp_chat(
    model: &str,
    messages: &Value,
    options: &DevinOptions,
) -> TransportResult<ChatOutcome> {
    devin_acp_chat_with_body(model, &json!({ "messages": messages }), options)
}

/// Full-body ACP turn:
/// `body.tools` are exposed as the `clientTools` MCP server,
/// prior tool results seed it, workspace cwd resolves from the
/// body, and a client-tool call ends the turn with
/// finish_reason `tool_calls`.
pub fn devin_acp_chat_with_body(
    model: &str,
    body: &Value,
    options: &DevinOptions,
) -> TransportResult<ChatOutcome> {
    use std::io::{BufRead, BufReader, Write as _};
    let messages = body
        .get("messages")
        .filter(|m| m.is_array())
        .or_else(|| body.get("input").filter(|m| m.is_array()))
        .cloned()
        .unwrap_or_else(|| json!([]));
    let tools: Vec<Value> = body
        .get("tools")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter(|t| !t.is_null()).cloned().collect())
        .unwrap_or_default();
    // Client-tools MCP bridge: throwaway XDG_CONFIG_HOME with
    // devin/config.json (removed on drop, after the turn).
    let bridge_command = crate::devin_mcp_bridge::default_bridge_command();
    let mcp_config =
        crate::devin_mcp_bridge::prepare_mcp_config(&tools, &messages, None, &bridge_command);
    let has_client_tools = mcp_config
        .as_ref()
        .is_some_and(|config| config.has_client_tools);
    let mut bridge = crate::devin_mcp_bridge::ClientToolBridge::new(has_client_tools);
    let prompt_text = crate::executors_devin_cli::build_prompt_text(&messages)
        .map_err(|e| TransportError::new(400, e))?;
    let bin = options.bin.clone().unwrap_or_else(devin_resolve_bin);
    let mut args = options.args.clone();
    if args.is_empty() {
        args.push("acp".to_string());
        if let Ok(agent_type) = std::env::var("CLI_DEVIN_AGENT_TYPE")
            && !agent_type.trim().is_empty()
        {
            args.push("--agent-type".to_string());
            args.push(agent_type.trim().to_string());
        }
    }
    let cwd = options
        .cwd
        .clone()
        .filter(|c| std::path::Path::new(c).is_dir())
        .unwrap_or_else(|| crate::devin_mcp_bridge::resolve_workspace_cwd(body));
    let mut command = std::process::Command::new(&bin);
    command
        .args(&args)
        .current_dir(&cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (key, value) in &options.env {
        command.env(key, value);
    }
    // Oracle: auto-approve tool execution headlessly (default
    // mode would hang on the first shell/exec permission prompt).
    if !options
        .env
        .iter()
        .any(|(k, _)| k == "DEVIN_PERMISSION_MODE")
    {
        let mode = std::env::var("DEVIN_PERMISSION_MODE")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "bypass".to_string());
        command.env("DEVIN_PERMISSION_MODE", mode);
    }
    if let Some(config) = &mcp_config {
        command.env("XDG_CONFIG_HOME", &config.dir);
    }
    // Own process group: the Devin CLI spawns the client-tools
    // MCP bridge (and tool subprocesses) as grandchildren, so
    // ending the turn must tree-kill, not just kill the leader
    // and orphan them holding the stdio pipes.
    openproxy_core::proc_util::own_process_group(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| TransportError::new(503, format!("Devin CLI spawn error: {e} (bin={bin})")))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    // Drain stderr so the child never blocks on a full pipe.
    // Discard, never accumulate: a spewing child must not OOM us.
    if let Some(mut stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        });
    }
    // Reader thread + bounded channel gives us a timeout on a
    // blocking pipe and backpressure when the child outruns the
    // consumer. Lines are capped: one ACP frame is one JSON line,
    // and an unbounded line is an unbounded allocation.
    const MAX_ACP_LINE_BYTES: u64 = 32 * 1024 * 1024;
    let (tx, rx) = std::sync::mpsc::sync_channel::<String>(256);
    std::thread::spawn(move || {
        use std::io::Read as _;
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match reader
                .by_ref()
                .take(MAX_ACP_LINE_BYTES)
                .read_line(&mut line)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if line.len() as u64 >= MAX_ACP_LINE_BYTES && !line.ends_with('\n') {
                        break; // oversized frame: drop the stream
                    }
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut next_id = 0u64;
    let mut send_rpc = |stdin: &mut std::process::ChildStdin,
                        method: &str,
                        params: Value|
     -> TransportResult<u64> {
        next_id += 1;
        let line = json!({
            "jsonrpc": "2.0",
            "id": next_id,
            "method": method,
            "params": params,
        })
        .to_string();
        writeln!(stdin, "{line}")
            .and_then(|_| stdin.flush())
            .map_err(|e| upstream(format!("Devin ACP write failed: {e}")))?;
        Ok(next_id)
    };

    let result = (|| -> TransportResult<ChatOutcome> {
        let mut outcome = ChatOutcome {
            finish_reason: "stop".to_string(),
            ..Default::default()
        };
        let mut stage = 0u8; // 0 initialize, 1 session/new, 2 prompt
        send_rpc(
            &mut stdin,
            "initialize",
            json!({
                "protocolVersion": "0.3",
                "clientInfo": {"name": "9router", "version": "1.0"},
                "capabilities": {},
            }),
        )?;
        let deadline = std::time::Instant::now() + options.timeout;
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err(TransportError::new(504, "Devin ACP turn timed out"));
            }
            let line = match rx.recv_timeout(remaining) {
                Ok(line) => line,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    return Err(TransportError::new(504, "Devin ACP turn timed out"));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    if stage == 2 && !outcome.content.is_empty() {
                        return Ok(outcome);
                    }
                    return Err(upstream("Devin CLI exited before completing the turn"));
                }
            };
            let Ok(msg) = openproxy_core::json_depth::parse_guarded_json_str(&line) else {
                continue;
            };
            if let Some(error) = msg.get("error")
                && msg.get("method").is_none()
            {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Devin ACP error");
                return Err(upstream(format!("Devin ACP error: {message}")));
            }
            match msg.get("method").and_then(Value::as_str) {
                Some("session/request_permission") => {
                    if let Some(id) = msg.get("id") {
                        let options_list = msg
                            .pointer("/params/options")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        // Oracle: first /allow/i kind, else first option.
                        let allow = options_list
                            .iter()
                            .find(|o| {
                                o.get("kind")
                                    .and_then(Value::as_str)
                                    .is_some_and(|k| k.to_lowercase().contains("allow"))
                            })
                            .or_else(|| options_list.first());
                        let outcome_value = match allow {
                            Some(option) => json!({
                                "outcome": "selected",
                                "optionId": option.get("optionId").cloned().unwrap_or(Value::Null),
                            }),
                            None => json!({"outcome": "cancelled"}),
                        };
                        let reply = json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {"outcome": outcome_value},
                        })
                        .to_string();
                        writeln!(stdin, "{reply}")
                            .and_then(|_| stdin.flush())
                            .map_err(|e| upstream(e.to_string()))?;
                    }
                }
                Some("_cognition.ai/agent_stopped") | Some("$/agent_stopped") => {
                    // Oracle: cause=error carries errorMessage.
                    if msg.pointer("/params/cause").and_then(Value::as_str) == Some("error") {
                        let message = msg
                            .pointer("/params/errorMessage")
                            .and_then(Value::as_str)
                            .or_else(|| msg.pointer("/params/message").and_then(Value::as_str))
                            .or_else(|| msg.pointer("/params/error").and_then(Value::as_str))
                            .unwrap_or("Devin agent error");
                        return Err(upstream(message.to_string()));
                    }
                    return Ok(outcome);
                }
                Some("session/update") | Some("$/update") => {
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    let update = params
                        .get("update")
                        .cloned()
                        .unwrap_or_else(|| params.clone());
                    let kind = update
                        .get("sessionUpdate")
                        .and_then(Value::as_str)
                        .or_else(|| params.get("type").and_then(Value::as_str))
                        .unwrap_or("");
                    // Client-tools bridge (oracle): a devin call into
                    // the exposed MCP becomes an OpenAI tool_call and
                    // ends the turn; tool_call updates are consumed
                    // while client tools are exposed.
                    match bridge.on_tool_update(kind, &update) {
                        crate::devin_mcp_bridge::BridgeAction::EmitToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            outcome.tool_calls.push(json!({
                                "id": id,
                                "type": "function",
                                "function": { "name": name, "arguments": arguments },
                            }));
                            outcome.finish_reason = "tool_calls".to_string();
                            return Ok(outcome);
                        }
                        crate::devin_mcp_bridge::BridgeAction::Consume => {}
                        crate::devin_mcp_bridge::BridgeAction::Pass => match kind {
                            "agent_message_chunk"
                            | "message_delta"
                            | "text_delta"
                            | "content_delta" => {
                                let text = update
                                    .pointer("/content/text")
                                    .and_then(Value::as_str)
                                    .or_else(|| update.get("text").and_then(Value::as_str))
                                    .unwrap_or("");
                                // Bounded accumulation: a spewing
                                // child within the turn timeout must
                                // not grow the outcome without limit.
                                if outcome.content.len() + outcome.reasoning.len()
                                    > 16 * 1024 * 1024
                                {
                                    return Err(upstream("Devin ACP output exceeded 16MiB cap"));
                                }
                                if !text.is_empty() {
                                    outcome.deltas.push(text.to_string());
                                    outcome.content.push_str(text);
                                }
                            }
                            "agent_thought_chunk" => {
                                let text = update
                                    .pointer("/content/text")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                if !text.is_empty() {
                                    outcome.reasoning.push_str(text);
                                    outcome.reasoning_deltas.push(text.to_string());
                                }
                            }
                            "tool_call" | "tool_call_update" => {
                                outcome.tool_calls.push(update.clone());
                            }
                            _ => {}
                        },
                    }
                }
                Some(_) => {}
                None => {
                    // JSON-RPC response.
                    let Some(result) = msg.get("result") else {
                        continue;
                    };
                    match stage {
                        0 => {
                            stage = 1;
                            // Oracle sends [] here; MCP servers spawn
                            // from the throwaway config dir instead.
                            let mcp_servers = if mcp_config.is_some() {
                                json!([])
                            } else {
                                options.mcp_servers.clone()
                            };
                            let mut params = json!({
                                "cwd": cwd,
                                "mcpServers": mcp_servers,
                            });
                            if !model.is_empty() {
                                params["model"] = Value::String(model.to_string());
                            }
                            send_rpc(&mut stdin, "session/new", params)?;
                        }
                        1 => {
                            let session_id = result
                                .get("sessionId")
                                .and_then(Value::as_str)
                                .ok_or_else(|| {
                                    upstream("Devin ACP: session/new returned no sessionId")
                                })?
                                .to_string();
                            outcome.session_id = Some(session_id.clone());
                            stage = 2;
                            send_rpc(
                                &mut stdin,
                                "session/prompt",
                                json!({
                                    "sessionId": session_id,
                                    "prompt": [{"type": "text", "text": prompt_text}],
                                }),
                            )?;
                        }
                        _ => {
                            if outcome.content.is_empty() {
                                let text =
                                    crate::executors_devin_cli::extract_result_text(Some(result))
                                        .unwrap_or_default();
                                if !text.is_empty() {
                                    outcome.deltas.push(text.clone());
                                    outcome.content = text;
                                }
                            }
                            let stop_reason = result
                                .get("stopReason")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if stop_reason == "cancelled" {
                                outcome.finish_reason = "stop".to_string();
                            }
                            return Ok(outcome);
                        }
                    }
                }
            }
        }
    })();
    // Short grace: this runs at the end of every turn, and the
    // tree normally dies on TERM immediately (group-empty probe
    // returns early); a TERM-ignoring tree is KILLed after it.
    openproxy_core::proc_util::terminate_child_tree(&mut child, Duration::from_millis(500));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::precise_media::mock::{Mock, Route};

    #[test]
    fn cursor_body_and_headers() {
        let body = cursor_generate_body(
            &[json!({"role": "user", "content": "hello"})],
            "gpt-5",
            &[],
            Some("high"),
            false,
        );
        assert_eq!(body[0], 0);
        let len = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
        assert_eq!(len, body.len() - 5);
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("hello"));
        assert!(text.contains("gpt-5"));
        assert!(text.contains("Ask"));
        let headers = cursor_build_headers("user::tok", Some("machine1"), true).unwrap();
        let names: Vec<&str> = headers.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"x-cursor-checksum"));
        assert!(
            headers
                .iter()
                .any(|(n, v)| n == "authorization" && v == "Bearer tok")
        );
    }

    #[test]
    fn cursor_frame_gzip_and_parse() {
        use std::io::Write as _;
        // Response payload: field2 { field1: "hi" }.
        let payload = len_field(2, &str_field(1, "hi"));
        let mut gz = Vec::new();
        let mut encoder = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::default());
        encoder.write_all(&payload).unwrap();
        drop(encoder);
        let mut frame = vec![0x01u8];
        frame.extend((gz.len() as u32).to_be_bytes());
        frame.extend_from_slice(&gz);
        let outcome = cursor_parse_response(&frame, "gpt-5").unwrap();
        assert_eq!(outcome.content, "hi");
        // JSON error frame.
        let err_payload = br#"{"error":{"code":"resource_exhausted","message":"slow down"}}"#;
        let mut err_frame = vec![0u8];
        err_frame.extend((err_payload.len() as u32).to_be_bytes());
        err_frame.extend_from_slice(err_payload);
        let err = cursor_parse_response(&err_frame, "gpt-5").unwrap_err();
        assert_eq!(err.status, 429);
    }

    #[tokio::test]
    async fn cursor_loopback() {
        let payload = len_field(2, &str_field(1, "pong"));
        let mock = Mock::start(vec![
            Route::new(
                "/aiserver.v1.ChatService/StreamUnifiedChatWithTools",
                connect_frame(&payload),
            )
            .content_type("application/connect+proto"),
        ]);
        let outcome = cursor_chat(
            "tok",
            Some("machine1"),
            true,
            "gpt-5",
            &[json!({"role": "user", "content": "ping"})],
            &[],
            None,
            Some(&mock.base),
        )
        .await
        .unwrap();
        assert_eq!(outcome.content, "pong");
        assert!(mock.saw("x-cursor-checksum"));
        assert!(mock.saw("application/connect+proto"));
    }

    #[test]
    fn cursor_agent_frame() {
        let frame = cursor_build_agent_run_frame(
            &[
                json!({"role": "system", "content": "be terse"}),
                json!({"role": "user", "content": "hi"}),
            ],
            "gpt-5",
            &[],
            Some("ultra"),
        )
        .unwrap();
        let text = String::from_utf8_lossy(&frame);
        assert!(text.contains("be terse\n\nhi"));
        assert!(text.contains("max"));
    }

    #[test]
    fn qoder_payload_and_parse() {
        let (key, payload) = qoder_build_payload(
            "qoder/auto",
            &json!({
                "messages": [
                    {"role": "system", "content": "sys"},
                    {"role": "user", "content": "hello"}
                ],
                "max_tokens": 100
            }),
            "user1",
            &json!({"key": "auto", "is_reasoning": true, "max_output_tokens": 8000}),
        )
        .unwrap();
        assert_eq!(key, "auto");
        assert_eq!(payload["system"], "sys");
        assert_eq!(payload["parameters"]["max_tokens"], 100.0);
        assert_eq!(payload["chat_context"]["text"], "hello");

        let sse = "data: {\"statusCodeValue\":200,\"body\":\"{\\\"choices\\\":[{\\\"delta\\\":{\\\"content\\\":\\\"Hi\\\"}}]}\"}\n\ndata: [DONE]\n\n";
        let parsed = qoder_parse_sse(sse).unwrap();
        assert_eq!(parsed.outcome.content, "Hi");
        let billing = "data: {\"statusCodeValue\":200,\"body\":\"{\\\"code\\\":\\\"112\\\"}\"}\n\n";
        assert_eq!(qoder_parse_sse(billing).unwrap_err().status, 403);
    }

    #[tokio::test]
    async fn qoder_loopback_cosy_signed() {
        let sse = "data: {\"statusCodeValue\":200,\"body\":\"{\\\"choices\\\":[{\\\"delta\\\":{\\\"content\\\":\\\"ok\\\"}}]}\"}\n\ndata: [DONE]\n\n";
        let mock = Mock::start(vec![
            Route::new(
                "/algo/api/v2/service/pro/sse/agent_chat_generation",
                sse.as_bytes().to_vec(),
            )
            .content_type("text/event-stream"),
        ]);
        let creds = QoderCredentials {
            user_id: "user1".into(),
            access_token: "jt-test".into(),
            ..Default::default()
        };
        let outcome = qoder_chat(
            &creds,
            "smodel",
            &json!({"messages": [{"role": "user", "content": "hi"}]}),
            None,
            Some(&mock.base),
            0,
            Duration::from_millis(1),
        )
        .await
        .unwrap();
        assert_eq!(outcome.content, "ok");
        assert!(mock.saw("X-Model-Key: smodel") || mock.saw("x-model-key: smodel"));
        assert!(mock.saw("Encode=1"));
    }

    #[test]
    fn devin_acp_fake_binary() {
        // Fake `devin acp`: a compiled native binary speaking ACP
        // JSON-RPC (a #!/bin/sh script cannot spawn on Windows —
        // os error 193; see crate::test_fake_bin).
        let dir =
            std::env::temp_dir().join(format!("devin-fake-{}", crate::entropy::random_uuid()));
        let script = crate::test_fake_bin::fake_devin_acp(&dir, &["Hello ", "world"]);
        let options = DevinOptions {
            bin: Some(script.to_string_lossy().into_owned()),
            timeout: Duration::from_secs(10),
            ..DevinOptions::new()
        };
        let outcome = devin_acp_chat(
            "devin-model",
            &json!([{"role": "user", "content": "hi"}]),
            &options,
        )
        .unwrap();
        assert_eq!(outcome.content, "Hello world");
        assert_eq!(outcome.session_id.as_deref(), Some("s1"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
