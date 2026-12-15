//! Pure cores ported from
//! `open-sse/utils/streamHandler.js` (stall-timeout constant +
//! stream-status line shaping) plus live controllers.

use openproxy_core::upstream_body::BodyReadError;
use serde_json::{Value, json};

/// `STREAM_STALL_TIMEOUT_MS` default (`runtimeConfig.js:55`,
/// env-overridable in JS — the override is a call-site parameter).
pub const STREAM_STALL_TIMEOUT_MS: i64 = 360 * 1000;
/// Disconnect abort delay.
pub const DISCONNECT_ABORT_DELAY_MS: i64 = 500;

/// `${symbol} ${provider}/{model} · ${status} · ${durationMs}ms`
/// (`streamHandler.js:29` log-line core).
pub fn status_line(
    symbol: &str,
    provider: &str,
    model: &str,
    status: &str,
    duration_ms: i64,
) -> String {
    format!("{symbol} {provider}/{model} \u{00b7} {status} \u{00b7} {duration_ms}ms")
}

/// Disconnect callback: `(provider, duration_ms)`.
type OnDisconnect = Box<dyn Fn(&str, i64) + Send + Sync>;

/// Live stream controller (`createStreamController`,
/// streamHandler.js:19): abort flag with 500ms disconnect delay,
/// completion/error state, stall detection.
pub struct StreamController {
    pub provider: String,
    pub model: String,
    pub start_ms: i64,
    disconnected: std::sync::atomic::AtomicBool,
    aborted: std::sync::Arc<std::sync::atomic::AtomicBool>,
    completed: std::sync::atomic::AtomicBool,
    last_chunk_ms: std::sync::atomic::AtomicI64,
    on_disconnect: Option<OnDisconnect>,
}

impl StreamController {
    pub fn new(options: &Value) -> Self {
        let now = now_ms();
        Self {
            provider: options
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            model: options
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            start_ms: now,
            disconnected: std::sync::atomic::AtomicBool::new(false),
            aborted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            completed: std::sync::atomic::AtomicBool::new(false),
            last_chunk_ms: std::sync::atomic::AtomicI64::new(now),
            on_disconnect: None,
        }
    }
    pub fn with_on_disconnect(mut self, f: impl Fn(&str, i64) + Send + Sync + 'static) -> Self {
        self.on_disconnect = Some(Box::new(f));
        self
    }
    pub fn is_connected(&self) -> bool {
        !self.disconnected.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub fn is_aborted(&self) -> bool {
        self.aborted.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub fn duration_ms(&self) -> i64 {
        now_ms() - self.start_ms
    }
    /// `handleDisconnect(reason)`: idempotent; abort fires after
    /// [`DISCONNECT_ABORT_DELAY_MS`] on a detached thread.
    pub fn handle_disconnect(&self, reason: &str) {
        use std::sync::atomic::Ordering;
        if self.disconnected.swap(true, Ordering::SeqCst) {
            return;
        }
        let aborted = std::sync::Arc::clone(&self.aborted);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(
                DISCONNECT_ABORT_DELAY_MS as u64,
            ));
            aborted.store(true, Ordering::SeqCst);
        });
        if let Some(f) = &self.on_disconnect {
            f(reason, self.duration_ms());
        }
    }
    pub fn handle_complete(&self) {
        use std::sync::atomic::Ordering;
        if self.disconnected.swap(true, Ordering::SeqCst) {
            return;
        }
        self.completed.store(true, Ordering::SeqCst);
    }
    pub fn handle_error(&self, _error: &str) {
        self.handle_disconnect("error");
    }
    pub fn note_chunk(&self) {
        self.last_chunk_ms
            .store(now_ms(), std::sync::atomic::Ordering::SeqCst);
    }
    /// Stall check: no chunk for `stall_ms` while still connected.
    pub fn is_stalled(&self, stall_ms: i64) -> bool {
        self.is_connected()
            && now_ms() - self.last_chunk_ms.load(std::sync::atomic::Ordering::SeqCst) >= stall_ms
    }
    pub fn descriptor(&self) -> Value {
        json!({
            "provider": self.provider,
            "model": self.model,
            "startTime": self.start_ms,
            "connected": self.is_connected(),
            "aborted": self.is_aborted(),
            "stallTimeoutMs": STREAM_STALL_TIMEOUT_MS,
            "disconnectAbortDelayMs": DISCONNECT_ABORT_DELAY_MS,
        })
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `createStreamController(options)` — typed constructor.
pub fn create_stream_controller_typed(options: &Value) -> StreamController {
    StreamController::new(options)
}
/// Descriptor form (legacy Value signature).
pub fn create_stream_controller(options: Value) -> Result<Value, String> {
    Ok(StreamController::new(&options).descriptor())
}

/// Disconnect-aware stream wrapper (`createDisconnectAwareStream`):
/// forwards frames while connected; on disconnect, stops forwarding
/// and aborts the controller after the oracle delay.
pub struct DisconnectAwareStream {
    pub controller: StreamController,
    inner: crate::stream::SseStream,
}

impl DisconnectAwareStream {
    pub fn new(options: &Value) -> Self {
        Self {
            controller: StreamController::new(options),
            inner: crate::stream::SseStream::new(options),
        }
    }
    pub fn push(&mut self, text: &str) -> Result<Vec<String>, BodyReadError> {
        if !self.controller.is_connected() {
            return Ok(Vec::new());
        }
        self.controller.note_chunk();
        self.inner.push(text)
    }
    pub fn finish(&mut self) -> Result<Vec<String>, BodyReadError> {
        if !self.controller.is_connected() {
            return Ok(Vec::new());
        }
        let frames = self.inner.finish()?;
        self.controller.handle_complete();
        Ok(frames)
    }
    pub fn disconnect(&self, reason: &str) {
        self.controller.handle_disconnect(reason);
    }
}

pub fn create_disconnect_aware_stream_typed(options: &Value) -> DisconnectAwareStream {
    DisconnectAwareStream::new(options)
}
/// Descriptor form (legacy Value signature).
pub fn create_disconnect_aware_stream(options: Value) -> Result<Value, String> {
    Ok(DisconnectAwareStream::new(&options).controller.descriptor())
}
