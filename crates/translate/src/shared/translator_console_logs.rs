#![forbid(unsafe_code)]

//! Translator console-logs route envelopes plus the GET/DELETE
//! handlers over the process-wide console-log capture buffer (JS
//! `src/lib/consoleLogBuffer.js`: `initConsoleLogCapture` installs
//! a global capture; `getConsoleLogs` / `clearConsoleLogs` read and
//! clear it). `push_log` is the capture-hook entry point; the
//! buffer is injectable for tests via `get_from` / `delete_from`.

use serde_json::{Value, json};
use std::sync::{Mutex, OnceLock};

/// The console-log capture buffer: an append-only list of captured
/// log entries.
pub struct ConsoleLogBuffer {
    logs: Mutex<Vec<Value>>,
}

impl ConsoleLogBuffer {
    pub fn new() -> Self {
        Self {
            logs: Mutex::new(Vec::new()),
        }
    }

    /// Append one captured console entry.
    pub fn push(&self, entry: Value) {
        self.logs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(entry);
    }

    /// Snapshot of the captured entries, in capture order.
    pub fn logs(&self) -> Vec<Value> {
        self.logs.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Clear the buffer.
    pub fn clear(&self) {
        self.logs.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }
}

impl Default for ConsoleLogBuffer {
    fn default() -> Self {
        Self::new()
    }
}

static GLOBAL_LOG_BUFFER: OnceLock<ConsoleLogBuffer> = OnceLock::new();

/// The process-wide capture buffer.
pub fn global_log_buffer() -> &'static ConsoleLogBuffer {
    GLOBAL_LOG_BUFFER.get_or_init(ConsoleLogBuffer::new)
}

/// Append one captured console entry to the global buffer (called
/// by the console-capture hook).
pub fn push_log(entry: Value) {
    global_log_buffer().push(entry);
}

/// GET envelope over an injected buffer (`route.js:9`).
pub fn get_from(buffer: &ConsoleLogBuffer) -> Value {
    get_envelope(&Value::Array(buffer.logs()))
}

/// DELETE over an injected buffer (`route.js:19`): clears and
/// returns the success envelope.
pub fn delete_from(buffer: &ConsoleLogBuffer) -> Value {
    buffer.clear();
    delete_envelope()
}

/// GET success envelope (`route.js:9`).
pub fn get_envelope(logs: &Value) -> Value {
    json!({"success": true, "logs": logs})
}

/// DELETE success envelope (`route.js:19`).
pub fn delete_envelope() -> Value {
    json!({"success": true})
}

/// GET handler (`route.js:7-15`): the global capture buffer.
pub async fn get() -> Result<Value, String> {
    Ok(get_from(global_log_buffer()))
}

/// DELETE handler (`route.js:17-24`): clears the global buffer.
pub async fn delete() -> Result<Value, String> {
    Ok(delete_from(global_log_buffer()))
}
