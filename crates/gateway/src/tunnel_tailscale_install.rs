//! Pure cores ported from
//! `src/app/api/tunnel/tailscale-install/route.js` (password
//! requirement verdict, missing-sudo rejection, install SSE
//! framing + done/error data). The POST handler streams progress
//! events over an SSE response this crate cannot construct, so it
//! stays unwired. `sse_frame`/`done_data` mirror the `rust/tailscale`
//! crate install shaping.

use serde_json::{Value, json};
/// Password gate (`route.js:18-27`): needed when not Windows and
/// no brew; the resolved sudo password (parameter) must be
/// non-blank after trim.
pub fn sudo_gate(is_windows: bool, is_brew: bool, sudo_password: &str) -> Result<(), (u16, Value)> {
    let needs_password = !is_windows && !is_brew;
    if needs_password && sudo_password.trim().is_empty() {
        return Err((400, json!({"error": "Sudo password is required"})));
    }
    Ok(())
}

/// Install-route SSE framing (`route.js:38`).
pub fn sse_frame(event: &str, data: &Value) -> String {
    format!(
        "event: {event}\ndata: {}\n\n",
        serde_json::to_string(data).unwrap_or_else(|_| "null".to_string())
    )
}

/// Progress event data (`route.js:50`).
pub fn progress_data(message: &str) -> Value {
    json!({"message": message})
}

/// Done event data (`route.js:52`): `result?.authUrl || null`
/// (empty string also collapses to null via JS `||`).
pub fn done_data(auth_url: Option<&str>) -> Value {
    json!({"success": true, "authUrl": auth_url.filter(|u| !u.is_empty()).map(|u| json!(u)).unwrap_or(Value::Null)})
}

/// Error event data (`route.js:56-60`): incorrect-password
/// messages collapse to `"Wrong sudo password"`.
pub fn error_data(message: &str) -> Value {
    let error = if message.contains("incorrect password") || message.contains("Sorry") {
        "Wrong sudo password"
    } else {
        message
    };
    json!({"error": error})
}

/// POST handler — unwired: the route streams install progress as an
/// SSE `Response` (`route.js:32-69`), which this crate cannot build.
/// `crate::tailscale::install_tailscale` covers the non-streaming core
/// for a future wired handler.
#[deprecated(
    note = "server-wired: crates/server/src/tunnel_routes.rs tailscale_install_post implements POST /api/tunnel/tailscale-install"
)]
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements POST /api/tunnel/tailscale-install".to_string())
}
