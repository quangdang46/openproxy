//! Pure cores ported from
//! `src/app/api/tunnel/tailscale-disable/route.js` (catch body);
//! `disableTailscale()` runs via `crate::tailscale` fns.

use serde_json::{Value, json};

/// Catch body (`route.js:14`).
pub fn error_body(message: &str) -> (u16, Value) {
    (500, json!({"error": message}))
}

/// POST handler (`route.js:8-16`, `manager.js:108-114`). ponytail: the
/// DB settings write (`tailscaleEnabled=false`) and the tunnel-monitor
/// reconfigure need DB/app handles this crate does not hold.
pub async fn post() -> Result<Value, String> {
    let mut out = String::new();
    crate::tailscale::disable_tailscale(&mut out).await
}
