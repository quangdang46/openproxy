#![forbid(unsafe_code)]

//! Pure SSE framing ported from
//! `src/app/api/translator/console-logs/stream/route.js`
//! (`data: {json}\n\n` envelopes) plus the in-process buffer/fan-out.

use serde_json::{Value, json};

/// Init envelope, only when buffered logs are non-empty
/// (`route.js:27-29`): `None` → nothing enqueued.
pub fn init_frame(buffered: &[Value]) -> Option<String> {
    if buffered.is_empty() {
        return None;
    }
    Some(format!(
        "data: {}\n\n",
        compact(&json!({"type": "init", "logs": buffered}))
    ))
}

/// Single-line frame (`route.js:34`).
pub fn line_frame(line: &str) -> String {
    format!(
        "data: {}\n\n",
        compact(&json!({"type": "line", "line": line}))
    )
}

/// Batch frame, skipped for empty/non-array input (`route.js:41`).
pub fn lines_frame(lines: &Value) -> Option<String> {
    match lines.as_array() {
        Some(a) if !a.is_empty() => Some(format!(
            "data: {}\n\n",
            compact(&json!({"type": "lines", "lines": a}))
        )),
        _ => None,
    }
}

/// Clear frame (`route.js:50`).
pub fn clear_frame() -> String {
    format!("data: {}\n\n", compact(&json!({"type": "clear"})))
}

fn compact(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".to_string())
}

/// In-process console-log buffer + fan-out (oracle
/// `src/lib/consoleLogBuffer.js`): bounded ring of buffered lines,
/// subscribers receive every pushed line/clear. The server SSE route
/// can hold one of these; `get` below renders the initial frames.
#[derive(Default)]
pub struct ConsoleLogBuffer {
    inner: std::sync::Mutex<BufferInner>,
}

#[derive(Default)]
struct BufferInner {
    lines: Vec<Value>,
    subscribers: Vec<std::sync::mpsc::Sender<String>>,
}

/// Oracle buffer cap is large; keep the last 1000 lines.
pub const MAX_BUFFERED_LINES: usize = 1000;

impl ConsoleLogBuffer {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn push_line(&self, line: &str) {
        let frame = line_frame(line);
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.lines.push(json!(line));
        if g.lines.len() > MAX_BUFFERED_LINES {
            let excess = g.lines.len() - MAX_BUFFERED_LINES;
            g.lines.drain(..excess);
        }
        g.subscribers.retain(|tx| tx.send(frame.clone()).is_ok());
    }
    pub fn clear(&self) {
        let frame = clear_frame();
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.lines.clear();
        g.subscribers.retain(|tx| tx.send(frame.clone()).is_ok());
    }
    pub fn buffered(&self) -> Vec<Value> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .lines
            .clone()
    }
    /// Subscribe: returns (init frame if any, receiver of live frames).
    pub fn subscribe(&self) -> (Option<String>, std::sync::mpsc::Receiver<String>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let init = init_frame(&g.lines);
        g.subscribers.push(tx);
        (init, rx)
    }
}

/// Process-wide buffer (oracle module singleton).
pub fn global_buffer() -> &'static ConsoleLogBuffer {
    static BUF: std::sync::OnceLock<ConsoleLogBuffer> = std::sync::OnceLock::new();
    BUF.get_or_init(ConsoleLogBuffer::new)
}

/// SSE response headers (`route.js` Response init).
pub fn sse_headers() -> Value {
    json!({
        "Content-Type": "text/event-stream",
        "Cache-Control": "no-cache, no-transform",
        "Connection": "keep-alive",
        "X-Accel-Buffering": "no",
    })
}

/// GET handler (`route.js`): renders the stream's initial body —
/// init frame from buffered logs (request `buffered`/`logs` array if
/// supplied, else the global buffer), then any `events` the caller
/// queued (`{type:"line",line}` / `{type:"lines",lines}` /
/// `{type:"clear"}`), plus the 25s keepalive frame shape. Live
/// fan-out is [`ConsoleLogBuffer::subscribe`].
pub async fn get(request: Value) -> Result<Value, String> {
    let buffered: Vec<Value> = request
        .get("buffered")
        .or_else(|| request.get("logs"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_else(|| global_buffer().buffered());
    let mut frames: Vec<String> = Vec::new();
    if let Some(f) = init_frame(&buffered) {
        frames.push(f);
    }
    if let Some(events) = request.get("events").and_then(Value::as_array) {
        for ev in events {
            match ev.get("type").and_then(Value::as_str) {
                Some("line") => frames.push(line_frame(
                    ev.get("line").and_then(Value::as_str).unwrap_or_default(),
                )),
                Some("lines") => {
                    if let Some(f) = ev.get("lines").and_then(lines_frame) {
                        frames.push(f);
                    }
                }
                Some("clear") => frames.push(clear_frame()),
                _ => {}
            }
        }
    }
    Ok(json!({
        "status": 200,
        "headers": sse_headers(),
        "frames": frames,
        "body": frames.concat(),
        "keepaliveFrame": ": ping\n\n",
        "keepaliveMs": 25000,
    }))
}
