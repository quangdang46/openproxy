//! Pure core ported from `src/app/api/headroom/stop/route.js`
//! (stopped → HTTP status mapping); stopping the proxy (process
//! IO) stays JS.

use serde_json::{Value, json};

/// `result.stopped ? 200 : 409` (`route.js:8`).
pub fn stop_status(result: &Value) -> u16 {
    if result.get("stopped") == Some(&Value::Bool(true)) {
        200
    } else {
        409
    }
}

/// Error envelope `{error, code: code || null}` (`route.js:11`).
pub fn error_envelope(message: &str, code: Option<&str>) -> Value {
    json!({"error": message, "code": code})
}

/// POST handler — IO; stays JS.
#[deprecated(
    note = "server-wired: crates/server/src/misc2_routes.rs headroom_stop_post implements process stop"
)]
pub async fn post() -> Result<Value, String> {
    Err("server-wired: crates/server implements POST /api/headroom/stop".to_string())
}
