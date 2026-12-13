//! Pure cores ported from
//! `src/app/api/tunnel/disable/route.js` (catch body);
//! `disableTunnel()` and the monitor reconfigure stay JS.

use serde_json::{Value, json};
/// Catch body (`route.js:15`).
pub fn error_body(message: &str) -> (u16, Value) {
    (500, json!({"error": message}))
}

/// POST handler — IO; stays JS.
#[deprecated(
    note = "server-wired: crates/server/src/tunnel_routes.rs disable_post implements POST /api/tunnel/disable"
)]
pub async fn post() -> Result<Value, String> {
    Err("server-wired: crates/server implements POST /api/tunnel/disable".to_string())
}
