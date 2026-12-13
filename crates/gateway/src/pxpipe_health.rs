//! Pure cores ported from
//! `src/app/api/pxpipe/health/route.js` + the health-check result
//! shapes in `src/lib/pxpipe/service.js` (`runHealthCheck`
//! checklist); the server runs the native-binary health probe
//! (`pxpipe_routes::health_post`).

use serde_json::{Value, json};

/// Failed-check accumulator (`service.js:26`).
pub fn fail_body(checks: &[Value], error: &str) -> Value {
    json!({"healthy": false, "checks": checks, "error": error})
}

/// Successful health result (`service.js:48`).
pub fn healthy_body(checks: &[Value]) -> Value {
    json!({"healthy": true, "checks": checks, "error": null})
}

/// One checklist entry (`service.js:29,34,36,42,44`).
pub fn check(id: &str, label: &str, ok: bool, detail: Option<&str>) -> Value {
    json!({"id": id, "label": label, "ok": ok, "detail": detail.map(|d| json!(d)).unwrap_or(Value::Null)})
}

/// Route catch body (`route.js:11`).
pub fn error_body(error: &str) -> (u16, Value) {
    (500, json!({"healthy": false, "checks": [], "error": error}))
}

/// POST/GET handler — context-free; the server route
/// (`pxpipe_routes::health_post`) runs the native health probe.
pub async fn post() -> Result<Value, String> {
    Err("pxpipe health is implemented in the server (GET/POST /api/pxpipe/health via native-binary health probe); this context-free core has no data dir".to_string())
}
