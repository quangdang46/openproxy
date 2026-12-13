//! Pure cores ported from
//! `src/app/api/tunnel/tailscale-enable/route.js` (catch body);
//! `enableTailscale()` (manager.js) runs via `crate::tailscale` fns.

use serde_json::{Value, json};

/// Catch body (`route.js:16`).
pub fn error_body(message: &str) -> (u16, Value) {
    (500, json!({"error": message}))
}

/// POST handler (`route.js:8-18`, `manager.js:24-106`). ponytail: the
/// DB settings write (`tailscaleEnabled`/`tailscaleUrl`) and the
/// tunnel-monitor reconfigure need DB/app handles this crate does not
/// hold — the outcome JSON is returned without persisting them.
/// The sudo password comes from the request body when present.
pub async fn post() -> Result<Value, String> {
    enable_with_password("").await
}

/// Request-carrying variant: optional `{sudoPassword}` body.
pub async fn post_with_request(request: Value) -> Result<Value, String> {
    let password = request
        .get("sudoPassword")
        .and_then(Value::as_str)
        .unwrap_or("");
    enable_with_password(password).await
}

async fn enable_with_password(password: &str) -> Result<Value, String> {
    crate::tailscale::set_spawn_in_progress(true);
    crate::tailscale::set_cancelled(false);
    crate::tailscale::set_active_local_port(20128);
    let outcome = enable_inner(password).await;
    crate::tailscale::set_spawn_in_progress(false);
    outcome
}

fn throw_if_cancelled() -> Result<(), String> {
    if crate::tailscale::svc_cancelled() {
        Err("tailscale cancelled".to_string())
    } else {
        Ok(())
    }
}

async fn enable_inner(password: &str) -> Result<Value, String> {
    crate::tailscale::start_daemon_with_password(json!(password)).await?;
    throw_if_cancelled()?;

    if !crate::tailscale::logged_in_strict() {
        let login = crate::tailscale::login_up(None)?;
        if let Some(url) = login.get("authUrl").and_then(Value::as_str) {
            return Ok(json!({"success": false, "needsLogin": true, "authUrl": url}));
        }
    }
    throw_if_cancelled()?;

    crate::tailscale::stop_funnel_reset();
    let funnel = match crate::tailscale::start_funnel(json!({"port": 20128})).await {
        Ok(v) => v,
        Err(e) => {
            if !regex::Regex::new(
                r"(?i)NoState|unexpected state|not logged in|Logged ?out|NeedsLogin",
            )
            .unwrap()
            .is_match(&e)
            {
                return Err(e);
            }
            let login = crate::tailscale::login_up(None)?;
            if let Some(url) = login.get("authUrl").and_then(Value::as_str) {
                return Ok(json!({"success": false, "needsLogin": true, "authUrl": url}));
            }
            return Err(e);
        }
    };
    throw_if_cancelled()?;

    if funnel.get("funnelNotEnabled").and_then(Value::as_bool) == Some(true) {
        return Ok(json!({
            "success": false,
            "funnelNotEnabled": true,
            "enableUrl": funnel.get("enableUrl").cloned().unwrap_or(Value::Null),
        }));
    }

    if !crate::tailscale::logged_in_strict() || !crate::tailscale::funnel_running_strict() {
        crate::tailscale::stop_funnel_reset();
        return Ok(json!({
            "success": false,
            "error": "Tailscale not connected. Device may have been removed. Please re-login.",
        }));
    }

    let tunnel_url = funnel
        .get("tunnelUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if let Some(host) = tunnel_url
        .strip_prefix("https://")
        .or_else(|| tunnel_url.strip_prefix("http://"))
        .map(|r| r.split('/').next().unwrap_or(r))
    {
        crate::tailscale::provision_cert(host);
    }

    // Health verify is non-fatal: timeout falls through to success.
    let _ = crate::tailscale::wait_for_health(json!({
        "url": tunnel_url,
        "timeoutMs": crate::tailscale::HEALTH_ENABLE_TIMEOUT_MS,
    }))
    .await;

    Ok(json!({"success": true, "tunnelUrl": tunnel_url}))
}
