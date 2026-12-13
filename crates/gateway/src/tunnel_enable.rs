//! Pure cores ported from `src/app/api/tunnel/enable/route.js`
//! (catch body + the DNS-warmup delay constant);
//! `enableTunnel()`, the monitor reconfigure and the 8s wait stay JS.

use serde_json::{Value, json};
/// `DNS_WARMUP_DELAY_MS` (`route.js:6`).
pub const DNS_WARMUP_DELAY_MS: i64 = 8000;

/// Catch body (`route.js:19`).
pub fn error_body(message: &str) -> (u16, Value) {
    (500, json!({"error": message}))
}

/// POST handler — IO; stays JS.
#[deprecated(
    note = "server-wired: crates/server/src/tunnel_routes.rs enable_post implements POST /api/tunnel/enable"
)]
pub async fn post() -> Result<Value, String> {
    Err("server-wired: crates/server implements POST /api/tunnel/enable".to_string())
}
