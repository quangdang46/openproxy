//! Round-6 worker F: generic chat/media dispatch wiring.
//!
//! Audit finding (`docs/migration/round6-audit.md` §9 item 1): only
//! 10/129 catalog transport providers were wired on
//! `/v1/chat/completions`; 119 returned 501. These tests enumerate
//! the whole transport catalog against a loopback mock (per-connection
//! `providerSpecificData.baseUrl` override seam) and assert the
//! before/after count: 115 wired, 14 precise-501 with a named
//! blocker. Round-6 worker K then wired the precise transports:
//! 127/129 providers wired (126 chat + uc-web media-only).
//! Round 7 wired gemini-web/muse-web DOM chat (pooled browser
//! lease) and cursor AgentService dispatch: 129/129 providers
//! wired (128 chat + uc-web media-only); gemini/muse chat needs a
//! live browser binary + logged-in cookie session at runtime
//! (503/401/blocker otherwise, never 501). Representative providers per format class get
//! streaming + non-streaming checks, plus embeddings/TTS/STT/images
//! gate widening and video create rotation (401/403/429 only).
//!
//! Loopback mocks only: in-memory store, fixture keys, no real
//! credentials, no external network.

use std::sync::{Arc, Mutex};

use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt as _;

// ---------------------------------------------------------------------------
// Compiled fake binaries (cross-platform fixtures)
// ---------------------------------------------------------------------------
//
// These fixtures were `#!/bin/sh` scripts: spawnable on unix, but
// Windows CreateProcess rejects them (os error 193). Each fake is
// now a tiny Rust program compiled with rustc at test time — a real
// native executable (`devin.exe` etc. on Windows) speaking the same
// protocol. Duplicated per integration-test file (they cannot share
// a module without a dev-dependency); keep in sync with
// crates/providers/src/test_fake_bin.rs.

fn rustc_path() -> std::path::PathBuf {
    if let Ok(rustc) = std::env::var("RUSTC") {
        if !rustc.trim().is_empty() {
            return std::path::PathBuf::from(rustc.trim());
        }
    }
    let exe = format!("rustc{}", std::env::consts::EXE_SUFFIX);
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(&exe);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(home) = std::env::var(var) {
            if home.is_empty() {
                continue;
            }
            let candidate = std::path::PathBuf::from(home)
                .join(".cargo")
                .join("bin")
                .join(&exe);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    std::path::PathBuf::from(exe)
}

/// Compile `source` into `dir/{name}{EXE_SUFFIX}`; return its path.
fn compile_fake_bin(dir: &std::path::Path, name: &str, source: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let src = dir.join(format!("{name}-fake.rs"));
    std::fs::write(&src, source).unwrap();
    let exe = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let rustc = rustc_path();
    let out = std::process::Command::new(&rustc)
        .args(["--edition=2021", "-C", "opt-level=0", "-C", "debuginfo=0"])
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap_or_else(|e| panic!("spawn {} to build fake {name}: {e}", rustc.display()));
    assert!(
        out.status.success(),
        "rustc failed building fake {name}:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    exe
}

/// Fake `devin acp` speaking ACP JSON-RPC: initialize → id 1,
/// session/new → s1, session/prompt → "mock " + "reply" chunks.
const FAKE_DEVIN_SOURCE: &str = r##"
use std::io::{BufRead, Write};
fn main() {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.contains(r#""method":"initialize""#) {
            writeln!(stdout, "{}", r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"0.3"}}"#).unwrap();
        } else if line.contains(r#""method":"session/new""#) {
            writeln!(stdout, "{}", r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}"#).unwrap();
        } else if line.contains(r#""method":"session/prompt""#) {
            for chunk in ["mock ", "reply"] {
                let msg = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"__CHUNK__"}}}}"#.replace("__CHUNK__", chunk);
                writeln!(stdout, "{msg}").unwrap();
            }
            writeln!(stdout, "{}", r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}"#).unwrap();
        }
        stdout.flush().unwrap();
    }
}
"##;

// ---------------------------------------------------------------------------
// Loopback mock upstream recording method/path/headers/body
// ---------------------------------------------------------------------------

#[derive(Clone)]
#[allow(dead_code)]
struct Recorded {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Recorded {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn body_json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

struct Mock {
    port: u16,
    seen: Arc<Mutex<Vec<Recorded>>>,
}

impl Mock {
    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    fn seen(&self) -> Vec<Recorded> {
        self.seen.lock().unwrap().clone()
    }
    fn paths(&self) -> Vec<String> {
        self.seen().iter().map(|r| r.path.clone()).collect()
    }
}

fn spawn_mock<F>(handler: F) -> Mock
where
    F: Fn(&Recorded) -> (u16, &'static str, Vec<u8>) + Send + Sync + 'static,
{
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_thread = seen.clone();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let seen = seen_thread.clone();
            let handler = handler.clone();
            std::thread::spawn(move || {
                let mut raw: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                let (head, body) = loop {
                    if let Some(hend) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..hend]).into_owned();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if raw.len() >= hend + 4 + len {
                            break (head, raw[hend + 4..hend + 4 + len].to_vec());
                        }
                    }
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break (String::new(), Vec::new()),
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                };
                let mut lines = head.lines();
                let request_line = lines.next().unwrap_or_default();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let headers = lines
                    .filter_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        Some((name.trim().to_string(), value.trim().to_string()))
                    })
                    .collect();
                let recorded = Recorded {
                    method,
                    path,
                    headers,
                    body,
                };
                seen.lock().unwrap().push(recorded.clone());
                let (status, content_type, payload) = handler(&recorded);
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&payload);
            });
        }
    });
    Mock { port, seen }
}

// ---------------------------------------------------------------------------
// Mock payloads per wire format
// ---------------------------------------------------------------------------

fn chat_ok() -> Vec<u8> {
    json!({
        "id": "chatcmpl-mock", "object": "chat.completion", "created": 1700000000,
        "model": "test-model",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "mock reply"},
                     "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
    })
    .to_string()
    .into_bytes()
}

fn chat_sse() -> Vec<u8> {
    concat!(
        "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"test-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"mock \"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"test-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"reply\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n",
        "data: [DONE]\n\n",
    )
    .as_bytes()
    .to_vec()
}

fn claude_ok() -> Vec<u8> {
    json!({
        "id": "msg-mock", "type": "message", "role": "assistant", "model": "test-model",
        "content": [{"type": "text", "text": "mock reply"}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 1, "output_tokens": 1},
    })
    .to_string()
    .into_bytes()
}

fn claude_sse() -> Vec<u8> {
    concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-mock\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"test-model\",\"content\":[],\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"mock reply\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    )
    .as_bytes()
    .to_vec()
}

fn responses_ok() -> Vec<u8> {
    json!({
        "id": "resp-mock", "object": "response", "created_at": 1700000000,
        "model": "test-model", "status": "completed",
        "output": [{"type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": "mock reply"}]}],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2},
    })
    .to_string()
    .into_bytes()
}

fn responses_sse() -> Vec<u8> {
    concat!(
        "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-mock\",\"model\":\"test-model\"}}\n\n",
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"mock reply\"}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-mock\",\"model\":\"test-model\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"mock reply\"}]}],\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"total_tokens\":2}}}\n\n",
    )
    .as_bytes()
    .to_vec()
}

fn gemini_ok() -> Value {
    json!({
        "candidates": [{
            "content": {"role": "model", "parts": [{"text": "mock reply"}]},
            "finishReason": "STOP",
        }],
        "usageMetadata": {"promptTokenCount": 1, "candidatesTokenCount": 1, "totalTokenCount": 2},
    })
}

/// AWS EventStream frame with string headers (kiro / bedrock).
fn eventstream_frame(event_type: &str, payload: &Value) -> Vec<u8> {
    let mut headers = Vec::new();
    for (name, value) in [(":event-type", event_type), (":message-type", "event")] {
        headers.push(name.len() as u8);
        headers.extend_from_slice(name.as_bytes());
        headers.push(7); // string type
        headers.extend_from_slice(&(value.len() as u16).to_be_bytes());
        headers.extend_from_slice(value.as_bytes());
    }
    let payload = payload.to_string().into_bytes();
    let total = 12 + headers.len() + payload.len() + 4;
    let mut frame = Vec::new();
    frame.extend_from_slice(&(total as u32).to_be_bytes());
    frame.extend_from_slice(&(headers.len() as u32).to_be_bytes());
    frame.extend_from_slice(&0u32.to_be_bytes()); // prelude CRC (not verified)
    frame.extend_from_slice(&headers);
    frame.extend_from_slice(&payload);
    frame.extend_from_slice(&0u32.to_be_bytes()); // message CRC (not verified)
    frame
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Default upstream: answer in the wire format the path implies.
fn default_handler(req: &Recorded) -> (u16, &'static str, Vec<u8>) {
    let path = req.path.as_str();
    let body = req.body_json();
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    // ---- precise transports (round-6 worker K) ----
    if path.contains("/api/session") {
        // muse-web session renewal (DOM chat runs after it).
        return (
            200,
            "application/json",
            br#"{"status":"assigned","vm_id":"vm1","vm_state":"RUNNING"}"#.to_vec(),
        );
    }
    if path.contains("/api/auth/session") {
        return (
            200,
            "application/json",
            br#"{"accessToken":"fixture-access"}"#.to_vec(),
        );
    }
    if path.contains("/sentinel/chat-requirements/prepare") {
        return (
            200,
            "application/json",
            br#"{"prepare_token":"prep1"}"#.to_vec(),
        );
    }
    if path.contains("/sentinel/chat-requirements") {
        return (
            200,
            "application/json",
            br#"{"token":"req1","proofofwork":{"required":true,"seed":"seed","difficulty":"f"}}"#
                .to_vec(),
        );
    }
    if path.contains("/backend-api/f/conversation/prepare") {
        return (
            200,
            "application/json",
            br#"{"conduit_token":"cond1"}"#.to_vec(),
        );
    }
    if path.contains("/backend-api/f/conversation") {
        return (
            200,
            "text/event-stream",
            b"data: {\"conversation_id\":\"123e4567-e89b-12d3-a456-426614174000\"}\n\n".to_vec(),
        );
    }
    if path.contains("/backend-api/conversation/") {
        return (
            200,
            "application/json",
            json!({"mapping": {"n1": {"message": {
                "author": {"role": "assistant"},
                "metadata": {"is_complete": true},
                "content": {"content_type": "text", "parts": ["mock reply"]},
            }}}})
            .to_string()
            .into_bytes(),
        );
    }
    if path.contains("/api/v0/users/current") {
        return (
            200,
            "application/json",
            br#"{"code":0,"data":{"biz_data":{"token":"access1"}}}"#.to_vec(),
        );
    }
    if path.contains("/api/v0/chat_session/create") {
        return (
            200,
            "application/json",
            br#"{"code":0,"data":{"biz_data":{"chat_session":{"id":"s1"}}}}"#.to_vec(),
        );
    }
    if path.contains("/api/v0/chat/create_pow_challenge") {
        return (
            200,
            "application/json",
            json!({"code": 0, "data": {"biz_data": {"challenge": {
                "algorithm": "DeepSeekHashV1",
                "challenge": "6fd453058cd41b0f2179d2a3fc5017dfc2244ae846ed6ff2eb93ebc9e2098fc4",
                "salt": "salt123", "difficulty": 1,
                "expire_at": 9999999999i64, "signature": "sig",
            }}}})
            .to_string()
            .into_bytes(),
        );
    }
    if path.contains("/api/v0/chat/completion") {
        return (
            200,
            "text/event-stream",
            b"data: {\"p\":\"response/fragments\",\"v\":[{\"type\":\"ANSWER\",\"content\":\"mock reply\"}]}\n\ndata: [DONE]\n\n"
                .to_vec(),
        );
    }
    if path.contains("/api/v0/chat_session/delete") {
        return (200, "application/json", br#"{"code":0}"#.to_vec());
    }
    if path.contains("/rest/app-chat/conversations/new") {
        return (
            200,
            "application/x-ndjson",
            b"{\"result\":{\"response\":{\"token\":\"mock reply\",\"responseId\":\"r1\"}}}\n"
                .to_vec(),
        );
    }
    if path.contains("/rest/sse/perplexity_ask") {
        return (
            200,
            "text/event-stream",
            b"data: {\"backend_uuid\":\"u9\",\"blocks\":[{\"intended_usage\":\"markdown\",\"markdown_block\":{\"chunks\":[\"mock reply\"],\"progress\":\"IN_PROGRESS\"}}]}\n\ndata: [DONE]\n\n"
                .to_vec(),
        );
    }
    if path.contains("/chat_sessions/") && path.contains("/events") {
        return (
            200,
            "text/event-stream",
            b"event: plan_item\ndata: {\"id\":\"p1\",\"thought\":\"mock reply\"}\n\nevent: token_usage\ndata: {\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}\n\nevent: done\ndata: {}\n\n"
                .to_vec(),
        );
    }
    if path.contains("/chat_sessions") {
        return (
            200,
            "application/json",
            br#"{"code":0,"data":{"chat_session_id":"s1","message_id":"m1"}}"#.to_vec(),
        );
    }
    if path.contains("GetChatMessage") {
        // gRPC-web ContentChunk{1: "mock reply"}.
        let text = b"mock reply";
        let mut payload = vec![0x0A, (text.len() + 2) as u8, 0x0A, text.len() as u8];
        payload.extend_from_slice(text);
        let mut frame = vec![0u8];
        frame.extend((payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&payload);
        return (200, "application/grpc-web+proto", frame);
    }
    if path.contains("StreamUnifiedChatWithTools") {
        // Connect frame: field2 { field1: "mock reply" }.
        let text = b"mock reply";
        let mut inner = vec![0x0A, text.len() as u8];
        inner.extend_from_slice(text);
        let mut payload = vec![0x12, inner.len() as u8];
        payload.extend_from_slice(&inner);
        let mut frame = vec![0u8];
        frame.extend((payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&payload);
        return (200, "application/connect+proto", frame);
    }
    if path.contains("/algo/api/v2/model/list") {
        return (
            200,
            "application/json",
            json!({"chat": [{"key": "test-model", "is_reasoning": true,
                             "max_output_tokens": 8000, "max_input_tokens": 180000,
                             "source": "system"}]})
            .to_string()
            .into_bytes(),
        );
    }
    if path.contains("/algo/api/v2/service/pro/sse/agent_chat_generation") {
        return (
            200,
            "text/event-stream",
            b"data: {\"statusCodeValue\":200,\"body\":\"{\\\"choices\\\":[{\\\"delta\\\":{\\\"content\\\":\\\"mock reply\\\"}}]}\"}\n\ndata: [DONE]\n\n"
                .to_vec(),
        );
    }
    if path.contains("/client/llm_tokens") {
        return (200, "application/json", br#"{"token":"llm-tok"}"#.to_vec());
    }
    if path.contains("/client/users/me") {
        return (
            200,
            "application/json",
            br#"{"default_organization_id":"fixture-org","organizations":[]}"#.to_vec(),
        );
    }
    if path.ends_with("/completions") && body.get("provider").is_some() {
        // Zed NDJSON provider events.
        let ndjson = if body["provider"] == "anthropic" {
            concat!(
                "{\"event\":{\"type\":\"message_start\",\"message\":{\"id\":\"msg-mock\",\"model\":\"claude-test\",\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}}\n",
                "{\"event\":{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"mock reply\"}}}\n",
                "{\"status\":\"stream_ended\"}\n",
            )
        } else {
            concat!(
                "{\"event\":{\"type\":\"response.output_text.delta\",\"delta\":\"mock reply\"}}\n",
                "{\"status\":\"stream_ended\"}\n",
            )
        };
        return (200, "application/x-ndjson", ndjson.as_bytes().to_vec());
    }
    if path.contains("/api/free-ai/bootstrap") {
        return (
            200,
            "application/json",
            br#"{"jwt":"fixture-jwt"}"#.to_vec(),
        );
    }
    if path.contains("/chatbot") {
        return (
            200,
            "application/json",
            json!({"response": "mock reply"}).to_string().into_bytes(),
        );
    }
    if path.contains("/alpha/generate") {
        let ndjson = concat!(
            "{\"type\":\"text-delta\",\"text\":\"mock reply\"}\n",
            "{\"type\":\"finish\",\"finishReason\":\"stop\",\"usage\":{\"inputTokens\":1,\"outputTokens\":1}}\n",
        );
        return (200, "application/x-ndjson", ndjson.as_bytes().to_vec());
    }
    if path.contains("/generateAssistantResponse") {
        let mut frames =
            eventstream_frame("assistantResponseEvent", &json!({"content": "mock reply"}));
        frames.extend(eventstream_frame(
            "messageStopEvent",
            &json!({"stopReason": "end_turn"}),
        ));
        return (200, "application/vnd.amazon.eventstream", frames);
    }
    if path.contains("/invoke-with-response-stream") {
        let inner = if path.contains("anthropic") {
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "text_delta", "text": "mock reply"}})
        } else {
            json!({"id": "chatcmpl-mock", "object": "chat.completion.chunk",
                   "model": "test-model",
                   "choices": [{"index": 0, "delta": {"content": "mock reply"},
                                "finish_reason": "stop"}]})
        };
        let frame = eventstream_frame(
            "chunk",
            &json!({"bytes": b64(inner.to_string().as_bytes())}),
        );
        return (200, "application/vnd.amazon.eventstream", frame);
    }
    if path.contains("/invoke") {
        if path.contains("anthropic") {
            return (200, "application/json", claude_ok());
        }
        return (200, "application/json", chat_ok());
    }
    if path.contains(":streamGenerateContent") {
        let payload = if path.contains("/v1internal") {
            json!({"response": gemini_ok()})
        } else {
            gemini_ok()
        };
        return (
            200,
            "text/event-stream",
            format!("data: {payload}\n\n").into_bytes(),
        );
    }
    if path.contains(":generateContent") {
        let payload = if path.contains("/v1internal") {
            json!({"response": gemini_ok()})
        } else {
            gemini_ok()
        };
        return (200, "application/json", payload.to_string().into_bytes());
    }
    if path.contains("/api/chat") {
        if stream {
            let ndjson = concat!(
                "{\"model\":\"test-model\",\"message\":{\"role\":\"assistant\",\"content\":\"mock reply\"},\"done\":false}\n",
                "{\"model\":\"test-model\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":1,\"eval_count\":1}\n",
            );
            return (200, "application/x-ndjson", ndjson.as_bytes().to_vec());
        }
        return (
            200,
            "application/json",
            json!({
                "model": "test-model",
                "message": {"role": "assistant", "content": "mock reply"},
                "done": true, "done_reason": "stop",
                "prompt_eval_count": 1, "eval_count": 1,
            })
            .to_string()
            .into_bytes(),
        );
    }
    if path.contains("/v1/messages") || path.contains("/messages") {
        if stream {
            return (200, "text/event-stream", claude_sse());
        }
        return (200, "application/json", claude_ok());
    }
    if path.contains("/responses") {
        if stream {
            return (200, "text/event-stream", responses_sse());
        }
        return (200, "application/json", responses_ok());
    }
    // Enally deployment API: exact override URL, action envelope.
    if body.get("action").and_then(Value::as_str) == Some("chat") {
        return (
            200,
            "application/json",
            json!({"response": "mock reply"}).to_string().into_bytes(),
        );
    }
    // Generic OpenAI chat-completions shape.
    if stream {
        (200, "text/event-stream", chat_sse())
    } else {
        (200, "application/json", chat_ok())
    }
}

// ---------------------------------------------------------------------------
// Store / app helpers
// ---------------------------------------------------------------------------

type Store = Arc<openproxy_db::sqlite_store::SqliteStore>;

fn test_store() -> Store {
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({"requireLogin": false, "requireApiKey": false}))
        .unwrap();
    store
}

fn add_conn(store: &Store, provider: &str, key: &str, priority: i64, psd: Value) {
    add_conn_full(store, provider, key, None, priority, psd);
}

fn add_conn_full(
    store: &Store,
    provider: &str,
    key: &str,
    access_token: Option<&str>,
    priority: i64,
    psd: Value,
) {
    let mut conn = json!({
        "provider": provider,
        "authType": "apikey",
        "name": format!("{provider}-{key}"),
        "apiKey": key,
        "isActive": true,
        "priority": priority,
        "providerSpecificData": psd,
    });
    if let Some(token) = access_token {
        conn["accessToken"] = json!(token);
    }
    store.create_provider_connection(&conn).unwrap();
}

/// Fake `devin acp` binary (ACP JSON-RPC over stdio) for the
/// devin-cli precise transport; created once per test process.
fn fake_devin_bin() -> String {
    use std::sync::OnceLock;
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("round6-devin-{}", std::process::id()));
        compile_fake_bin(&dir, "devin", FAKE_DEVIN_SOURCE)
            .to_string_lossy()
            .into_owned()
    })
    .clone()
}

/// Connection whose catalog endpoint is overridden to the mock.
fn add_override(store: &Store, provider: &str, mock: &Mock) {
    add_conn_full(
        store,
        provider,
        "fixture-key",
        Some("fixture-token"),
        1,
        json!({
            "baseUrl": format!("{}/v1", mock.base()),
            "projectId": "fixture-project",
            "accountId": "fixture-account",
            "region": "us-east-1",
            "accessKeyId": "AKIDEXAMPLE",
            "origin": "https://fixture.example",
            "bootstrapUrl": format!("{}/api/free-ai/bootstrap", mock.base()),
            // Precise-transport credential fields (worker K).
            "machineId": "fixture-machine",
            "userId": "fixture-user",
            "organizationId": "fixture-org",
            "systemId": "fixture-system",
            "devinBin": fake_devin_bin(),
            "pollIntervalMs": 1,
            // Round-7 DOM transports: fixture page on the mock
            // (never the real gemini/muse sites) + short timeouts
            // so a browser-present host fails fast on the
            // non-DOM mock page instead of hanging.
            "pageUrl": format!("{}/thread/new", mock.base()),
            "domPollIntervalMs": 50,
            "domTimeoutMs": 1500,
        }),
    );
}

fn make_app(store: Store) -> axum::Router {
    openproxy_server::build_router_with_state(None, Some(store))
}

async fn call_raw(
    app: &axum::Router,
    method: &str,
    uri: &str,
    content_type: &str,
    body: Vec<u8>,
) -> (StatusCode, Vec<u8>, axum::http::HeaderMap) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("content-type", content_type)
                .body(axum::body::Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap_or_default();
    (status, bytes.to_vec(), headers)
}

async fn call_json(
    app: &axum::Router,
    uri: &str,
    body: Value,
) -> (StatusCode, String, axum::http::HeaderMap) {
    let (status, bytes, headers) = call_raw(
        app,
        "POST",
        uri,
        "application/json",
        body.to_string().into_bytes(),
    )
    .await;
    (
        status,
        String::from_utf8_lossy(&bytes).into_owned(),
        headers,
    )
}

async fn chat(app: &axum::Router, model: &str, stream: bool) -> (StatusCode, String) {
    let (status, text, _) = call_json(
        app,
        "/v1/chat/completions",
        json!({
            "model": model,
            "messages": [{"role": "user", "content": "hi"}],
            "stream": stream,
        }),
    )
    .await;
    (status, text)
}

// ---------------------------------------------------------------------------
// Catalog enumeration: before 10/129 wired -> F 115/129 -> K 127/129
// (126 chat-wired + uc-web media-only) -> round 7 129/129
// (128 chat-wired + uc-web media-only; gemini/muse DOM chat wired,
// cursor AgentService dispatch wired)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn catalog_enumeration_wired_count() {
    let catalog: Value =
        serde_json::from_str(include_str!("../../providers/providers.json")).unwrap();
    let providers: Vec<String> = catalog.as_object().unwrap().keys().cloned().collect();
    assert_eq!(providers.len(), 129, "transport catalog size");

    let mock = spawn_mock(default_handler);
    let store = test_store();
    for provider in &providers {
        add_override(&store, provider, &mock);
    }
    let app = make_app(store);

    let mut wired = Vec::new();
    for provider in &providers {
        let model = match provider.as_str() {
            "bedrock" => "bedrock/anthropic.claude-test".to_string(),
            "bedrock-xai" => "bedrock-xai/xai.grok-test".to_string(),
            "github" => "github/gpt-test".to_string(),
            // Zed wire provider is inferred from the model name;
            // exercise the Anthropic translation path.
            "zed" => "zed/claude-test".to_string(),
            other => format!("{other}/test-model"),
        };
        // Cursor: an all-text request now routes to the
        // AgentService bidi transport (real endpoint unless
        // `agentEndpoint` points at an h2 mock — covered in
        // round7_wiring). Enumeration exercises the legacy
        // Connect path with an image-part (non-agent-capable)
        // request against the loopback mock, so it never reaches
        // the real cursor endpoint.
        let (status, text) = if provider == "cursor" {
            let (status, text, _) = call_json(
                &app,
                "/v1/chat/completions",
                json!({
                    "model": model,
                    "messages": [{"role": "user", "content": [
                        {"type": "text", "text": "hi"},
                        {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}},
                    ]}],
                    "stream": false,
                }),
            )
            .await;
            (status, text)
        } else {
            chat(&app, &model, false).await
        };
        if provider == "uc-web" {
            // Media-only in the oracle: chat is a precise 400, the
            // provider is wired for image/video generation.
            assert_eq!(status, StatusCode::BAD_REQUEST, "uc-web chat: {text}");
            assert!(text.contains("media-only"), "uc-web chat: {text}");
            wired.push(provider.clone());
        } else if provider == "gemini-web" {
            // Wired DOM chat: `test-model` is not one of the three
            // advertised Gemini modes, so validation (before any
            // browser acquire) rejects it 400
            // unsupported_control_for_provider — never 501, and
            // never a real gemini.google.com navigation.
            assert_eq!(status, StatusCode::BAD_REQUEST, "gemini-web chat: {text}");
            assert!(
                text.contains("unsupported_control_for_provider"),
                "gemini-web chat: {text}"
            );
            wired.push(provider.clone());
        } else if provider == "muse-web" {
            // Wired DOM chat with `psd.pageUrl` on the loopback
            // mock (never muse.ai): 503 when no browser binary
            // exists, a DOM timeout/blocker status when one does
            // (the mock page is not a muse thread), 200 only with
            // a real fixture page. Never 501.
            assert_ne!(
                status,
                StatusCode::NOT_IMPLEMENTED,
                "muse-web chat must be wired, not precise-501: {text}"
            );
            assert!(
                matches!(
                    status,
                    StatusCode::OK
                        | StatusCode::INTERNAL_SERVER_ERROR
                        | StatusCode::BAD_GATEWAY
                        | StatusCode::SERVICE_UNAVAILABLE
                        | StatusCode::GATEWAY_TIMEOUT
                ),
                "muse-web chat unexpected status {status}: {text}"
            );
            wired.push(provider.clone());
        } else {
            assert_eq!(
                status,
                StatusCode::OK,
                "{provider} should be wired (was 501 pre-round-6 for 119/129): {text}"
            );
            assert!(
                text.contains("mock reply"),
                "{provider} reply should carry mock content: {text}"
            );
            wired.push(provider.clone());
        }
    }
    // 128 chat-wired + uc-web (media-only) = 129/129 providers
    // wired; no catalog chat provider remains precise-501.
    assert_eq!(wired.len(), 129, "wired providers: {wired:?}");
}

// ---------------------------------------------------------------------------
// Representative format classes, streaming + non-streaming
// ---------------------------------------------------------------------------

#[tokio::test]
async fn generic_openai_format_previously_501() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_override(&store, "mistral", &mock);
    let app = make_app(store);

    let (status, text) = chat(&app, "mistral/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    let seen = mock.seen();
    assert_eq!(seen[0].path, "/v1/chat/completions");
    assert_eq!(seen[0].header("authorization"), Some("Bearer fixture-key"));
    assert_eq!(seen[0].body_json()["model"], "test-model");

    let (status, text) = chat(&app, "mistral/test-model", true).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock "), "{text}");
    assert!(text.contains("[DONE]"), "{text}");
}

#[tokio::test]
async fn generic_openai_rotation_preserved() {
    let mock = spawn_mock(|req| {
        if req.header("authorization") == Some("Bearer key-one") {
            (
                429,
                "application/json",
                json!({"error": {"message": "rate limited"}})
                    .to_string()
                    .into_bytes(),
            )
        } else {
            default_handler(req)
        }
    });
    let store = test_store();
    for (i, key) in ["key-one", "key-two"].iter().enumerate() {
        add_conn(
            &store,
            "mistral",
            key,
            (i + 1) as i64,
            json!({"baseUrl": format!("{}/v1", mock.base())}),
        );
    }
    let app = make_app(store);
    let (status, text) = chat(&app, "mistral/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let keys: Vec<String> = mock
        .seen()
        .iter()
        .map(|r| r.header("authorization").unwrap_or_default().to_string())
        .collect();
    assert_eq!(keys, ["Bearer key-one", "Bearer key-two"]);
}

#[tokio::test]
async fn claude_format_via_anthropic_translation() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_override(&store, "glm", &mock);
    let app = make_app(store);

    let (status, text) = chat(&app, "glm/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    let seen = mock.seen();
    assert!(seen[0].path.starts_with("/v1/messages"), "{}", seen[0].path);
    assert_eq!(seen[0].header("x-api-key"), Some("fixture-key"));
    assert!(seen[0].header("anthropic-version").is_some());
    let upstream = seen[0].body_json();
    assert!(upstream["messages"].is_array(), "{upstream}");
    assert!(upstream["max_tokens"].is_number(), "{upstream}");

    let (status, text) = chat(&app, "glm/test-model", true).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    assert!(text.contains("[DONE]"), "{text}");
}

#[tokio::test]
async fn responses_format_force_stream_collect_and_stream() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_conn_full(
        &store,
        "codex",
        "fixture-key",
        Some("fixture-token"),
        1,
        json!({
            "baseUrl": format!("{}/v1", mock.base()),
            "workspaceId": "fixture-workspace",
        }),
    );
    let app = make_app(store);

    // Non-streaming client, forceStream upstream: SSE collected to JSON.
    let (status, text) = chat(&app, "codex/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    let seen = mock.seen();
    assert_eq!(seen[0].path, "/v1/responses");
    assert_eq!(seen[0].body_json()["stream"], true);
    assert_eq!(
        seen[0].header("chatgpt-account-id"),
        Some("fixture-workspace")
    );

    let (status, text) = chat(&app, "codex/test-model", true).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
}

#[tokio::test]
async fn ollama_format_ndjson() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_override(&store, "ollama-local", &mock);
    let app = make_app(store);

    let (status, text) = chat(&app, "ollama-local/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    assert_eq!(mock.seen()[0].path, "/api/chat");

    let (status, text) = chat(&app, "ollama-local/test-model", true).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    assert!(text.contains("[DONE]"), "{text}");
}

#[tokio::test]
async fn gemini_format_generate_content() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_override(&store, "gemini", &mock);
    let app = make_app(store);

    let (status, text) = chat(&app, "gemini/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    let seen = mock.seen();
    assert!(
        seen[0].path.contains("test-model:generateContent"),
        "{}",
        seen[0].path
    );
    assert_eq!(seen[0].header("x-goog-api-key"), Some("fixture-key"));

    let (status, text) = chat(&app, "gemini/test-model", true).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    assert!(
        mock.seen()[1].path.contains(":streamGenerateContent"),
        "{}",
        mock.seen()[1].path
    );
}

#[tokio::test]
async fn cloudcode_antigravity_envelope() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_override(&store, "antigravity", &mock);
    let app = make_app(store);

    let (status, text) = chat(&app, "antigravity/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    let seen = mock.seen();
    assert!(
        seen[0].path.contains("/v1internal:generateContent"),
        "{}",
        seen[0].path
    );
    let upstream = seen[0].body_json();
    assert_eq!(upstream["model"], "test-model");
    assert!(upstream["request"]["contents"].is_array(), "{upstream}");
}

#[tokio::test]
async fn vertex_and_vertex_partner() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_override(&store, "vertex", &mock);
    add_override(&store, "vertex-partner", &mock);
    let app = make_app(store);

    let (status, text) = chat(&app, "vertex/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    assert!(
        mock.seen()[0].path.contains(":generateContent"),
        "{}",
        mock.seen()[0].path
    );

    let (status, text) = chat(&app, "vertex-partner/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    assert!(
        mock.seen()[1]
            .path
            .contains("/endpoints/openapi/chat/completions"),
        "{}",
        mock.seen()[1].path
    );
}

#[tokio::test]
async fn azure_deployment_shaping() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_conn(
        &store,
        "azure",
        "fixture-key",
        1,
        json!({
            "azureEndpoint": mock.base(),
            "deployment": "fixture-deployment",
            "apiVersion": "2024-10-01-preview",
        }),
    );
    let app = make_app(store);
    let (status, text) = chat(&app, "azure/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let seen = mock.seen();
    assert!(
        seen[0]
            .path
            .starts_with("/openai/deployments/fixture-deployment/chat/completions"),
        "{}",
        seen[0].path
    );
    assert!(seen[0].path.contains("api-version=2024-10-01-preview"));
    assert_eq!(seen[0].header("api-key"), Some("fixture-key"));
}

#[tokio::test]
async fn bedrock_sigv4_invoke() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_override(&store, "bedrock", &mock);
    let app = make_app(store);

    let (status, text) = chat(&app, "bedrock/anthropic.claude-test", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    let seen = mock.seen();
    assert!(seen[0].path.contains("/invoke"), "{}", seen[0].path);
    let auth = seen[0].header("authorization").unwrap_or_default();
    assert!(auth.starts_with("AWS4-HMAC-SHA256"), "{auth}");
    let upstream = seen[0].body_json();
    assert_eq!(upstream["anthropic_version"], "bedrock-2023-05-31");
    assert!(upstream.get("model").is_none(), "{upstream}");
    assert!(upstream.get("stream").is_none(), "{upstream}");

    let (status, text) = chat(&app, "bedrock/anthropic.claude-test", true).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    assert!(
        mock.seen()[1].path.contains("invoke-with-response-stream"),
        "{}",
        mock.seen()[1].path
    );
}

#[tokio::test]
async fn commandcode_ndjson_and_kiro_eventstream() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_override(&store, "commandcode", &mock);
    add_override(&store, "kiro", &mock);
    let app = make_app(store);

    let (status, text) = chat(&app, "commandcode/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    assert!(mock.paths()[0].contains("/alpha/generate"));

    let (status, text) = chat(&app, "commandcode/test-model", true).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");

    let (status, text) = chat(&app, "kiro/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    assert!(mock.paths()[2].contains("/generateAssistantResponse"));

    let (status, text) = chat(&app, "kiro/test-model", true).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
}

#[tokio::test]
async fn mimo_free_bootstrap_jwt_and_marker() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_override(&store, "mimo-free", &mock);
    let app = make_app(store);

    let (status, text) = chat(&app, "mimo-free/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let seen = mock.seen();
    assert!(
        seen.iter()
            .any(|r| r.path.contains("/api/free-ai/bootstrap")),
        "{:?}",
        mock.paths()
    );
    let chat_req = seen
        .iter()
        .find(|r| r.path.contains("/chat/completions"))
        .expect("chat upstream hit");
    assert_eq!(chat_req.header("authorization"), Some("Bearer fixture-jwt"));
    assert!(
        chat_req.body_text().contains("You are MiMoCode"),
        "{}",
        chat_req.body_text()
    );
}

#[tokio::test]
async fn github_claude_vs_gpt_routing_and_iflow_signature() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_override(&store, "github", &mock);
    add_override(&store, "iflow", &mock);
    let app = make_app(store);

    let (status, text) = chat(&app, "github/claude-test", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(
        mock.seen()[0].path.contains("/messages"),
        "{}",
        mock.seen()[0].path
    );

    let (status, text) = chat(&app, "github/gpt-test", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(
        mock.seen()[1].path.contains("/chat/completions"),
        "{}",
        mock.seen()[1].path
    );

    let (status, text) = chat(&app, "iflow/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let iflow = &mock.seen()[2];
    assert!(iflow.header("x-iflow-signature").is_some());
    assert!(iflow.header("x-iflow-timestamp").is_some());
    assert!(iflow.header("session-id").is_some());
}

#[tokio::test]
async fn cloudflare_account_substitution_in_override() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_conn(
        &store,
        "cloudflare-ai",
        "fixture-key",
        1,
        json!({
            "baseUrl": format!("{}/accounts/{{accountId}}/ai/v1", mock.base()),
            "accountId": "fixture-account",
        }),
    );
    let app = make_app(store);
    let (status, text) = chat(&app, "cloudflare-ai/test-model", false).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(
        mock.seen()[0]
            .path
            .starts_with("/accounts/fixture-account/ai/v1/chat/completions"),
        "{}",
        mock.seen()[0].path
    );
}

#[tokio::test]
async fn responses_and_messages_endpoints_via_generic_providers() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_override(&store, "mistral", &mock);
    add_override(&store, "glm", &mock);
    let app = make_app(store);

    // /v1/responses for a chat-format provider goes through dispatch.
    let (status, text, _) = call_json(
        &app,
        "/v1/responses",
        json!({"model": "mistral/test-model", "input": "hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
    assert_eq!(mock.seen()[0].path, "/v1/chat/completions");

    // /v1/messages for a claude-format provider.
    let (status, text, _) = call_json(
        &app,
        "/v1/messages",
        json!({
            "model": "glm/test-model",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("mock reply"), "{text}");
}

#[tokio::test]
async fn precise_unknown_and_service_only_chat() {
    let mock = spawn_mock(default_handler);
    let store = test_store();
    add_override(&store, "gemini-web", &mock);
    add_override(&store, "elevenlabs", &mock);
    let app = make_app(store);

    // gemini-web is wired (round 7 DOM chat): an unadvertised
    // model mode is a validation 400, not a precise-501.
    let (status, text) = chat(&app, "gemini-web/test-model", false).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains("unsupported_control_for_provider"), "{text}");

    let (status, text) = chat(&app, "no-such-provider/test-model", false).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{text}");
    assert!(text.contains("not wired for provider"), "{text}");

    let (status, text) = chat(&app, "elevenlabs/test-model", false).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{text}");
    assert!(text.contains("serviceKinds"), "{text}");
}

// ---------------------------------------------------------------------------
// Embeddings widening
// ---------------------------------------------------------------------------

#[tokio::test]
async fn embeddings_adapters() {
    let mock = spawn_mock(|req| {
        if req.path.contains(":batchEmbedContents") {
            return (
                200,
                "application/json",
                json!({"embeddings": [{"values": [0.1, 0.2]}, {"values": [0.3, 0.4]}]})
                    .to_string()
                    .into_bytes(),
            );
        }
        if req.path.contains(":embedContent") {
            return (
                200,
                "application/json",
                json!({"embedding": {"values": [0.1, 0.2]}})
                    .to_string()
                    .into_bytes(),
            );
        }
        (
            200,
            "application/json",
            json!({
                "object": "list",
                "data": [{"object": "embedding", "index": 0, "embedding": [0.1, 0.2]}],
                "model": "test-model",
                "usage": {"prompt_tokens": 1, "total_tokens": 1},
            })
            .to_string()
            .into_bytes(),
        )
    });
    let store = test_store();
    for provider in ["mistral", "voyage-ai", "jina-ai", "gemini", "ollama-local"] {
        add_override(&store, provider, &mock);
    }
    // Self-hosted without baseUrl: precise refusal, no OpenAI fallback.
    add_conn(&store, "selfhosted-embedding", "fixture-key", 1, json!({}));
    let app = make_app(store);

    for provider in ["mistral", "voyage-ai", "jina-ai", "ollama-local"] {
        let (status, text, _) = call_json(
            &app,
            "/v1/embeddings",
            json!({"model": format!("{provider}/test-model"), "input": "hello"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{provider}: {text}");
        assert!(text.contains("embedding"), "{provider}: {text}");
    }

    let (status, text, _) = call_json(
        &app,
        "/v1/embeddings",
        json!({"model": "gemini/test-model", "input": ["a", "b"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["data"].as_array().unwrap().len(), 2, "{text}");
    assert!(
        mock.paths()
            .iter()
            .any(|p| p.contains(":batchEmbedContents")),
        "{:?}",
        mock.paths()
    );

    let (status, text, _) = call_json(
        &app,
        "/v1/embeddings",
        json!({"model": "selfhosted-embedding/test-model", "input": "hello"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(text.contains("Refusing to fall back"), "{text}");
}

// ---------------------------------------------------------------------------
// TTS / STT widening
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tts_adapters_and_precise() {
    let mock = spawn_mock(|req| {
        if req.path.contains("/translator") {
            return (
                200,
                "text/html",
                b"params_AbusePreventionHelper = [9,\"tok\",1];".to_vec(),
            );
        }
        if req.path.contains("/tfettts") {
            return (200, "audio/mpeg", vec![7u8; 2048]);
        }
        if req.path.contains("/t2a_v2") {
            // MiniMax hex audio: "mock-audio" bytes hex-encoded.
            let hex: String = b"mock-audio".iter().map(|b| format!("{b:02x}")).collect();
            return (
                200,
                "application/json",
                json!({"data": {"audio": hex}, "base_resp": {"status_code": 0}})
                    .to_string()
                    .into_bytes(),
            );
        }
        if req.path.contains("/chat/completions") {
            // OpenRouter audio modality SSE.
            let sse = format!(
                "data: {{\"choices\":[{{\"delta\":{{\"audio\":{{\"data\":\"{}\"}}}}}}]}}\n\ndata: [DONE]\n\n",
                b64(b"mock-audio")
            );
            return (200, "text/event-stream", sse.into_bytes());
        }
        (200, "audio/mpeg", b"mock-audio".to_vec())
    });
    let store = test_store();
    add_conn(
        &store,
        "elevenlabs",
        "fixture-key",
        1,
        json!({"baseUrl": format!("{}/v1/text-to-speech", mock.base())}),
    );
    add_override(&store, "minimax", &mock);
    add_conn(
        &store,
        "cartesia",
        "fixture-key",
        1,
        json!({"baseUrl": format!("{}/tts/bytes", mock.base())}),
    );
    add_override(&store, "openrouter", &mock);
    add_override(&store, "modal", &mock);
    add_conn(
        &store,
        "edge-tts",
        "fixture-key",
        1,
        json!({"baseUrl": mock.base()}),
    );
    let app = make_app(store);

    for (model, voice) in [
        ("elevenlabs/eleven_multilingual_v2", "voice-1"),
        ("minimax/speech-2.8-hd", "voice-1"),
        ("cartesia/sonic-2", "voice-1"),
        ("openrouter/tts-model", "alloy"),
    ] {
        let (status, bytes, _) = call_raw(
            &app,
            "POST",
            "/v1/audio/speech",
            "application/json",
            json!({"model": model, "input": "hello", "voice": voice})
                .to_string()
                .into_bytes(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{model}: {}",
            String::from_utf8_lossy(&bytes)
        );
        assert_eq!(bytes, b"mock-audio", "{model}");
    }
    let seen = mock.seen();
    assert!(
        seen[0].path.contains("/v1/text-to-speech/voice-1"),
        "{}",
        seen[0].path
    );
    assert_eq!(seen[0].header("xi-api-key"), Some("fixture-key"));
    assert!(seen[1].path.contains("/t2a_v2"), "{}", seen[1].path);
    assert_eq!(seen[2].header("x-api-key"), Some("fixture-key"));
    assert_eq!(seen[2].header("cartesia-version"), Some("2024-06-10"));

    // edge-tts wired (worker K precise transport, Bing tfettts).
    let (status, bytes, _) = call_raw(
        &app,
        "POST",
        "/v1/audio/speech",
        "application/json",
        json!({"model": "edge-tts/en-US-AriaNeural", "input": "hello", "voice": "en-US-AriaNeural"})
            .to_string()
            .into_bytes(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(bytes, vec![7u8; 2048]);

    // Deployment providers stay chat-only precise 501.
    let (status, text, _) = call_json(
        &app,
        "/v1/audio/speech",
        json!({"model": "modal/test-model", "input": "hello", "voice": "alloy"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{text}");
}

fn multipart_body(model: &str) -> (String, Vec<u8>) {
    let boundary = "----round6dispatch";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(b"RIFFmock-audio-bytes");
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

#[tokio::test]
async fn stt_adapters() {
    let mock = spawn_mock(|req| {
        if req.path.contains("/v1/listen") {
            return (
                200,
                "application/json",
                json!({"results": {"channels": [{"alternatives": [{"transcript": "mock transcript"}]}]}})
                    .to_string()
                    .into_bytes(),
            );
        }
        (
            200,
            "application/json",
            json!({"text": "mock transcript"}).to_string().into_bytes(),
        )
    });
    let store = test_store();
    add_override(&store, "groq", &mock);
    add_conn(
        &store,
        "deepgram",
        "fixture-key",
        1,
        json!({"baseUrl": format!("{}/v1/listen", mock.base())}),
    );
    add_conn(
        &store,
        "elevenlabs",
        "fixture-key",
        1,
        json!({"baseUrl": format!("{}/v1/speech-to-text", mock.base())}),
    );
    let app = make_app(store);

    for model in [
        "groq/whisper-test",
        "deepgram/nova-test",
        "elevenlabs/scribe-test",
    ] {
        let (content_type, body) = multipart_body(model);
        let (status, bytes, _) = call_raw(
            &app,
            "POST",
            "/v1/audio/transcriptions",
            &content_type,
            body,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{model}: {}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(
            String::from_utf8_lossy(&bytes).contains("mock transcript"),
            "{model}"
        );
    }
    let seen = mock.seen();
    assert!(
        seen[0].path.contains("/audio/transcriptions"),
        "{}",
        seen[0].path
    );
    assert!(seen[1].path.contains("/v1/listen"), "{}", seen[1].path);
    assert_eq!(seen[1].header("authorization"), Some("Token fixture-key"));
    assert_eq!(seen[1].body, b"RIFFmock-audio-bytes");
    assert_eq!(seen[2].header("xi-api-key"), Some("fixture-key"));
    assert!(seen[2].body_text().contains("model_id"));
}

// ---------------------------------------------------------------------------
// Images widening
// ---------------------------------------------------------------------------

#[tokio::test]
async fn image_adapters_and_precise() {
    let mock = spawn_mock(|req| {
        if req.path.contains("/prompt") {
            return (
                200,
                "application/json",
                br#"{"prompt_id":"pid1","node_errors":{}}"#.to_vec(),
            );
        }
        if req.path.contains("/history/pid1") {
            return (
                200,
                "application/json",
                br#"{"pid1":{"outputs":{"9":{"images":[{"filename":"a.png","subfolder":"","type":"output"}]}}}}"#
                    .to_vec(),
            );
        }
        if req.path.contains("/view") {
            return (200, "image/png", b"mock-image".to_vec());
        }
        if req.path.contains("/txt2img") {
            return (
                200,
                "application/json",
                json!({"images": [b64(b"mock-image")]})
                    .to_string()
                    .into_bytes(),
            );
        }
        if req.path.contains(":generateContent") {
            return (
                200,
                "application/json",
                json!({"candidates": [{"content": {"parts": [
                    {"inlineData": {"mimeType": "image/png", "data": b64(b"mock-image")}}
                ]}}]})
                .to_string()
                .into_bytes(),
            );
        }
        (
            200,
            "application/json",
            json!({"created": 1700000000, "data": [{"b64_json": b64(b"mock-image")}]})
                .to_string()
                .into_bytes(),
        )
    });
    let store = test_store();
    add_override(&store, "recraft", &mock);
    add_override(&store, "xai", &mock);
    add_conn(
        &store,
        "sdwebui",
        "fixture-key",
        1,
        json!({"baseUrl": mock.base()}),
    );
    add_override(&store, "gemini", &mock);
    add_conn(
        &store,
        "comfyui",
        "fixture-key",
        1,
        json!({"baseUrl": mock.base(), "pollIntervalMs": 1}),
    );
    let app = make_app(store);

    for model in [
        "recraft/test-model",
        "xai/test-model",
        "sdwebui/test-model",
        "gemini/test-model",
        "comfyui/sdxl",
    ] {
        let (status, text, _) = call_json(
            &app,
            "/v1/images/generations",
            json!({"model": model, "prompt": "a cat"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{model}: {text}");
        assert!(text.contains(&b64(b"mock-image")), "{model}: {text}");
    }

    // muse-web images are wired (round 7 DOM media): with no
    // muse-web connection stored this is a credential error,
    // not a precise-501.
    let (status, text, _) = call_json(
        &app,
        "/v1/images/generations",
        json!({"model": "muse-web/test-model", "prompt": "a cat"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(!text.contains("not wired"), "{text}");
}

// ---------------------------------------------------------------------------
// Video: create rotation 401/403/429 only, vertex adapter, precise web
// ---------------------------------------------------------------------------

#[tokio::test]
async fn video_create_rotation_and_precise() {
    let mock = spawn_mock(|req| {
        if req.header("authorization") == Some("Bearer key-one") {
            (
                429,
                "application/json",
                json!({"error": {"message": "rate limited"}})
                    .to_string()
                    .into_bytes(),
            )
        } else {
            (
                200,
                "application/json",
                json!({"id": "video-1", "status": "pending"})
                    .to_string()
                    .into_bytes(),
            )
        }
    });
    let store = test_store();
    for (i, key) in ["key-one", "key-two"].iter().enumerate() {
        add_conn(
            &store,
            "xai",
            key,
            (i + 1) as i64,
            json!({"baseUrl": format!("{}/v1/videos", mock.base())}),
        );
    }
    let app = make_app(store);
    let (status, text, _) = call_json(
        &app,
        "/v1/videos/generations",
        json!({"model": "xai/grok-video-test", "prompt": "a cat"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("video-1"), "{text}");
    let keys: Vec<String> = mock
        .seen()
        .iter()
        .map(|r| r.header("authorization").unwrap_or_default().to_string())
        .collect();
    assert_eq!(keys, ["Bearer key-one", "Bearer key-two"]);

    // 400 does not rotate.
    let mock = spawn_mock(|_req| {
        (
            400,
            "application/json",
            json!({"error": {"message": "bad prompt"}})
                .to_string()
                .into_bytes(),
        )
    });
    let store = test_store();
    for (i, key) in ["key-one", "key-two"].iter().enumerate() {
        add_conn(
            &store,
            "xai",
            key,
            (i + 1) as i64,
            json!({"baseUrl": format!("{}/v1/videos", mock.base())}),
        );
    }
    let app = make_app(store);
    let (status, _text, _) = call_json(
        &app,
        "/v1/videos/generations",
        json!({"model": "xai/grok-video-test", "prompt": "a cat"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(mock.seen().len(), 1, "400 must not rotate accounts");

    // Executor video wired (worker K + round-7 muse DOM):
    // grok-web / muse-web without a connection are credential
    // errors, not 501.
    let (status, text, _) = call_json(
        &app,
        "/v1/videos/generations",
        json!({"model": "grok-web/test-model", "prompt": "a cat"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    let (status, text, _) = call_json(
        &app,
        "/v1/videos/generations",
        json!({"model": "muse-web/test-model", "prompt": "a cat"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    assert!(!text.contains("not wired"), "{text}");
}

#[tokio::test]
async fn video_vertex_predict_long_running_and_poll() {
    let operation =
        "projects/fixture-project/locations/us-central1/publishers/google/models/veo-test/operations/op-1";
    let mock = spawn_mock(move |req| {
        if req.path.contains(":fetchPredictOperation") {
            return (
                200,
                "application/json",
                json!({
                    "name": operation, "done": true,
                    "response": {"videos": [{"gcsUri": "gs://bucket/video.mp4", "mimeType": "video/mp4"}]},
                })
                .to_string()
                .into_bytes(),
            );
        }
        (
            200,
            "application/json",
            json!({"name": operation}).to_string().into_bytes(),
        )
    });
    let store = test_store();
    add_conn_full(
        &store,
        "vertex",
        "fixture-key",
        Some("fixture-token"),
        1,
        json!({
            "baseUrl": mock.base(),
            "projectId": "fixture-project",
        }),
    );
    let app = make_app(store);

    let (status, text, _) = call_json(
        &app,
        "/v1/videos/generations",
        json!({"model": "vertex/veo-test", "prompt": "a cat", "duration": 8}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let created: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(created["status"], "pending", "{text}");
    let job_id = created["id"].as_str().unwrap().to_string();
    let seen = mock.seen();
    assert!(
        seen[0].path.contains(":predictLongRunning"),
        "{}",
        seen[0].path
    );
    assert_eq!(seen[0].body_json()["instances"][0]["prompt"], "a cat");
    assert_eq!(seen[0].body_json()["parameters"]["durationSeconds"], 8);

    let (status, bytes, _) = call_raw(
        &app,
        "GET",
        &format!("/v1/videos/{job_id}?provider=vertex"),
        "application/json",
        Vec::new(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let polled: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(polled["status"], "completed");
    assert_eq!(polled["video"]["url"], "gs://bucket/video.mp4");
    assert!(
        mock.seen()[1].path.contains(":fetchPredictOperation"),
        "{}",
        mock.seen()[1].path
    );
}
