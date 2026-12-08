//! `openproxy headroom *` — Headroom proxy lifecycle + compression extras.
//!
//! Backed by `src/server/api/headroom.rs`:
//!   * `GET  /api/headroom/status`   — running state, URL, version, extras
//!   * `POST /api/headroom/start`    — spawn the headroom-ai proxy
//!   * `POST /api/headroom/stop`     — stop a proxy we manage
//!   * `POST /api/headroom/restart`  — stop + start
//!   * `GET  /api/headroom/extras`   — installed extras (`code`, `ml`);
//!     `?log=1` returns the pip install log
//!   * `POST   /api/headroom/extras` — `pip install headroom-ai[proxy,<extras>]`
//!   * `DELETE /api/headroom/extras` — uninstall the extras' marker packages
//!
//! The same-origin dashboard proxy (`/api/headroom/proxy/{*path}`) is
//! intentionally not exposed — agents should talk to the management API.

use clap::Subcommand;
use serde_json::{json, Value};

use crate::cli::config::ResolvedConfig;
use crate::cli::output::{emit_error, emit_robot, humanln, OutputCtx};
use crate::cli::runtime::{require_runtime, rt_error_to_exit, Runtime};

/// Compression extras the server accepts (`HEADROOM_EXTRAS` in
/// `src/server/api/headroom.rs`).
const VALID_EXTRAS: &[&str] = &["code", "ml"];

#[derive(Debug, Clone, Subcommand)]
pub enum HeadroomCmd {
    /// Show headroom proxy status (running, url, version, extras).
    Status,
    /// Start the headroom-ai proxy (respects code-aware/kompress settings).
    Start,
    /// Stop the managed headroom proxy.
    Stop,
    /// Restart the managed headroom proxy.
    Restart,
    /// Compression extras (`code`, `ml`) management.
    Extras {
        #[command(subcommand)]
        cmd: ExtrasCmd,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum ExtrasCmd {
    /// List installed extras and the pip install log tail.
    List {
        /// Also print the install log.
        #[arg(long)]
        log: bool,
    },
    /// Install extras via `pip install headroom-ai[proxy,<extras>]`.
    /// Can take a while — the server runs pip synchronously.
    Install {
        /// Extras to install; repeatable. Valid: code, ml.
        #[arg(long = "extra", value_parser = parse_extra)]
        extras: Vec<String>,
    },
    /// Uninstall extras (removes their marker packages).
    Remove {
        /// Extras to remove; repeatable. Valid: code, ml.
        #[arg(long = "extra", value_parser = parse_extra)]
        extras: Vec<String>,
    },
}

fn parse_extra(s: &str) -> Result<String, String> {
    if VALID_EXTRAS.contains(&s) {
        Ok(s.to_string())
    } else {
        Err(format!(
            "invalid extra '{s}' (valid: {})",
            VALID_EXTRAS.join(", ")
        ))
    }
}

pub async fn run(cmd: HeadroomCmd, cfg: &ResolvedConfig, ctx: OutputCtx) -> anyhow::Result<i32> {
    let rt = match require_runtime(cfg).await {
        Ok(rt) => rt,
        Err(e) => return rt_error_to_exit(ctx, e),
    };
    match cmd {
        HeadroomCmd::Status => run_status(&rt, ctx).await,
        HeadroomCmd::Start => run_action(&rt, ctx, "/api/headroom/start", "start").await,
        HeadroomCmd::Stop => run_action(&rt, ctx, "/api/headroom/stop", "stop").await,
        HeadroomCmd::Restart => run_action(&rt, ctx, "/api/headroom/restart", "restart").await,
        HeadroomCmd::Extras { cmd } => match cmd {
            ExtrasCmd::List { log } => run_extras_list(&rt, ctx, log).await,
            ExtrasCmd::Install { extras } => {
                if extras.is_empty() {
                    return Ok(emit_error(
                        ctx,
                        "validation",
                        "at least one --extra is required",
                    )?);
                }
                run_extras_install(&rt, ctx, extras).await
            }
            ExtrasCmd::Remove { extras } => {
                if extras.is_empty() {
                    return Ok(emit_error(
                        ctx,
                        "validation",
                        "at least one --extra is required",
                    )?);
                }
                run_extras_remove(&rt, ctx, extras).await
            }
        },
    }
}

async fn run_status(rt: &Runtime, ctx: OutputCtx) -> anyhow::Result<i32> {
    match rt.get_json("/api/headroom/status").await {
        Ok(status) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.headroom.status", status)?;
            } else {
                let get = |k: &str| {
                    status
                        .get(k)
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "?".into())
                };
                humanln(
                    ctx,
                    format!(
                        "installed: {}\nrunning: {}\nurl: {}\ncanStart: {}\nmanagedPid: {}",
                        get("installed"),
                        get("running"),
                        get("url"),
                        get("canStart"),
                        get("managedPid"),
                    ),
                );
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_action(rt: &Runtime, ctx: OutputCtx, path: &str, action: &str) -> anyhow::Result<i32> {
    match rt.post_empty(path).await {
        Ok(resp) => {
            if ctx.is_robot() {
                emit_robot(&format!("openproxy.v1.headroom.{action}"), resp)?;
            } else {
                humanln(ctx, format!("headroom {action}: ok"));
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_extras_list(rt: &Runtime, ctx: OutputCtx, log: bool) -> anyhow::Result<i32> {
    let path = if log {
        "/api/headroom/extras?log=1".to_string()
    } else {
        "/api/headroom/extras".to_string()
    };
    match rt.get_json(&path).await {
        Ok(resp) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.headroom.extras.list", resp)?;
            } else {
                humanln(ctx, serde_json::to_string_pretty(&resp).unwrap_or_default());
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_extras_install(
    rt: &Runtime,
    ctx: OutputCtx,
    extras: Vec<String>,
) -> anyhow::Result<i32> {
    let body = json!({ "extras": extras });
    // pip install can take minutes — give it a generous timeout.
    match rt
        .post_json_with_timeout(
            "/api/headroom/extras",
            &body,
            std::time::Duration::from_secs(600),
        )
        .await
    {
        Ok(resp) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.headroom.extras.install", resp)?;
            } else {
                let success = resp
                    .get("success")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                humanln(
                    ctx,
                    format!("extras install: {}", if success { "ok" } else { "failed" }),
                );
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_extras_remove(
    rt: &Runtime,
    ctx: OutputCtx,
    extras: Vec<String>,
) -> anyhow::Result<i32> {
    let body = json!({ "extras": extras });
    match rt.delete_json_body("/api/headroom/extras", &body).await {
        Ok(resp) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.headroom.extras.remove", resp)?;
            } else {
                humanln(ctx, "extras removed");
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_extra_accepts_valid() {
        assert_eq!(parse_extra("code").unwrap(), "code");
        assert_eq!(parse_extra("ml").unwrap(), "ml");
    }

    #[test]
    fn parse_extra_rejects_invalid() {
        assert!(parse_extra("vision").is_err());
        assert!(parse_extra("").is_err());
    }
}
