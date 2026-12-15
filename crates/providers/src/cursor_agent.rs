//! Cursor AgentService (`agent.v1.AgentService/Run`) bidirectional
//! HTTP/2 client — oracle `open-sse/executors/cursor.js`
//! `executeAgent` / `openAgentHttp2Stream` (the run-frame builder +
//! legacy Connect path live in [`crate::precise_ide`]).
//!
//! Protocol (all frames are Connect frames: 1 flag byte + BE u32
//! length + protobuf payload; flag 0x01 = gzip, 0x02 = trailer):
//!
//! * Client → `AgentClientMessage.run_request` (field 1), built by
//!   [`crate::precise_ide::cursor_build_agent_run_frame`]. The h2
//!   request stream stays OPEN (no END_STREAM) so the client can
//!   answer mid-stream server requests — this is the bidi part a
//!   plain reqwest POST cannot express.
//! * Server → `AgentServerMessage`:
//!   - field 1 `interaction_update`: field 1 text_delta, field 4
//!     thinking_delta (Composer hides the visible answer after
//!     `</think>` there), field 14 turn_ended.
//!   - field 2 exec request: field 10 request_context → ack with
//!     `ExecClientMessage` result field 10 (empty success; echoing
//!     tools here stalls the service); field 11 MCP tool call →
//!     surface as an OpenAI tool_call and end the turn; known IDE
//!     builtin variants (2,3,4,5,7,8,9,16,20,23) → rejected result
//!     so the model continues instead of stalling; anything else →
//!     protocol error event.
//!   - field 4 KV get/set blob → ack (`KvClientMessage`, agent
//!     field 3) echoing id + metadata.
//! * Empty-turn recovery: a 200 turn with zero deltas on a long
//!   session (>= threshold messages) is retried once on a fresh h2
//!   session with a tail-only frame (oracle
//!   `CURSOR_EMPTY_TURN_*` env policy).
//! * Strict-proxy policy: the h2 transport cannot ride a proxy, so
//!   a strict-proxy-intended request fails closed (oracle
//!   `proxyIntentFailed`) instead of leaking a direct connection.
//!
//! Transport: the `http2` crate (already in the workspace lock via
//! wreq) over TCP, TLS via rustls + webpki roots with ALPN `h2`
//! for `https://` endpoints; `http://` endpoints use h2c
//! prior-knowledge (loopback mocks / tests only — the real
//! AgentService is https h2-only).
//!
//! Live limits: no real Cursor credential exists in this
//! environment, so the wire behavior is verified against a local
//! h2 mock implementing the oracle frame shapes, not against
//! `agent.api5.cursor.sh`.

#![forbid(unsafe_code)]

use crate::cursor_protobuf::{
    FieldValue, MessageFields, WireType, WireValue, decode_message, encode_field,
};
use crate::precise_chat::ChatOutcome;
use crate::precise_media::{
    MAX_DECOMPRESSED_FRAME_BYTES, TransportError, TransportResult, read_decompressed_capped,
};
use serde_json::{Value, json};
use std::time::Duration;

pub const CURSOR_AGENT_ENDPOINT: &str = "https://agent.api5.cursor.sh";
pub const CURSOR_AGENT_PATH: &str = "/agent.v1.AgentService/Run";

/// Cap on one raw Connect frame payload buffered by
/// [`AgentTurnMachine`], so its `pending` buffer never exceeds
/// `5 + MAX_AGENT_FRAME_BYTES`. Aligned with
/// [`MAX_DECOMPRESSED_FRAME_BYTES`]: a legitimate frame is a
/// single chat chunk far below 32 MiB, and a gzip frame whose
/// decompressed payload could pass that cap is no larger on the
/// wire in practice. Without this, a header declaring a huge
/// length (up to 4 GiB) made `pending` accumulate without bound
/// while waiting for a payload that may never complete.
const MAX_AGENT_FRAME_BYTES: usize = MAX_DECOMPRESSED_FRAME_BYTES as usize;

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

pub fn connect_frame(payload: &[u8]) -> Vec<u8> {
    crate::precise_ide::connect_frame(payload)
}

// ---------------------------------------------------------------------------
// Client reply frames (exec / KV)
// ---------------------------------------------------------------------------

fn field_bytes(fields: &MessageFields, field: i32) -> Option<Vec<u8>> {
    match fields.get(field).first().map(|e| &e.value) {
        Some(WireValue::Bytes(b)) => Some(b.clone()),
        _ => None,
    }
}
fn field_varint(fields: &MessageFields, field: i32) -> i64 {
    match fields.get(field).first().map(|e| &e.value) {
        Some(WireValue::Varint(v)) => i64::from(*v),
        _ => 0,
    }
}
fn field_string(fields: &MessageFields, field: i32) -> String {
    field_bytes(fields, field)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default()
}
fn has_field(fields: &MessageFields, field: i32) -> bool {
    !fields.get(field).is_empty()
}

/// `AgentClientMessage.exec_client_message`
/// (field 2) wrapping id (1, omitted when 0), exec_id (15) and the
/// result variant field.
pub fn wrap_exec_client_message(
    exec_msg_id: i64,
    exec_id: &str,
    result_field: u32,
    result_payload: &[u8],
) -> Vec<u8> {
    let mut parts = Vec::new();
    if exec_msg_id != 0 {
        parts.push(varint_field(1, exec_msg_id as u64));
    }
    parts.push(str_field(15, exec_id));
    parts.push(len_field(result_field, result_payload));
    connect_frame(&len_field(2, &concat(&parts)))
}

fn exec_ids(exec_request: &MessageFields) -> (i64, String) {
    (
        field_varint(exec_request, 1),
        field_string(exec_request, 15),
    )
}

/// Empty request-context
/// success (result field 10). Tools are NOT echoed — they already
/// went out on the run request and echoing stalls AgentService.
pub fn create_request_context_response(exec_request: &MessageFields) -> Vec<u8> {
    let (id, exec_id) = exec_ids(exec_request);
    let success = len_field(1, &[]);
    let result = len_field(1, &success);
    wrap_exec_client_message(id, &exec_id, 10, &result)
}

/// ExecServerMessage variant → ExecClientMessage result field
/// (oracle `EXEC_RESULT_FIELD`, same numbers).
const EXEC_RESULT_FIELDS: [i32; 10] = [2, 3, 4, 5, 7, 8, 9, 16, 20, 23];

/// `None` for an unknown variant
/// (caller surfaces a protocol error); diagnostics (9) has no
/// rejected variant so an empty success unblocks the stream.
pub fn reject_exec_request(exec_request: &MessageFields) -> Option<Vec<u8>> {
    let (id, exec_id) = exec_ids(exec_request);
    let variant = exec_request
        .iter()
        .map(|(field, _)| field)
        .find(|field| *field != 1 && *field != 15)?;
    if !EXEC_RESULT_FIELDS.contains(&variant) {
        return None;
    }
    if variant == 9 {
        return Some(wrap_exec_client_message(id, &exec_id, 9, &[]));
    }
    let rejected = len_field(
        2,
        &str_field(
            2,
            "Tool not available in this environment. Use the MCP tools provided instead.",
        ),
    );
    Some(wrap_exec_client_message(
        id,
        &exec_id,
        variant as u32,
        &rejected,
    ))
}

/// `AgentClientMessage.kv_client_message`
/// (field 3) with id (1, omitted when 0), result variant field and
/// echoed metadata (4, omitted when empty).
pub fn encode_kv_client_message(
    kv_id: i64,
    result_field: u32,
    result_payload: &[u8],
    metadata: Option<&[u8]>,
) -> Vec<u8> {
    let mut parts = Vec::new();
    if kv_id != 0 {
        parts.push(varint_field(1, kv_id as u64));
    }
    parts.push(len_field(result_field, result_payload));
    if let Some(metadata) = metadata.filter(|m| !m.is_empty()) {
        parts.push(len_field(4, metadata));
    }
    connect_frame(&len_field(3, &concat(&parts)))
}

// ---------------------------------------------------------------------------
// Turn state machine (pure; transport feeds bytes, writes replies)
// ---------------------------------------------------------------------------

/// One surfaced turn event (oracle `onEvent` shapes).
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    Text(String),
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
    Done {
        finish_reason: String,
    },
    Error(String),
}

fn is_composer_model(model: &str) -> bool {
    let model_id = model.rsplit('/').next().unwrap_or(model).to_lowercase();
    model_id == "composer" || model_id.starts_with("composer-")
}

pub fn visible_composer_content(thinking: &str) -> &str {
    match thinking.rfind("</think>") {
        Some(idx) => thinking[idx + "</think>".len()..].trim_start(),
        None => "",
    }
}

/// Incremental AgentService turn decoder. Feed raw h2 DATA bytes
/// (any chunking); get back events to surface and reply frames to
/// write on the same h2 stream before reading further.
#[derive(Debug)]
pub struct AgentTurnMachine {
    composer: bool,
    pending: Vec<u8>,
    finished: bool,
    thinking_acc: String,
    emitted_visible: usize,
    emitted_text: bool,
}

impl AgentTurnMachine {
    pub fn new(model: &str) -> Self {
        Self {
            composer: is_composer_model(model),
            pending: Vec::new(),
            finished: false,
            thinking_acc: String::new(),
            emitted_visible: 0,
            emitted_text: false,
        }
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }
    /// Any text/tool output surfaced (oracle `emittedText` /
    /// `sawContent` for the empty-turn retry policy).
    pub fn saw_content(&self) -> bool {
        self.emitted_text
    }

    fn flush_thinking_fallback(&mut self, events: &mut Vec<AgentEvent>) {
        if self.emitted_text || self.thinking_acc.is_empty() {
            return;
        }
        let fallback = if self.composer {
            visible_composer_content(&self.thinking_acc).to_string()
        } else {
            self.thinking_acc.trim().to_string()
        };
        if !fallback.is_empty() {
            self.emitted_text = true;
            events.push(AgentEvent::Text(fallback));
        }
    }

    fn finish_turn(&mut self, events: &mut Vec<AgentEvent>) {
        self.flush_thinking_fallback(events);
        self.finished = true;
        if self.emitted_text {
            events.push(AgentEvent::Done {
                finish_reason: "stop".to_string(),
            });
        } else {
            events.push(AgentEvent::Error(
                "Cursor AgentService returned an empty turn".to_string(),
            ));
        }
    }

    /// Stream EOF (oracle: `if (!finished) finishTurn()`).
    pub fn finish_eof(&mut self) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        if !self.finished {
            self.finish_turn(&mut events);
        }
        events
    }

    /// Feed one chunk of response DATA. Returns (events, replies).
    ///
    /// Bytes are consumed frame by frame instead of appending the
    /// whole chunk to `pending`, so `pending` only ever holds one
    /// incomplete frame (at most `5 + MAX_AGENT_FRAME_BYTES`)
    /// even when a chunk carries many complete frames. A header
    /// declaring a payload over the cap fails the turn as soon as
    /// the header is complete — before any of that payload is
    /// buffered — with the same terminal error event a
    /// decompression failure produces; the rest of the chunk and
    /// any later feeds are dropped.
    pub fn feed(&mut self, chunk: &[u8]) -> (Vec<AgentEvent>, Vec<Vec<u8>>) {
        let mut events = Vec::new();
        let mut replies = Vec::new();
        if self.finished {
            // Trailing bytes after the turn ended (or failed) were
            // previously parsed and ignored; dropping them is the
            // same observable behavior without buffering them.
            return (events, replies);
        }
        let mut offset = 0usize;
        loop {
            if self.pending.len() >= 5 {
                let flags = self.pending[0];
                let len = u32::from_be_bytes([
                    self.pending[1],
                    self.pending[2],
                    self.pending[3],
                    self.pending[4],
                ]) as usize;
                if len > MAX_AGENT_FRAME_BYTES {
                    self.pending.clear();
                    self.finished = true;
                    events.push(AgentEvent::Error(format!(
                        "Cursor AgentService frame length {len} exceeds {MAX_AGENT_FRAME_BYTES} bytes"
                    )));
                    break;
                }
                if self.pending.len() == 5 + len {
                    let raw: Vec<u8> = self.pending.drain(..).skip(5).collect();
                    self.handle_frame(flags, raw, &mut events, &mut replies);
                    if self.finished {
                        break;
                    }
                    continue;
                }
            }
            if offset >= chunk.len() {
                break;
            }
            // Append only up to the end of the current frame
            // (header first, then the declared payload).
            let want = if self.pending.len() < 5 {
                5 - self.pending.len()
            } else {
                let len = u32::from_be_bytes([
                    self.pending[1],
                    self.pending[2],
                    self.pending[3],
                    self.pending[4],
                ]) as usize;
                5 + len - self.pending.len()
            };
            let take = want.min(chunk.len() - offset);
            self.pending
                .extend_from_slice(&chunk[offset..offset + take]);
            offset += take;
        }
        (events, replies)
    }

    fn handle_frame(
        &mut self,
        flags: u8,
        raw: Vec<u8>,
        events: &mut Vec<AgentEvent>,
        replies: &mut Vec<Vec<u8>>,
    ) {
        // Oracle decodeAgentFrames: gunzip flag 0x01, skip trailer 0x02.
        if flags & 0x02 != 0 {
            return;
        }
        let payload = if flags & 0x01 != 0 {
            match gunzip(&raw) {
                Ok(payload) => payload,
                // Oracle gunzipSync would throw and fail the turn;
                // surface that instead of decoding garbage.
                Err(error) => {
                    self.finished = true;
                    events.push(AgentEvent::Error(format!(
                        "Cursor AgentService frame decompression failed: {error}"
                    )));
                    return;
                }
            }
        } else {
            raw
        };
        self.handle_server_message(&payload, events, replies);
    }

    fn handle_server_message(
        &mut self,
        payload: &[u8],
        events: &mut Vec<AgentEvent>,
        replies: &mut Vec<Vec<u8>>,
    ) {
        let server_message = decode_message(payload);

        // interaction_update (field 1)
        if let Some(update_bytes) = field_bytes(&server_message, 1) {
            let update = decode_message(&update_bytes);
            if let Some(text_bytes) = field_bytes(&update, 1) {
                let delta = field_string(&decode_message(&text_bytes), 1);
                if !delta.is_empty() {
                    self.emitted_text = true;
                    events.push(AgentEvent::Text(delta));
                }
            }
            if let Some(thinking_bytes) = field_bytes(&update, 4) {
                let delta = field_string(&decode_message(&thinking_bytes), 1);
                if !delta.is_empty() {
                    self.thinking_acc.push_str(&delta);
                    if self.composer {
                        let visible = visible_composer_content(&self.thinking_acc).to_string();
                        if visible.len() > self.emitted_visible {
                            let delta = visible[self.emitted_visible..].to_string();
                            self.emitted_visible = visible.len();
                            self.emitted_text = true;
                            events.push(AgentEvent::Text(delta));
                        }
                    }
                }
            }
            // turn_ended (field 14)
            if has_field(&update, 14) {
                self.finish_turn(events);
                return;
            }
        }

        // KvServerMessage (field 4): ack get/set so the stream proceeds.
        if let Some(kv_bytes) = field_bytes(&server_message, 4) {
            let kv = decode_message(&kv_bytes);
            let kv_id = field_varint(&kv, 1);
            let metadata = field_bytes(&kv, 4);
            if has_field(&kv, 2) {
                // get_blob_result: success (field 1) with empty blob.
                let payload = len_field(1, &[]);
                replies.push(encode_kv_client_message(
                    kv_id,
                    2,
                    &payload,
                    metadata.as_deref(),
                ));
            } else if has_field(&kv, 3) {
                replies.push(encode_kv_client_message(kv_id, 3, &[], metadata.as_deref()));
            }
        }

        // ExecServerMessage (field 2)
        if let Some(exec_bytes) = field_bytes(&server_message, 2) {
            let exec_request = decode_message(&exec_bytes);
            if has_field(&exec_request, 10) {
                replies.push(create_request_context_response(&exec_request));
            } else if has_field(&exec_request, 11) {
                let mcp_bytes = field_bytes(&exec_request, 11).unwrap_or_default();
                let marker = json!({
                    "$bytes": mcp_bytes.iter().map(|b| Value::from(*b)).collect::<Vec<_>>()
                });
                let mcp =
                    crate::cursor_protobuf::decode_mcp_args(&marker).unwrap_or_else(|_| json!({}));
                let name = mcp
                    .get("toolName")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| mcp.get("name").and_then(Value::as_str))
                    .unwrap_or("")
                    .to_string();
                if !name.is_empty() {
                    let id = mcp
                        .get("toolCallId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("call_{}", crate::entropy::random_uuid()));
                    let arguments = mcp
                        .get("args")
                        .cloned()
                        .unwrap_or_else(|| json!({}))
                        .to_string();
                    self.emitted_text = true;
                    self.finished = true;
                    events.push(AgentEvent::ToolCall {
                        id,
                        name,
                        arguments,
                    });
                    events.push(AgentEvent::Done {
                        finish_reason: "tool_calls".to_string(),
                    });
                } else {
                    self.finished = true;
                    events.push(AgentEvent::Error(
                        "Cursor AgentService requested an unsupported IDE tool".to_string(),
                    ));
                }
            } else if let Some(rejection) = reject_exec_request(&exec_request) {
                replies.push(rejection);
            } else {
                self.finished = true;
                events.push(AgentEvent::Error(
                    "Cursor AgentService requested an unsupported IDE tool".to_string(),
                ));
            }
        }
    }
}

fn gunzip(raw: &[u8]) -> std::io::Result<Vec<u8>> {
    // Capped: an over-cap frame surfaces as the turn error the
    // caller already emits for decompression failures.
    read_decompressed_capped(
        flate2::read::GzDecoder::new(raw),
        MAX_DECOMPRESSED_FRAME_BYTES,
    )
}

/// Fold turn events into the shared buffered [`ChatOutcome`]
/// (oracle non-stream aggregation; an error event becomes a 400
/// like oracle `executeAgent` stream=false, except the caller may
/// intercept the empty-turn error for the retry policy first).
pub fn outcome_from_events(events: &[AgentEvent]) -> TransportResult<ChatOutcome> {
    let mut outcome = ChatOutcome {
        finish_reason: "stop".to_string(),
        ..Default::default()
    };
    for event in events {
        match event {
            AgentEvent::Text(text) => {
                outcome.deltas.push(text.clone());
                outcome.content.push_str(text);
            }
            AgentEvent::ToolCall {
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
            }
            AgentEvent::Done { finish_reason } => {
                outcome.finish_reason = finish_reason.clone();
            }
            AgentEvent::Error(message) => {
                return Err(TransportError::new(400, message.clone()));
            }
        }
    }
    Ok(outcome)
}

// ---------------------------------------------------------------------------
// Empty-turn retry policy (oracle env knobs)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmptyTurnPolicy {
    pub max_retries: u32,
    pub threshold: usize,
    pub delay: Duration,
}

impl Default for EmptyTurnPolicy {
    fn default() -> Self {
        Self {
            max_retries: 1,
            threshold: 80,
            delay: Duration::from_millis(400),
        }
    }
}

impl EmptyTurnPolicy {
    pub fn from_env() -> Self {
        let mut policy = Self::default();
        if let Ok(raw) = std::env::var("CURSOR_EMPTY_TURN_MAX_RETRIES")
            && let Ok(value) = raw.parse::<f64>()
            && value.is_finite()
            && value >= 0.0
        {
            policy.max_retries = value.floor() as u32;
        }
        if let Ok(raw) = std::env::var("CURSOR_TAIL_ONLY_THRESHOLD")
            && let Ok(value) = raw.parse::<f64>()
            && value.is_finite()
            && value > 0.0
        {
            policy.threshold = value.floor() as usize;
        }
        if let Ok(raw) = std::env::var("CURSOR_EMPTY_TURN_RETRY_DELAY_MS")
            && let Ok(value) = raw.parse::<f64>()
            && value.is_finite()
            && value >= 0.0
        {
            policy.delay = Duration::from_millis(value.floor() as u64);
        }
        policy
    }

    pub fn should_retry(&self, message_count: usize) -> bool {
        message_count >= self.threshold
    }
}

// ---------------------------------------------------------------------------
// HTTP/2 bidi transport
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CursorAgentOptions {
    /// Endpoint origin override (`https://…` or loopback
    /// `http://127.0.0.1:port` for mocks). Default
    /// [`CURSOR_AGENT_ENDPOINT`].
    pub endpoint_override: Option<String>,
    /// A strict proxy is intended for this request; the h2
    /// transport cannot honor it, so fail closed (oracle).
    pub strict_proxy_intended: bool,
    /// Whole-turn deadline. Oracle relies on the caller's abort
    /// signal only; this bound keeps a wedged stream from hanging
    /// the rotation driver forever (documented divergence).
    pub timeout: Duration,
    pub empty_turn: EmptyTurnPolicy,
    /// Resolved model for the `default`/`auto` picker alias
    /// (oracle resolves from the live catalog; the server supplies
    /// the selection when it has one).
    pub auto_model: Option<String>,
}

impl Default for CursorAgentOptions {
    fn default() -> Self {
        Self {
            endpoint_override: None,
            strict_proxy_intended: false,
            timeout: Duration::from_secs(600),
            empty_turn: EmptyTurnPolicy::from_env(),
            auto_model: None,
        }
    }
}

struct Endpoint {
    scheme: String,
    host: String,
    port: u16,
    authority: String,
}

fn parse_endpoint(raw: &str) -> TransportResult<Endpoint> {
    let url = url::Url::parse(raw.trim_end_matches('/'))
        .map_err(|e| upstream(format!("Cursor AgentService endpoint invalid: {e}")))?;
    let scheme = url.scheme().to_string();
    if scheme != "https" && scheme != "http" {
        return Err(upstream(format!(
            "Cursor AgentService endpoint scheme must be https (got {scheme})"
        )));
    }
    let host = url
        .host_str()
        .ok_or_else(|| upstream("Cursor AgentService endpoint has no host"))?
        .to_string();
    let port = url
        .port()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    let authority = if url.port().is_some() {
        format!("{host}:{port}")
    } else {
        host.clone()
    };
    Ok(Endpoint {
        scheme,
        host,
        port,
        authority,
    })
}

/// One AgentService attempt on a fresh h2 session. Returns the
/// collected events; transport failures are `Err`, protocol
/// failures arrive as [`AgentEvent::Error`] (oracle distinction:
/// the empty-turn retry keys off the error event).
#[allow(clippy::too_many_arguments)]
// rustls 0.23.49 deprecates the ring provider (no post-quantum groups);
// ring is the only provider this crate enables, and Cursor's endpoint
// does not require PQ key exchange.
#[allow(deprecated)]
async fn run_agent_attempt(
    endpoint: &Endpoint,
    headers: &[(String, String)],
    frame_messages: &[Value],
    run_model: &str,
    tools: &[Value],
    reasoning_effort: Option<&str>,
    timeout: Duration,
) -> TransportResult<Vec<AgentEvent>> {
    let run_frame = crate::precise_ide::cursor_build_agent_run_frame(
        frame_messages,
        run_model,
        tools,
        reasoning_effort,
    )?;
    let attempt = async {
        // --- connect (TLS+ALPN h2 for https, h2c prior-knowledge for http)
        let tcp = tokio::net::TcpStream::connect((endpoint.host.as_str(), endpoint.port))
            .await
            .map_err(|e| {
                upstream(format!(
                    "Cursor AgentService request failed: connect {}:{}: {e}",
                    endpoint.host, endpoint.port
                ))
            })?;
        let _ = tcp.set_nodelay(true);
        if endpoint.scheme == "https" {
            let mut roots = rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let mut config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .map_err(|e| upstream(format!("Cursor AgentService TLS config: {e}")))?
            .with_root_certificates(roots)
            .with_no_client_auth();
            config.alpn_protocols = vec![b"h2".to_vec()];
            let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
            let server_name = rustls_pki_types::ServerName::try_from(endpoint.host.clone())
                .map_err(|e| upstream(format!("Cursor AgentService TLS name invalid: {e}")))?;
            let tls = connector
                .connect(server_name, tcp)
                .await
                .map_err(|e| upstream(format!("Cursor AgentService request failed: TLS: {e}")))?;
            if tls.get_ref().1.alpn_protocol() != Some(b"h2".as_slice()) {
                return Err(upstream(
                    "Cursor AgentService request failed: server did not negotiate h2 via ALPN",
                ));
            }
            run_h2_session(tls, endpoint, headers, run_frame, run_model).await
        } else {
            run_h2_session(tcp, endpoint, headers, run_frame, run_model).await
        }
    };
    match tokio::time::timeout(timeout, attempt).await {
        Ok(result) => result,
        Err(_) => Err(TransportError::new(
            504,
            "Cursor AgentService turn timed out",
        )),
    }
}

async fn run_h2_session<T>(
    io: T,
    endpoint: &Endpoint,
    headers: &[(String, String)],
    run_frame: Vec<u8>,
    run_model: &str,
) -> TransportResult<Vec<AgentEvent>>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (send_request, connection) = http2::client::handshake(io).await.map_err(|e| {
        upstream(format!(
            "Cursor AgentService request failed: h2 handshake: {e}"
        ))
    })?;
    // The connection driver must be polled for the stream to move.
    let driver = tokio::spawn(async move {
        let _ = connection.await;
    });
    // Without ready() the stream stays pending-open and the
    // request never reaches the wire.
    let mut send_request = send_request
        .ready()
        .await
        .map_err(|e| upstream(format!("Cursor AgentService request failed: {e}")))?;

    let mut request = http::Request::builder()
        .method(http::Method::POST)
        .uri(format!(
            "{}://{}{}",
            endpoint.scheme, endpoint.authority, CURSOR_AGENT_PATH
        ));
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let request = request
        .body(())
        .map_err(|e| upstream(format!("Cursor AgentService request build failed: {e}")))?;

    // end_of_stream=false: the request side stays open for exec/KV replies.
    let (response_future, mut send_stream) = send_request
        .send_request(request, false)
        .map_err(|e| upstream(format!("Cursor AgentService request failed: {e}")))?;
    send_stream
        .send_data(bytes::Bytes::from(run_frame), false)
        .map_err(|e| upstream(format!("Cursor AgentService request failed: {e}")))?;

    let response = response_future
        .await
        .map_err(|e| upstream(format!("Cursor AgentService request failed: {e}")))?;
    let status = response.status().as_u16();
    let mut recv_stream = response.into_body();
    if status != 200 {
        let mut error_text = String::new();
        while let Some(chunk) = recv_stream.data().await {
            match chunk {
                Ok(data) => {
                    let len = data.len();
                    // Bound the error body like every other upstream
                    // read: keep at most one frame's worth of text.
                    let room = MAX_AGENT_FRAME_BYTES.saturating_sub(error_text.len());
                    if room > 0 {
                        let keep = room.min(len);
                        error_text.push_str(&String::from_utf8_lossy(&data[..keep]));
                    }
                    let _ = recv_stream.flow_control().release_capacity(len);
                    if error_text.len() >= MAX_AGENT_FRAME_BYTES {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = send_stream.send_data(bytes::Bytes::new(), true);
        driver.abort();
        // Oracle returns the upstream status with this message shape.
        return Err(TransportError::new(
            status,
            format!(
                "Cursor AgentService {status}: {}",
                if error_text.is_empty() {
                    "request failed".to_string()
                } else {
                    error_text
                }
            ),
        ));
    }

    let mut machine = AgentTurnMachine::new(run_model);
    let mut events = Vec::new();
    while !machine.is_finished() {
        match recv_stream.data().await {
            Some(Ok(data)) => {
                let len = data.len();
                let (new_events, replies) = machine.feed(&data);
                events.extend(new_events);
                for reply in replies {
                    send_stream
                        .send_data(bytes::Bytes::from(reply), false)
                        .map_err(|e| {
                            upstream(format!("Cursor AgentService reply write failed: {e}"))
                        })?;
                }
                let _ = recv_stream.flow_control().release_capacity(len);
            }
            Some(Err(error)) => {
                driver.abort();
                return Err(upstream(format!(
                    "Cursor AgentService stream failed: {error}"
                )));
            }
            None => break,
        }
    }
    events.extend(machine.finish_eof());
    // Oracle session.end() + close() in consume's finally.
    let _ = send_stream.send_data(bytes::Bytes::new(), true);
    driver.abort();
    Ok(events)
}

/// Oracle `executeAgent` (buffered): strict-proxy guard, auto-model
/// alias, bidi turn, empty-turn tail-only retry.
#[allow(clippy::too_many_arguments)]
pub async fn cursor_agent_chat(
    access_token: &str,
    machine_id: Option<&str>,
    ghost_mode: bool,
    model: &str,
    messages: &[Value],
    tools: &[Value],
    reasoning_effort: Option<&str>,
    options: &CursorAgentOptions,
) -> TransportResult<ChatOutcome> {
    if options.strict_proxy_intended {
        return Err(TransportError::new(
            502,
            "Cursor AgentService requires a strict proxy that this HTTP/2 transport cannot honor; refusing to open a direct connection",
        ));
    }
    let machine_id = machine_id
        .filter(|m| !m.is_empty())
        .ok_or_else(|| TransportError::new(400, "Machine ID is required for Cursor API"))?;
    let headers =
        crate::precise_ide::cursor_build_headers(access_token, Some(machine_id), ghost_mode)?;
    let endpoint = parse_endpoint(
        options
            .endpoint_override
            .as_deref()
            .unwrap_or(CURSOR_AGENT_ENDPOINT),
    )?;
    let run_model = if (model == "default" || model == "auto")
        && let Some(auto) = options.auto_model.as_deref().filter(|m| !m.is_empty())
    {
        auto.to_string()
    } else {
        model.to_string()
    };

    let mut working: Vec<Value> = messages.to_vec();
    let mut attempt = 0u32;
    loop {
        let events = run_agent_attempt(
            &endpoint,
            &headers,
            &working,
            &run_model,
            tools,
            reasoning_effort,
            options.timeout,
        )
        .await?;
        let saw_content = events
            .iter()
            .any(|e| matches!(e, AgentEvent::Text(_) | AgentEvent::ToolCall { .. }));
        let turn_error = events.iter().find_map(|e| match e {
            AgentEvent::Error(message) => Some(message.clone()),
            _ => None,
        });
        // Oracle runWithRetry: withhold the empty-turn error while a
        // tail-only retry is still available, and never retry once
        // real output reached the client.
        if turn_error.is_some()
            && !saw_content
            && options.empty_turn.should_retry(messages.len())
            && attempt < options.empty_turn.max_retries
        {
            attempt += 1;
            let tail = crate::executors_cursor::tail_only_cursor_messages(&Value::Array(
                messages.to_vec(),
            ));
            working = tail.as_array().cloned().unwrap_or_default();
            if !options.empty_turn.delay.is_zero() {
                tokio::time::sleep(options.empty_turn.delay).await;
            }
            continue;
        }
        return outcome_from_events(&events);
    }
}

/// Dispatch parity with oracle `CursorExecutor.execute`:
/// agent-capable requests (all-text content) go to AgentService,
/// everything else to the legacy Connect path
/// ([`crate::precise_ide::cursor_chat`]). `legacy_base_override`
/// is the legacy endpoint seam (loopback mocks); the agent
/// endpoint seam lives in [`CursorAgentOptions`].
#[allow(clippy::too_many_arguments)]
pub async fn cursor_chat_dispatch(
    access_token: &str,
    machine_id: Option<&str>,
    ghost_mode: bool,
    model: &str,
    body: &Value,
    legacy_base_override: Option<&str>,
    agent_options: &CursorAgentOptions,
) -> TransportResult<ChatOutcome> {
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let tools = body
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let reasoning = body
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .or_else(|| {
            body.get("reasoning")
                .and_then(|r| r.get("effort"))
                .and_then(Value::as_str)
        });
    if crate::executors_cursor::is_agent_capable_request(body) {
        cursor_agent_chat(
            access_token,
            machine_id,
            ghost_mode,
            model,
            &messages,
            &tools,
            reasoning,
            agent_options,
        )
        .await
    } else {
        crate::precise_ide::cursor_chat(
            access_token,
            machine_id,
            ghost_mode,
            model,
            &messages,
            &tools,
            reasoning,
            legacy_base_override,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server_frame(payload: Vec<u8>) -> Vec<u8> {
        connect_frame(&payload)
    }
    fn text_delta(text: &str) -> Vec<u8> {
        // AgentServerMessage{1: InteractionUpdate{1: TextDelta{1: text}}}
        server_frame(len_field(1, &len_field(1, &str_field(1, text))))
    }
    fn thinking_delta(text: &str) -> Vec<u8> {
        server_frame(len_field(1, &len_field(4, &str_field(1, text))))
    }
    fn turn_ended() -> Vec<u8> {
        server_frame(len_field(1, &len_field(14, &[])))
    }
    fn exec_frame(exec: Vec<u8>) -> Vec<u8> {
        server_frame(len_field(2, &exec))
    }

    #[test]
    fn machine_text_and_turn_ended() {
        let mut machine = AgentTurnMachine::new("gpt-5");
        let (events, replies) = machine.feed(&text_delta("Hel"));
        assert_eq!(events, vec![AgentEvent::Text("Hel".into())]);
        assert!(replies.is_empty());
        // Split frame across chunks.
        let frame = text_delta("lo");
        let (events, _) = machine.feed(&frame[..3]);
        assert!(events.is_empty());
        let (events, _) = machine.feed(&frame[3..]);
        assert_eq!(events, vec![AgentEvent::Text("lo".into())]);
        let (events, _) = machine.feed(&turn_ended());
        assert_eq!(
            events,
            vec![AgentEvent::Done {
                finish_reason: "stop".into()
            }]
        );
        assert!(machine.finish_eof().is_empty());
    }

    #[test]
    fn machine_empty_turn_is_error_not_stop() {
        let mut machine = AgentTurnMachine::new("gpt-5");
        let (events, _) = machine.feed(&turn_ended());
        assert_eq!(
            events,
            vec![AgentEvent::Error(
                "Cursor AgentService returned an empty turn".into()
            )]
        );
        let mut machine = AgentTurnMachine::new("gpt-5");
        assert_eq!(
            machine.finish_eof(),
            vec![AgentEvent::Error(
                "Cursor AgentService returned an empty turn".into()
            )]
        );
    }

    #[test]
    fn machine_request_context_ack_shape() {
        // ExecServerMessage{id=7, request_context(10), exec_id(15)="e1"}
        let exec = concat(&[varint_field(1, 7), len_field(10, &[]), str_field(15, "e1")]);
        let mut machine = AgentTurnMachine::new("gpt-5");
        let (events, replies) = machine.feed(&exec_frame(exec));
        assert!(events.is_empty());
        assert_eq!(replies.len(), 1);
        // Decode reply: AgentClientMessage{2: ExecClientMessage{1:7, 15:"e1", 10:{1:{1:{}}}}}
        let frames = crate::precise_ide::cursor_parse_frames(&replies[0]);
        let client = decode_message(&frames[0].payload);
        let exec_client = decode_message(&field_bytes(&client, 2).unwrap());
        assert_eq!(field_varint(&exec_client, 1), 7);
        assert_eq!(field_string(&exec_client, 15), "e1");
        let result = decode_message(&field_bytes(&exec_client, 10).unwrap());
        let success = decode_message(&field_bytes(&result, 1).unwrap());
        assert_eq!(field_bytes(&success, 1), Some(Vec::new()));
        assert!(!machine.is_finished());
    }

    #[test]
    fn machine_rejects_ide_exec_and_continues() {
        // shell exec variant 2
        let exec = concat(&[
            varint_field(1, 3),
            len_field(2, &str_field(1, "ls")),
            str_field(15, "e2"),
        ]);
        let mut machine = AgentTurnMachine::new("gpt-5");
        let mut chunk = exec_frame(exec);
        chunk.extend(text_delta("after"));
        chunk.extend(turn_ended());
        let (events, replies) = machine.feed(&chunk);
        assert_eq!(replies.len(), 1);
        let frames = crate::precise_ide::cursor_parse_frames(&replies[0]);
        let client = decode_message(&frames[0].payload);
        let exec_client = decode_message(&field_bytes(&client, 2).unwrap());
        let rejected = decode_message(&field_bytes(&exec_client, 2).unwrap());
        let inner = decode_message(&field_bytes(&rejected, 2).unwrap());
        assert!(field_string(&inner, 2).contains("Tool not available"));
        assert_eq!(
            events,
            vec![
                AgentEvent::Text("after".into()),
                AgentEvent::Done {
                    finish_reason: "stop".into()
                }
            ]
        );
    }

    #[test]
    fn machine_diagnostics_exec_empty_success() {
        let exec = concat(&[varint_field(1, 1), len_field(9, &[])]);
        let mut machine = AgentTurnMachine::new("gpt-5");
        let (_, replies) = machine.feed(&exec_frame(exec));
        let frames = crate::precise_ide::cursor_parse_frames(&replies[0]);
        let client = decode_message(&frames[0].payload);
        let exec_client = decode_message(&field_bytes(&client, 2).unwrap());
        assert_eq!(field_bytes(&exec_client, 9), Some(Vec::new()));
    }

    #[test]
    fn machine_unknown_exec_is_protocol_error() {
        let exec = concat(&[varint_field(1, 1), len_field(99, &[])]);
        let mut machine = AgentTurnMachine::new("gpt-5");
        let (events, replies) = machine.feed(&exec_frame(exec));
        assert!(replies.is_empty());
        assert_eq!(
            events,
            vec![AgentEvent::Error(
                "Cursor AgentService requested an unsupported IDE tool".into()
            )]
        );
    }

    #[test]
    fn machine_kv_get_set_acks() {
        // KvServerMessage{id=5, get(2), metadata(4)="m"}
        let kv_get = server_frame(len_field(
            4,
            &concat(&[varint_field(1, 5), len_field(2, &[]), str_field(4, "m")]),
        ));
        let kv_set = server_frame(len_field(
            4,
            &concat(&[varint_field(1, 6), len_field(3, &str_field(1, "blob"))]),
        ));
        let mut machine = AgentTurnMachine::new("gpt-5");
        let (_, replies) = machine.feed(&kv_get);
        let frames = crate::precise_ide::cursor_parse_frames(&replies[0]);
        let client = decode_message(&frames[0].payload);
        let kv_client = decode_message(&field_bytes(&client, 3).unwrap());
        assert_eq!(field_varint(&kv_client, 1), 5);
        assert_eq!(field_string(&kv_client, 4), "m");
        let get_result = decode_message(&field_bytes(&kv_client, 2).unwrap());
        assert_eq!(field_bytes(&get_result, 1), Some(Vec::new()));
        let (_, replies) = machine.feed(&kv_set);
        let frames = crate::precise_ide::cursor_parse_frames(&replies[0]);
        let client = decode_message(&frames[0].payload);
        let kv_client = decode_message(&field_bytes(&client, 3).unwrap());
        assert_eq!(field_varint(&kv_client, 1), 6);
        assert_eq!(field_bytes(&kv_client, 3), Some(Vec::new()));
    }

    #[test]
    fn machine_composer_thinking_visible_and_fallback() {
        let mut machine = AgentTurnMachine::new("composer-1");
        let (events, _) = machine.feed(&thinking_delta("<think>plan</think>Ans"));
        assert_eq!(events, vec![AgentEvent::Text("Ans".into())]);
        let (events, _) = machine.feed(&thinking_delta("wer"));
        assert_eq!(events, vec![AgentEvent::Text("wer".into())]);
        // Non-composer: thinking flushed as fallback at turn end.
        let mut machine = AgentTurnMachine::new("grok-4");
        let (events, _) = machine.feed(&thinking_delta("  visible answer "));
        assert!(events.is_empty());
        let (events, _) = machine.feed(&turn_ended());
        assert_eq!(
            events,
            vec![
                AgentEvent::Text("visible answer".into()),
                AgentEvent::Done {
                    finish_reason: "stop".into()
                }
            ]
        );
    }

    #[test]
    fn machine_gzip_and_trailer_frames() {
        use std::io::Write as _;
        let payload = len_field(1, &len_field(1, &str_field(1, "gz")));
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&payload).unwrap();
        let gz = encoder.finish().unwrap();
        let mut frame = vec![0x01u8];
        frame.extend((gz.len() as u32).to_be_bytes());
        frame.extend(gz);
        // Trailer frame must be skipped.
        let mut trailer = vec![0x02u8];
        trailer.extend(2u32.to_be_bytes());
        trailer.extend(b"{}");
        frame.extend(trailer);
        frame.extend(turn_ended());
        let mut machine = AgentTurnMachine::new("gpt-5");
        let (events, _) = machine.feed(&frame);
        assert_eq!(
            events,
            vec![
                AgentEvent::Text("gz".into()),
                AgentEvent::Done {
                    finish_reason: "stop".into()
                }
            ]
        );
    }

    #[test]
    fn machine_oversize_declared_frame_fails_before_buffering_payload() {
        // Header alone (no payload bytes sent) declaring one byte
        // over the cap: the turn fails immediately instead of
        // accumulating `pending` toward the declared length, and
        // text already surfaced in the same chunk is kept.
        let mut chunk = text_delta("hi");
        chunk.push(0x00);
        chunk.extend(((MAX_AGENT_FRAME_BYTES + 1) as u32).to_be_bytes());
        let mut machine = AgentTurnMachine::new("gpt-5");
        let (events, replies) = machine.feed(&chunk);
        assert!(replies.is_empty());
        assert_eq!(events.len(), 2);
        assert_eq!(events[0], AgentEvent::Text("hi".into()));
        assert!(
            matches!(&events[1], AgentEvent::Error(message) if message.contains("exceeds")),
            "{events:?}"
        );
        assert!(machine.is_finished());
        assert!(machine.pending.is_empty());
        // Later bytes are dropped, never buffered.
        let (events, replies) = machine.feed(&vec![0u8; 1024 * 1024]);
        assert!(events.is_empty() && replies.is_empty());
        assert!(machine.pending.is_empty());
        assert!(machine.finish_eof().is_empty());
    }

    #[test]
    fn machine_frame_at_cap_is_buffered_not_rejected() {
        // Declared length exactly at the cap is accepted: a
        // partial payload buffers in `pending` (bounded by
        // 5 + cap) with no error and no finish.
        let mut chunk = vec![0x00u8];
        chunk.extend((MAX_AGENT_FRAME_BYTES as u32).to_be_bytes());
        chunk.extend(vec![0u8; 1024]);
        let mut machine = AgentTurnMachine::new("gpt-5");
        let (events, replies) = machine.feed(&chunk);
        assert!(events.is_empty() && replies.is_empty());
        assert!(!machine.is_finished());
        assert_eq!(machine.pending.len(), 5 + 1024);
    }

    // --- local h2 mock server ---------------------------------------------
    //
    // Scripted AgentService: reads the run frame, sends
    // request_context + KV get, REQUIRES the client's mid-stream
    // replies on the same stream before sending text + turn_ended.
    // A non-bidi client (END_STREAM after the run frame, or no
    // replies) fails this mock by construction.

    struct MockScript {
        /// Frames to send before waiting for client replies.
        before: Vec<Vec<u8>>,
        /// Number of client reply frames to await (after run frame).
        expect_replies: usize,
        /// Frames to send after replies arrive.
        after: Vec<Vec<u8>>,
        status: u16,
    }

    async fn spawn_mock(
        scripts: Vec<MockScript>,
    ) -> (String, tokio::task::JoinHandle<Vec<Vec<u8>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let mut received: Vec<Vec<u8>> = Vec::new();
            for script in scripts {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut connection = http2::server::handshake(tcp).await.unwrap();
                // The server Connection must be polled continuously
                // (accept loop) or queued DATA frames never flush.
                let (stream_tx, mut stream_rx) = tokio::sync::mpsc::channel(4);
                let driver = tokio::spawn(async move {
                    while let Some(Ok(stream)) = connection.accept().await {
                        if stream_tx.send(stream).await.is_err() {
                            break;
                        }
                    }
                });
                let (request, mut respond) = stream_rx.recv().await.unwrap();
                assert_eq!(request.uri().path(), CURSOR_AGENT_PATH);
                assert_eq!(request.method(), http::Method::POST);
                let mut recv = request.into_body();
                // Run frame must arrive WITHOUT end-of-stream.
                let first = recv.data().await.unwrap().unwrap();
                let len = first.len();
                received.push(first.to_vec());
                let _ = recv.flow_control().release_capacity(len);
                let response = http::Response::builder()
                    .status(script.status)
                    .header("content-type", "application/connect+proto")
                    .body(())
                    .unwrap();
                let mut send = respond.send_response(response, false).unwrap();
                if script.status != 200 {
                    send.send_data(bytes::Bytes::from_static(b"mock denied"), true)
                        .unwrap();
                    // Drain until client half-closes.
                    while let Some(Ok(data)) = recv.data().await {
                        let len = data.len();
                        let _ = recv.flow_control().release_capacity(len);
                    }
                    driver.abort();
                    continue;
                }
                for frame in &script.before {
                    send.send_data(bytes::Bytes::from(frame.clone()), false)
                        .unwrap();
                }
                // Await the bidi replies (exec/KV acks).
                let mut got = 0usize;
                let mut buf: Vec<u8> = Vec::new();
                while got < script.expect_replies {
                    let data = tokio::time::timeout(Duration::from_secs(10), recv.data())
                        .await
                        .expect("client reply timeout — not bidi?")
                        .expect("stream ended before replies")
                        .unwrap();
                    let len = data.len();
                    buf.extend_from_slice(&data);
                    let _ = recv.flow_control().release_capacity(len);
                    // Count complete Connect frames in buf.
                    let mut offset = 0usize;
                    let mut frames = Vec::new();
                    while offset + 5 <= buf.len() {
                        let flen = u32::from_be_bytes([
                            buf[offset + 1],
                            buf[offset + 2],
                            buf[offset + 3],
                            buf[offset + 4],
                        ]) as usize;
                        if offset + 5 + flen > buf.len() {
                            break;
                        }
                        frames.push(buf[offset..offset + 5 + flen].to_vec());
                        offset += 5 + flen;
                    }
                    if !frames.is_empty() {
                        got += frames.len();
                        received.extend(frames);
                        buf.drain(..offset);
                    }
                }
                for frame in &script.after {
                    send.send_data(bytes::Bytes::from(frame.clone()), false)
                        .unwrap();
                }
                send.send_data(bytes::Bytes::new(), true).unwrap();
                // Keep polling the connection until the client closes.
                while let Some(Ok(data)) = recv.data().await {
                    let len = data.len();
                    let _ = recv.flow_control().release_capacity(len);
                }
                driver.abort();
            }
            received
        });
        (format!("http://{addr}"), handle)
    }

    fn agent_options(endpoint: String) -> CursorAgentOptions {
        CursorAgentOptions {
            endpoint_override: Some(endpoint),
            strict_proxy_intended: false,
            timeout: Duration::from_secs(15),
            empty_turn: EmptyTurnPolicy {
                max_retries: 1,
                threshold: 80,
                delay: Duration::ZERO,
            },
            auto_model: None,
        }
    }

    #[tokio::test]
    async fn h2_bidi_exec_kv_replies_then_text() {
        let exec_ctx = exec_frame(concat(&[
            varint_field(1, 7),
            len_field(10, &[]),
            str_field(15, "e1"),
        ]));
        let kv_get = server_frame(len_field(
            4,
            &concat(&[varint_field(1, 5), len_field(2, &[]), str_field(4, "m")]),
        ));
        let (endpoint, mock) = spawn_mock(vec![MockScript {
            before: vec![exec_ctx, kv_get],
            expect_replies: 2,
            after: vec![text_delta("Hello "), text_delta("world"), turn_ended()],
            status: 200,
        }])
        .await;
        let messages = vec![json!({"role": "user", "content": "hi"})];
        let outcome = cursor_agent_chat(
            "tok",
            Some("machine"),
            true,
            "gpt-5",
            &messages,
            &[],
            None,
            &agent_options(endpoint),
        )
        .await
        .unwrap();
        assert_eq!(outcome.content, "Hello world");
        assert_eq!(outcome.deltas, vec!["Hello ", "world"]);
        assert_eq!(outcome.finish_reason, "stop");
        let received = mock.await.unwrap();
        // run frame + exec ack + kv ack
        assert_eq!(received.len(), 3);
        let run = crate::precise_ide::cursor_parse_frames(&received[0]);
        let client = decode_message(&run[0].payload);
        assert!(has_field(&client, 1), "run_request field present");
    }

    #[tokio::test]
    async fn h2_mcp_tool_call_ends_turn() {
        // McpArgs: name(1), args entries(2){key(1), value(2)=Value{string(3)}},
        // toolCallId(3), toolName(5). Value string_value is field 3.
        let entry = concat(&[str_field(1, "city"), len_field(2, &str_field(3, "Paris"))]);
        let mcp_args = concat(&[
            str_field(1, "get_weather"),
            len_field(2, &entry),
            str_field(3, "call_42"),
            str_field(5, "get_weather"),
        ]);
        let exec = exec_frame(concat(&[varint_field(1, 9), len_field(11, &mcp_args)]));
        let (endpoint, mock) = spawn_mock(vec![MockScript {
            before: vec![exec],
            expect_replies: 0,
            after: vec![],
            status: 200,
        }])
        .await;
        let messages = vec![json!({"role": "user", "content": "weather?"})];
        let tools = vec![json!({
            "type": "function",
            "function": {"name": "get_weather", "description": "w",
                         "parameters": {"type": "object"}}
        })];
        let outcome = cursor_agent_chat(
            "tok",
            Some("machine"),
            true,
            "gpt-5",
            &messages,
            &tools,
            None,
            &agent_options(endpoint),
        )
        .await
        .unwrap();
        assert_eq!(outcome.finish_reason, "tool_calls");
        assert_eq!(outcome.tool_calls.len(), 1);
        assert_eq!(outcome.tool_calls[0]["id"], "call_42");
        assert_eq!(outcome.tool_calls[0]["function"]["name"], "get_weather");
        let args: Value = serde_json::from_str(
            outcome.tool_calls[0]["function"]["arguments"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(args["city"], "Paris");
        let _ = mock.await.unwrap();
    }

    #[tokio::test]
    async fn h2_non_200_surfaces_status() {
        let (endpoint, mock) = spawn_mock(vec![MockScript {
            before: vec![],
            expect_replies: 0,
            after: vec![],
            status: 429,
        }])
        .await;
        let messages = vec![json!({"role": "user", "content": "hi"})];
        let error = cursor_agent_chat(
            "tok",
            Some("machine"),
            true,
            "gpt-5",
            &messages,
            &[],
            None,
            &agent_options(endpoint),
        )
        .await
        .unwrap_err();
        assert_eq!(error.status, 429);
        assert!(error.message.contains("mock denied"), "{}", error.message);
        let _ = mock.await.unwrap();
    }

    #[tokio::test]
    async fn h2_empty_long_session_retries_tail_only() {
        let (endpoint, mock) = spawn_mock(vec![
            MockScript {
                before: vec![turn_ended()],
                expect_replies: 0,
                after: vec![],
                status: 200,
            },
            MockScript {
                before: vec![text_delta("recovered"), turn_ended()],
                expect_replies: 0,
                after: vec![],
                status: 200,
            },
        ])
        .await;
        let mut messages: Vec<Value> = (0..85)
            .map(|i| {
                json!({
                    "role": if i % 2 == 0 { "user" } else { "assistant" },
                    "content": format!("m{i}")
                })
            })
            .collect();
        messages.push(json!({"role": "user", "content": "final"}));
        let outcome = cursor_agent_chat(
            "tok",
            Some("machine"),
            true,
            "gpt-5",
            &messages,
            &[],
            None,
            &agent_options(endpoint),
        )
        .await
        .unwrap();
        assert_eq!(outcome.content, "recovered");
        let received = mock.await.unwrap();
        assert_eq!(received.len(), 2, "two run frames (initial + retry)");
        assert!(
            received[1].len() < received[0].len(),
            "tail-only retry frame is smaller"
        );
    }

    #[tokio::test]
    async fn strict_proxy_fails_closed_without_connecting() {
        let mut options = agent_options("http://127.0.0.1:1".to_string());
        options.strict_proxy_intended = true;
        let messages = vec![json!({"role": "user", "content": "hi"})];
        let error = cursor_agent_chat(
            "tok",
            Some("machine"),
            true,
            "gpt-5",
            &messages,
            &[],
            None,
            &options,
        )
        .await
        .unwrap_err();
        assert!(error.message.contains("strict proxy"), "{}", error.message);
    }
}
