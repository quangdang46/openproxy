//! Pure cores ported from `open-sse/utils/stream.js` +
//! `open-sse/utils/sseConstants.js` +
//! `open-sse/config/runtimeConfig.js` (SSE header sets, `[DONE]`
//! frame, stream-mode + timeout constants); the transform-stream
//! factories (translator/usage IO) stay JS.

use serde_json::{Value, json};

/// `SSE_DONE` (`sseConstants.js:2`).
pub const SSE_DONE: &str = "data: [DONE]\n\n";
/// `PENDING_COMPLETION_FLUSH_MS` (`stream.js:31`).
pub const PENDING_COMPLETION_FLUSH_MS: i64 = 3000;
/// `STREAM_STALL_TIMEOUT_MS` default (`runtimeConfig.js:55`).
pub const STREAM_STALL_TIMEOUT_MS: i64 = 360 * 1000;
/// `STREAM_FIRST_CHUNK_TIMEOUT_MS` default (`runtimeConfig.js:58`).
pub const STREAM_FIRST_CHUNK_TIMEOUT_MS: i64 = 200 * 1000;

/// `STREAM_MODE` (`stream.js:23-26`).
pub const STREAM_MODE_TRANSLATE: &str = "translate";
pub const STREAM_MODE_PASSTHROUGH: &str = "passthrough";

/// `SSE_HEADERS` (`sseConstants.js:4-8`).
pub fn sse_headers() -> Value {
    json!({"Content-Type": "text/event-stream", "Cache-Control": "no-cache", "Connection": "keep-alive"})
}

/// `SSE_HEADERS_NO_BUFFER` (`sseConstants.js:11-15`).
pub fn sse_headers_no_buffer() -> Value {
    json!({"Content-Type": "text/event-stream", "Cache-Control": "no-cache", "X-Accel-Buffering": "no"})
}

/// `SSE_HEADERS_CORS` (`sseConstants.js:18-23`).
pub fn sse_headers_cors() -> Value {
    json!({"Content-Type": "text/event-stream", "Cache-Control": "no-cache", "Connection": "keep-alive", "Access-Control-Allow-Origin": "*"})
}

/// Live SSE transform stream (`createSSEStream`, stream.js:47):
/// buffers partial lines, parses `data:` frames, translates
/// claude<->openai chunks via the translate crate (other format
/// pairs / passthrough emit verbatim), tracks usage + tool-call ids,
/// and emits `[DONE]` on finish for OpenAI-shaped targets.
pub struct SseStream {
    pub mode: String,
    pub target_format: Option<String>,
    pub source_format: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    buffer: String,
    pub usage: Option<Value>,
    translate_state: Value,
    finished: bool,
}

impl SseStream {
    pub fn new(options: &Value) -> Self {
        let s = |k: &str| options.get(k).and_then(Value::as_str).map(str::to_string);
        Self {
            mode: s("mode").unwrap_or_else(|| STREAM_MODE_TRANSLATE.to_string()),
            target_format: s("targetFormat"),
            source_format: s("sourceFormat"),
            provider: s("provider"),
            model: s("model"),
            buffer: String::new(),
            usage: None,
            translate_state: json!({}),
            finished: false,
        }
    }

    fn translate_chunk(&mut self, chunk: &Value) -> Vec<Value> {
        if self.mode == STREAM_MODE_PASSTHROUGH {
            return vec![chunk.clone()];
        }
        let (src, tgt) = (
            self.source_format.as_deref().unwrap_or(""),
            self.target_format.as_deref().unwrap_or(""),
        );
        if src.is_empty() || tgt.is_empty() || src == tgt {
            return vec![chunk.clone()];
        }
        let entropy = json!({"now": now_ms()});
        let result = match (src, tgt) {
            ("claude", "openai") => {
                openproxy_translate::claude::claude_to_openai_response::claude_to_open_ai_response(
                    chunk,
                    &self.translate_state,
                    &entropy,
                )
            }
            ("openai", "claude") => {
                openproxy_translate::openai::openai_to_claude_response::openai_to_claude_response(
                    chunk,
                    &self.translate_state,
                    &entropy,
                )
            }
            _ => return vec![chunk.clone()],
        };
        match result {
            Ok(out) => {
                if let Some(st) = out.get("state") {
                    self.translate_state = st.clone();
                }
                match out.get("response") {
                    Some(Value::Array(items)) => items.clone(),
                    Some(Value::Null) | None => Vec::new(),
                    Some(v) => vec![v.clone()],
                }
            }
            Err(_) => Vec::new(),
        }
    }

    /// Feed raw upstream text; returns complete SSE frames to emit.
    pub fn push(&mut self, text: &str) -> Vec<String> {
        self.buffer.push_str(text);
        let mut frames = Vec::new();
        while let Some(idx) = self.buffer.find('\n') {
            let line: String = self.buffer.drain(..=idx).collect();
            let line = line.trim_end_matches(['\r', '\n']);
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                if !self.finished {
                    self.finished = true;
                    frames.push(SSE_DONE.to_string());
                }
                continue;
            }
            let Ok(chunk) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if let Some(u) = chunk.get("usage").filter(|u| u.is_object()) {
                self.usage = Some(u.clone());
            }
            for out in self.translate_chunk(&chunk) {
                if let Some(u) = out.get("usage").filter(|u| u.is_object()) {
                    self.usage = Some(u.clone());
                }
                frames.push(format!(
                    "data: {}\n\n",
                    serde_json::to_string(&out).unwrap_or_else(|_| "null".to_string())
                ));
            }
        }
        frames
    }

    /// Flush: emit `[DONE]` if not already sent (OpenAI targets and
    /// passthrough; Claude targets end on message_stop, no sentinel).
    pub fn finish(&mut self) -> Vec<String> {
        let mut frames = Vec::new();
        if !self.buffer.trim().is_empty() {
            let rest = std::mem::take(&mut self.buffer);
            frames.extend(self.push(&format!("{rest}\n")));
        }
        if !self.finished && self.target_format.as_deref() != Some("claude") {
            self.finished = true;
            frames.push(SSE_DONE.to_string());
        }
        frames
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn descriptor(stream: &SseStream) -> Value {
    json!({
        "mode": stream.mode,
        "targetFormat": stream.target_format,
        "sourceFormat": stream.source_format,
        "provider": stream.provider,
        "model": stream.model,
        "headers": sse_headers(),
    })
}

/// `createSSEStream(options)` — typed constructor.
pub fn create_sse_stream_typed(options: &Value) -> SseStream {
    SseStream::new(options)
}

/// `createSSEStream` — descriptor form (legacy Value signature);
/// use [`create_sse_stream_typed`] for the live stream.
pub fn create_sse_stream(options: Value) -> Result<Value, String> {
    Ok(descriptor(&SseStream::new(&options)))
}

/// `createSSETransformStreamWithLogger(...)` (stream.js:593):
/// translate mode. Options object or positional-ish fields.
pub fn create_sse_transform_stream_with_logger(options: Value) -> Result<Value, String> {
    let mut opts = options;
    if let Some(o) = opts.as_object_mut() {
        o.insert("mode".into(), json!(STREAM_MODE_TRANSLATE));
    }
    Ok(descriptor(&SseStream::new(&opts)))
}
pub fn create_sse_transform_stream_typed(options: &Value) -> SseStream {
    let mut opts = options.clone();
    if let Some(o) = opts.as_object_mut() {
        o.insert("mode".into(), json!(STREAM_MODE_TRANSLATE));
    }
    SseStream::new(&opts)
}

/// `createPassthroughStreamWithLogger(...)` (stream.js:611).
pub fn create_passthrough_stream_with_logger(options: Value) -> Result<Value, String> {
    let mut opts = options;
    if let Some(o) = opts.as_object_mut() {
        o.insert("mode".into(), json!(STREAM_MODE_PASSTHROUGH));
    }
    Ok(descriptor(&SseStream::new(&opts)))
}
pub fn create_passthrough_stream_typed(options: &Value) -> SseStream {
    let mut opts = options.clone();
    if let Some(o) = opts.as_object_mut() {
        o.insert("mode".into(), json!(STREAM_MODE_PASSTHROUGH));
    }
    SseStream::new(&opts)
}
