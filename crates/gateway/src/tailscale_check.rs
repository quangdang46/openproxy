//! Pure cores ported from
//! `src/app/api/tunnel/tailscale-check/route.js` (probe constants
//! and GET response shaping); exec probes run via
//! `crate::tailscale` helpers.

use serde_json::{Value, json};

/// `PROBE_TIMEOUT_MS` (`route.js:10`).
pub const PROBE_TIMEOUT_MS: i64 = 1500;

/// GET response body (`route.js:50`): `daemonRunning` is the OR
/// of the two daemon probes; `loggedIn` only when running.
pub fn status_body(
    installed: bool,
    brew_available: bool,
    custom_daemon_running: bool,
    system_daemon_running: bool,
    logged_in_probe: bool,
    platform: &str,
    has_cached_password: bool,
) -> Value {
    let daemon_running = custom_daemon_running || system_daemon_running;
    json!({
        "installed": installed,
        "loggedIn": daemon_running && logged_in_probe,
        "platform": platform,
        "brewAvailable": brew_available,
        "daemonRunning": daemon_running,
        "customDaemonRunning": custom_daemon_running,
        "systemDaemonRunning": system_daemon_running,
        "hasCachedPassword": has_cached_password,
    })
}

/// Catch body (`route.js:52`).
pub fn error_body(message: &str) -> (u16, Value) {
    (500, json!({"error": message}))
}

/// GET handler (`route.js:29-53`). ponytail: probes run sequentially
/// (the JS runs them in parallel) and `hasCachedPassword` has no
/// credential cache in this crate — always false; wire the mitm
/// password cache when it lands here.
pub async fn get() -> Result<Value, String> {
    let installed = crate::tailscale::is_installed();
    let platform = crate::tailscale::platform_js();
    let brew_available = platform == "darwin" && crate::tailscale::has_brew();
    let custom_running = installed && crate::tailscale::custom_daemon_running();
    let system_running = installed && crate::tailscale::system_daemon_running();
    let daemon_running = custom_running || system_running;
    let logged_in = daemon_running && crate::tailscale::logged_in_probe();
    Ok(status_body(
        installed,
        brew_available,
        custom_running,
        system_running,
        logged_in,
        platform,
        false,
    ))
}
