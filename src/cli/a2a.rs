//! `openproxy a2a *` — A2A (Agent-to-Agent) protocol surface.
//!
//! Backed by `src/server/api/a2a.rs`:
//!   * `GET  /api/a2a/agent-card`        — Agent Card (public discovery doc)
//!   * `POST /api/a2a/tasks/send`        — create + dispatch a task
//!   * `GET  /api/a2a/tasks/{id}`        — task status/result
//!   * `POST /api/a2a/tasks/{id}/cancel` — cancel a task
//!
//! Task endpoints are admin-gated server-side; the runtime client already
//! sends the management API key / dashboard auth headers.

use clap::Subcommand;
use serde_json::{json, Value};

use crate::cli::config::ResolvedConfig;
use crate::cli::output::{emit_error, emit_robot, humanln, OutputCtx};
use crate::cli::runtime::{require_runtime, rt_error_to_exit, Runtime};

#[derive(Debug, Clone, Subcommand)]
pub enum A2aCmd {
    /// Fetch the Agent Card (capabilities, skills, endpoints).
    /// `GET /api/a2a/agent-card` — public, no auth required server-side.
    AgentCard,
    /// A2A task operations.
    Tasks {
        #[command(subcommand)]
        cmd: TasksCmd,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum TasksCmd {
    /// Send a task. The message text is matched against the server's skill
    /// handlers (`provider_management`, `key_management`, `model_routing`,
    /// `proxy_management`, `health_monitoring`); pass `--skill` to pin one
    /// via `metadata.skillId`, otherwise the generic handler runs.
    Send {
        /// Task message text (sent as a single text part, role `user`).
        #[arg(long)]
        text: String,
        /// Optional skill id recorded in `metadata.skillId`.
        #[arg(long)]
        skill: Option<String>,
        /// Caller-chosen task id. A random UUID is generated when omitted.
        #[arg(long)]
        id: Option<String>,
        /// A2A session id for grouping related tasks.
        #[arg(long)]
        session: Option<String>,
    },
    /// Get a task's state, result parts, and error by id.
    Get {
        /// Task id returned by `a2a tasks send`.
        id: String,
    },
    /// Mark a task canceled. Returns the updated task.
    Cancel {
        /// Task id returned by `a2a tasks send`.
        id: String,
    },
}

pub async fn run(cmd: A2aCmd, cfg: &ResolvedConfig, ctx: OutputCtx) -> anyhow::Result<i32> {
    let rt = match require_runtime(cfg).await {
        Ok(rt) => rt,
        Err(e) => return rt_error_to_exit(ctx, e),
    };
    match cmd {
        A2aCmd::AgentCard => run_agent_card(&rt, ctx).await,
        A2aCmd::Tasks { cmd } => match cmd {
            TasksCmd::Send {
                text,
                skill,
                id,
                session,
            } => run_send(&rt, ctx, text, skill, id, session).await,
            TasksCmd::Get { id } => run_get(&rt, ctx, id).await,
            TasksCmd::Cancel { id } => run_cancel(&rt, ctx, id).await,
        },
    }
}

async fn run_agent_card(rt: &Runtime, ctx: OutputCtx) -> anyhow::Result<i32> {
    match rt.get_json("/api/a2a/agent-card").await {
        Ok(card) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.a2a.agent-card", card)?;
            } else {
                humanln(ctx, serde_json::to_string_pretty(&card).unwrap_or_default());
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_send(
    rt: &Runtime,
    ctx: OutputCtx,
    text: String,
    skill: Option<String>,
    id: Option<String>,
    session: Option<String>,
) -> anyhow::Result<i32> {
    if text.trim().is_empty() {
        return Ok(emit_error(ctx, "validation", "--text must not be empty")?);
    }
    let task_id = id.unwrap_or_else(new_task_id);
    let mut body = json!({
        "id": task_id,
        "message": {
            "role": "user",
            "parts": [{ "type": "text", "text": text }],
        },
    });
    if let Some(session) = session {
        body["sessionId"] = json!(session);
    }
    if let Some(skill) = skill {
        body["metadata"] = json!({ "skillId": skill });
    }
    match rt.post_json("/api/a2a/tasks/send", &body).await {
        Ok(task) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.a2a.tasks.send", task)?;
            } else {
                let state = task.get("state").and_then(Value::as_str).unwrap_or("?");
                let id = task.get("id").and_then(Value::as_str).unwrap_or("?");
                humanln(ctx, format!("task {id}: {state}"));
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_get(rt: &Runtime, ctx: OutputCtx, id: String) -> anyhow::Result<i32> {
    let path = format!("/api/a2a/tasks/{}", urlencoding(&id));
    match rt.get_json(&path).await {
        Ok(task) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.a2a.tasks.get", task)?;
            } else {
                humanln(ctx, serde_json::to_string_pretty(&task).unwrap_or_default());
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_cancel(rt: &Runtime, ctx: OutputCtx, id: String) -> anyhow::Result<i32> {
    let path = format!("/api/a2a/tasks/{}/cancel", urlencoding(&id));
    match rt.post_empty(&path).await {
        Ok(task) => {
            if ctx.is_robot() {
                emit_robot("openproxy.v1.a2a.tasks.cancel", task)?;
            } else {
                let state = task.get("state").and_then(Value::as_str).unwrap_or("?");
                humanln(ctx, format!("task {id}: {state}"));
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

fn new_task_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn urlencoding(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for b in segment.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urlencoding_leaves_safe_chars() {
        assert_eq!(urlencoding("task-123_abc"), "task-123_abc");
        assert_eq!(urlencoding("a/b c"), "a%2Fb%20c");
    }
}
