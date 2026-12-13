#![forbid(unsafe_code)]

//! Pure helper ported from `src/app/api/version/restart/route.js`
//! (`parsePortFromUrl`, same helper as headroom/start); the POST
//! handler (process IO) stays JS.

use serde_json::Value;

/// `parsePortFromUrl(url)` (`route.js:8`).
pub fn parse_port_from_url(url: &str) -> Option<i64> {
    let authority = url.split("://").nth(1).unwrap_or(url);
    let authority = authority.split(['/', '?', '#']).next().unwrap_or(authority);
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let port_str = if let Some(rest) = hostport.strip_prefix('[') {
        rest.split(']').nth(1)?.strip_prefix(':')?
    } else {
        hostport.rsplit_once(':').map(|(_, p)| p)?
    };
    let port: i64 = port_str.parse().ok()?;
    if port > 0 && port < 65536 {
        Some(port)
    } else {
        None
    }
}

/// Process-restart seam: schedule a restart of this process.
pub trait RestartRunner {
    /// Spawn the replacement process and schedule this one's exit.
    /// Returns a description of what was scheduled.
    fn schedule_restart(&self) -> Result<String, String>;
}

/// Real runner: re-exec `current_exe` with the same argv (detached),
/// then exit this process after 500ms (oracle shutdown route's
/// `setTimeout(() => process.exit(0), 500)` shape). Set
/// `OPENPROXY_DISABLE_RESTART=1` to refuse (tests/CI safety).
pub struct RealRestartRunner;

impl RestartRunner for RealRestartRunner {
    fn schedule_restart(&self) -> Result<String, String> {
        if std::env::var("OPENPROXY_DISABLE_RESTART").is_ok_and(|v| v == "1") {
            return Err("restart disabled by OPENPROXY_DISABLE_RESTART".to_string());
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let args: Vec<String> = std::env::args().skip(1).collect();
        std::process::Command::new(&exe)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("failed to spawn replacement process: {e}"))?;
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(500));
            std::process::exit(0);
        });
        Ok(format!("restart scheduled via {}", exe.display()))
    }
}

/// POST handler with an injected runner (tests).
pub async fn post_with(runner: &dyn RestartRunner) -> Result<Value, String> {
    match runner.schedule_restart() {
        Ok(detail) => Ok(serde_json::json!({
            "success": true,
            "message": "Restarting...",
            "detail": detail,
        })),
        Err(e) => Err(e),
    }
}

/// POST handler — real process restart (see [`RealRestartRunner`]).
pub async fn post() -> Result<Value, String> {
    post_with(&RealRestartRunner).await
}
