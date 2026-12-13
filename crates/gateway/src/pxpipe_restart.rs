//! Pure cores ported from `src/app/api/pxpipe/restart/route.js`
//! (catch body only — success is the live status passthrough);
//! the server restarts the native sidecar (`pxpipe_routes::restart_post`).

use serde_json::{Value, json};

/// Catch body (`route.js:14`): `error.code || null`.
pub fn error_body(message: &str, code: Option<&str>) -> (u16, Value) {
    (
        500,
        json!({"error": message, "code": code.map(|c| json!(c)).unwrap_or(Value::Null)}),
    )
}

/// POST handler — context-free; the server route
/// (`pxpipe_routes::restart_post`) stops+starts the native sidecar.
pub async fn post() -> Result<Value, String> {
    Err("pxpipe restart is implemented in the server (POST /api/pxpipe/restart via native sidecar); this context-free core has no data dir".to_string())
}
