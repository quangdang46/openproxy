//! Pure core ported from `src/app/api/headroom/status/route.js`
//! (settings URL fallback + response overlay); status probing
//! (network/process IO) stays JS.

use serde_json::{Map, Value, json};

/// `DEFAULT_HEADROOM_URL = process.env.HEADROOM_URL || "http://localhost:8787"`
/// (`detect.js:49`); the env value is a parameter.
pub const FALLBACK_HEADROOM_URL: &str = "http://localhost:8787";

/// `settings.headroomUrl || DEFAULT_HEADROOM_URL` (`route.js:10`):
/// any falsy setting falls back.
pub fn resolve_headroom_url(settings: &Value, env_url: Option<&str>) -> String {
    let from_settings = settings
        .get("headroomUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let from_env = env_url.filter(|s| !s.is_empty());
    from_settings
        .or(from_env)
        .unwrap_or(FALLBACK_HEADROOM_URL)
        .to_string()
}

/// `{...status, url, managedPid}` overlay (`route.js:13`).
pub fn overlay_status(status: &Value, url: &str, managed_pid: &Value) -> Value {
    let mut out = match status.as_object() {
        Some(o) => o.clone(),
        None => Map::new(),
    };
    out.insert("url".to_string(), json!(url));
    out.insert("managedPid".to_string(), managed_pid.clone());
    Value::Object(out)
}

/// GET handler — IO; stays JS.
#[deprecated(
    note = "server-wired: crates/server/src/misc2_routes.rs headroom_status_get implements the health probe"
)]
pub async fn get() -> Result<Value, String> {
    Err("server-wired: crates/server implements GET /api/headroom/status".to_string())
}
