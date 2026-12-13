//! Pure cache/shaping cores ported from
//! `src/app/api/tunnel/status/route.js` (3s probe cache TTL,
//! download passthrough); probes stay JS.

use serde_json::{Map, Value, json};

/// `STATUS_CACHE_TTL_MS = 3000` (`route.js:4`).
pub const STATUS_CACHE_TTL_MS: i64 = 3000;

/// Cache verdict (`route.js:13`): stale when empty or
/// `now - fetchedAt >= TTL` (JS `Date.now()` injected as `now_ms`).
pub fn cache_stale(fetched_at_ms: Option<i64>, now_ms: i64) -> bool {
    match fetched_at_ms {
        None => true,
        Some(at) => now_ms - at >= STATUS_CACHE_TTL_MS,
    }
}

/// `{...probes, download}` overlay (`route.js:19`): download is
/// always live and merged last.
pub fn status_body(probes: &Value, download: &Value) -> Value {
    let mut out = match probes.as_object() {
        Some(o) => o.clone(),
        None => Map::new(),
    };
    out.insert("download".to_string(), download.clone());
    let _ = json!(null);
    Value::Object(out)
}

/// GET handler — IO; stays JS.
#[deprecated(
    note = "server-wired: crates/server/src/tunnel_routes.rs status_get implements GET /api/tunnel/status"
)]
pub async fn get() -> Result<Value, String> {
    Err("server-wired: crates/server implements GET /api/tunnel/status".to_string())
}
