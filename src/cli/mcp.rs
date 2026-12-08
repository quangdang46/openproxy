//! `openproxy mcp *` — MCP (Model Context Protocol) surface.
//!
//! Three distinct surfaces exist server-side:
//!
//! * **Plugin bridge** (`src/server/api/mcp.rs`): `/api/mcp/{plugin}/sse` and
//!   `/api/mcp/{plugin}/message` — SSE transport for plugin-hosted MCP
//!   servers spawned from `core::mcp::plugins` (built-ins plus entries in
//!   `${DATA_DIR}/mcp/customPlugins.json`).
//! * **Native MCP server** (`src/server/api/mcp_server.rs`):
//!   `/api/mcp-server/message` — stateless JSON-RPC endpoint answering
//!   `initialize`, `tools/list`, `tools/call` via
//!   `core::mcp::server::handle_mcp_request`.
//! * **Custom plugins**: persisted at `${DATA_DIR}/mcp/customPlugins.json`
//!   and validated against `ALLOWED_MCP_COMMANDS` on every load. There is no
//!   REST CRUD for this file, so `mcp plugins` operates on it directly with
//!   the same allowlist gate (`core::mcp::plugins::is_allowed_command`).

use clap::Subcommand;
use serde_json::{json, Value};

use crate::cli::config::ResolvedConfig;
use crate::cli::output::{emit_error, emit_robot, humanln, OutputCtx};
use crate::cli::runtime::{require_runtime, rt_error_to_exit, Runtime};
use crate::core::mcp::plugins::{
    custom_plugins_file, is_allowed_command, local_stdio_plugins, PluginDef,
};

#[derive(Debug, Clone, Subcommand)]
pub enum McpCmd {
    /// Raw JSON-RPC call against the native MCP server endpoint
    /// `POST /api/mcp-server/message`.
    Rpc {
        /// JSON-RPC payload. Either a full request object
        /// (`{"jsonrpc":"2.0","method":...,"params":...}`) or a bare method
        /// name with no params.
        payload: String,
    },
    /// Inspect the tools advertised by the native MCP server.
    Tools {
        #[command(subcommand)]
        cmd: ToolsCmd,
    },
    /// Manage MCP plugins: the built-in stdio catalog plus custom entries in
    /// `${DATA_DIR}/mcp/customPlugins.json`. `list` is local; `create` and
    /// `delete` write the custom-plugins file directly (there is no REST
    /// endpoint for it) using the same allowlist as the server.
    Plugins {
        #[command(subcommand)]
        cmd: PluginsCmd,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum ToolsCmd {
    /// `tools/list` — enumerate available tool names and descriptions.
    List,
    /// `tools/call` — invoke a tool by name with JSON arguments.
    Call {
        /// Tool name as returned by `mcp tools list`.
        name: String,
        /// JSON object of tool arguments (default `{}`).
        #[arg(long, default_value = "{}")]
        args: String,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum PluginsCmd {
    /// List built-in and custom plugins known to this data dir.
    List,
    /// Register a custom plugin. `spec` is a JSON `PluginDef` object
    /// (`name`, `command`, `args`, `title`, `description`, `toolNames`) —
    /// inline JSON or `@path/to/file.json`. `command` must be on the server
    /// allowlist (`npx`, `node`, `uvx`, `python`, `python3`, `bunx`, `bun`).
    Create {
        /// Plugin spec as inline JSON or `@path/to/file.json`.
        spec: String,
    },
    /// Remove a custom plugin by name. Built-in plugins cannot be removed.
    Delete {
        /// Plugin name.
        name: String,
    },
}

pub async fn run(cmd: McpCmd, cfg: &ResolvedConfig, ctx: OutputCtx) -> anyhow::Result<i32> {
    // Plugin catalog operations are local file ops — no running server needed.
    if let McpCmd::Plugins { cmd } = &cmd {
        return run_plugins_local(cmd.clone(), cfg, ctx);
    }
    let rt = match require_runtime(cfg).await {
        Ok(rt) => rt,
        Err(e) => return rt_error_to_exit(ctx, e),
    };
    match cmd {
        McpCmd::Rpc { payload } => run_rpc(&rt, ctx, &payload).await,
        McpCmd::Tools { cmd } => match cmd {
            ToolsCmd::List => run_tools_list(&rt, ctx).await,
            ToolsCmd::Call { name, args } => run_tools_call(&rt, ctx, &name, &args).await,
        },
        McpCmd::Plugins { .. } => unreachable!("handled above"),
    }
}

fn rpc_request(method: &str, params: Option<Value>) -> Value {
    let mut req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
    });
    if let Some(p) = params {
        req["params"] = p;
    }
    req
}

fn extract_result(resp: &Value) -> Value {
    if let Some(result) = resp.get("result") {
        return result.clone();
    }
    if let Some(err) = resp.get("error") {
        return json!({ "error": err });
    }
    resp.clone()
}

async fn run_rpc(rt: &Runtime, ctx: OutputCtx, payload: &str) -> anyhow::Result<i32> {
    let body: Value = if payload.trim_start().starts_with('{') {
        match serde_json::from_str(payload) {
            Ok(v) => v,
            Err(e) => {
                return Ok(emit_error(
                    ctx,
                    "validation",
                    &format!("invalid JSON: {e}"),
                )?)
            }
        }
    } else {
        rpc_request(payload, None)
    };
    match rt.post_json("/api/mcp-server/message", &body).await {
        Ok(resp) => {
            let result = extract_result(&resp);
            if ctx.is_robot() {
                emit_robot("openproxy.v1.mcp.rpc", result)?;
            } else {
                humanln(
                    ctx,
                    serde_json::to_string_pretty(&result).unwrap_or_default(),
                );
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_tools_list(rt: &Runtime, ctx: OutputCtx) -> anyhow::Result<i32> {
    let body = rpc_request("tools/list", Some(json!({})));
    match rt.post_json("/api/mcp-server/message", &body).await {
        Ok(resp) => {
            let result = extract_result(&resp);
            let tools = result
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if ctx.is_robot() {
                emit_robot("openproxy.v1.mcp.tools.list", json!({ "tools": tools }))?;
            } else {
                for t in &tools {
                    let name = t.get("name").and_then(Value::as_str).unwrap_or("?");
                    let desc = t.get("description").and_then(Value::as_str).unwrap_or("");
                    humanln(ctx, format!("{name}\t{desc}"));
                }
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

async fn run_tools_call(
    rt: &Runtime,
    ctx: OutputCtx,
    name: &str,
    args: &str,
) -> anyhow::Result<i32> {
    let arguments: Value = match serde_json::from_str::<Value>(args) {
        Ok(v) if v.is_object() => v,
        _ => {
            return Ok(emit_error(
                ctx,
                "validation",
                "--args must be a JSON object",
            )?)
        }
    };
    let body = rpc_request(
        "tools/call",
        Some(json!({ "name": name, "arguments": arguments })),
    );
    match rt.post_json("/api/mcp-server/message", &body).await {
        Ok(resp) => {
            let result = extract_result(&resp);
            if ctx.is_robot() {
                emit_robot("openproxy.v1.mcp.tools.call", result)?;
            } else {
                humanln(
                    ctx,
                    serde_json::to_string_pretty(&result).unwrap_or_default(),
                );
            }
            Ok(0)
        }
        Err(e) => rt_error_to_exit(ctx, e),
    }
}

// ── Local plugin catalog ────────────────────────────────────────────────

fn read_custom_plugins(path: &std::path::Path) -> Vec<PluginDef> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn write_custom_plugins(path: &std::path::Path, list: &[PluginDef]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let body = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, body).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("cannot rename into {}: {e}", path.display()))
}

fn plugins_payload(cfg: &ResolvedConfig) -> Value {
    let path = custom_plugins_file(&cfg.data_dir);
    let custom = read_custom_plugins(&path);
    let builtin: Vec<Value> = local_stdio_plugins()
        .into_iter()
        .map(|p| serde_json::to_value(&p).unwrap_or(Value::Null))
        .collect();
    let custom_v: Vec<Value> = custom
        .iter()
        .map(|p| serde_json::to_value(p).unwrap_or(Value::Null))
        .collect();
    json!({
        "file": path.display().to_string(),
        "builtin": builtin,
        "custom": custom_v,
    })
}

fn run_plugins_local(cmd: PluginsCmd, cfg: &ResolvedConfig, ctx: OutputCtx) -> anyhow::Result<i32> {
    let path = custom_plugins_file(&cfg.data_dir);
    match cmd {
        PluginsCmd::List => {
            let payload = plugins_payload(cfg);
            if ctx.is_robot() {
                emit_robot("openproxy.v1.mcp.plugins.list", payload)?;
            } else {
                let builtin = payload["builtin"].as_array().cloned().unwrap_or_default();
                let custom = payload["custom"].as_array().cloned().unwrap_or_default();
                for p in &builtin {
                    let name = p.get("name").and_then(Value::as_str).unwrap_or("?");
                    humanln(ctx, format!("{name}\tbuiltin"));
                }
                for p in &custom {
                    let name = p.get("name").and_then(Value::as_str).unwrap_or("?");
                    humanln(ctx, format!("{name}\tcustom"));
                }
                humanln(ctx, format!("custom plugins file: {}", path.display()));
            }
            Ok(0)
        }
        PluginsCmd::Create { spec } => {
            let raw: Value = if let Some(p) = spec.strip_prefix('@') {
                match std::fs::read_to_string(p) {
                    Ok(s) => match serde_json::from_str(&s) {
                        Ok(v) => v,
                        Err(e) => {
                            return Ok(emit_error(
                                ctx,
                                "validation",
                                &format!("invalid JSON in {p}: {e}"),
                            )?)
                        }
                    },
                    Err(e) => {
                        return Ok(emit_error(
                            ctx,
                            "validation",
                            &format!("cannot read {p}: {e}"),
                        )?)
                    }
                }
            } else {
                match serde_json::from_str(&spec) {
                    Ok(v) => v,
                    Err(e) => {
                        return Ok(emit_error(
                            ctx,
                            "validation",
                            &format!("invalid JSON: {e}"),
                        )?)
                    }
                }
            };
            let def: PluginDef = match serde_json::from_value(raw) {
                Ok(d) => d,
                Err(e) => {
                    return Ok(emit_error(
                        ctx,
                        "validation",
                        &format!("invalid PluginDef: {e}"),
                    )?)
                }
            };
            if def.name.trim().is_empty() {
                return Ok(emit_error(
                    ctx,
                    "validation",
                    "plugin name must not be empty",
                )?);
            }
            if !is_allowed_command(&def.command) {
                return Ok(emit_error(
                    ctx,
                    "validation",
                    &format!(
                        "command '{}' not in MCP allowlist (npx, node, uvx, python, python3, bunx, bun)",
                        def.command
                    ),
                )?);
            }
            if local_stdio_plugins().iter().any(|p| p.name == def.name) {
                return Ok(emit_error(
                    ctx,
                    "validation",
                    &format!("'{}' is a built-in plugin; pick another name", def.name),
                )?);
            }
            let mut list = read_custom_plugins(&path);
            if let Some(pos) = list.iter().position(|p| p.name == def.name) {
                list[pos] = def.clone();
            } else {
                list.push(def.clone());
            }
            match write_custom_plugins(&path, &list) {
                Ok(()) => {
                    if ctx.is_robot() {
                        emit_robot(
                            "openproxy.v1.mcp.plugins.create",
                            serde_json::to_value(&def).unwrap_or(Value::Null),
                        )?;
                    } else {
                        humanln(
                            ctx,
                            format!(
                                "registered custom plugin '{}' -> {}",
                                def.name,
                                path.display()
                            ),
                        );
                    }
                    Ok(0)
                }
                Err(e) => Ok(emit_error(ctx, "io", &e)?),
            }
        }
        PluginsCmd::Delete { name } => {
            if local_stdio_plugins().iter().any(|p| p.name == name) {
                return Ok(emit_error(
                    ctx,
                    "validation",
                    &format!("'{}' is a built-in plugin and cannot be deleted", name),
                )?);
            }
            let mut list = read_custom_plugins(&path);
            let before = list.len();
            list.retain(|p| p.name != name);
            if list.len() == before {
                return Ok(emit_error(
                    ctx,
                    "not_found",
                    &format!("no custom plugin named '{name}'"),
                )?);
            }
            match write_custom_plugins(&path, &list) {
                Ok(()) => {
                    if ctx.is_robot() {
                        emit_robot("openproxy.v1.mcp.plugins.delete", json!({ "name": name }))?;
                    } else {
                        humanln(ctx, format!("deleted custom plugin '{name}'"));
                    }
                    Ok(0)
                }
                Err(e) => Ok(emit_error(ctx, "io", &e)?),
            }
        }
    }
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
    fn rpc_request_shape() {
        let req = rpc_request("tools/list", Some(json!({})));
        assert_eq!(req["jsonrpc"], "2.0");
        assert_eq!(req["method"], "tools/list");
        assert_eq!(req["params"], json!({}));
    }

    #[test]
    fn extract_result_prefers_result() {
        let resp = json!({"jsonrpc":"2.0","id":1,"result":{"tools":[]}});
        assert_eq!(extract_result(&resp), json!({"tools": []}));
    }

    #[test]
    fn extract_result_surfaces_error() {
        let resp = json!({"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"nope"}});
        assert!(extract_result(&resp).get("error").is_some());
    }

    #[test]
    fn urlencoding_leaves_safe_chars() {
        assert_eq!(urlencoding("a/b c"), "a%2Fb%20c");
    }

    #[test]
    fn custom_plugin_roundtrip() {
        let dir = std::env::temp_dir().join(format!("mcp-test-{}", std::process::id()));
        let path = custom_plugins_file(&dir);
        let def = PluginDef {
            name: "t".into(),
            title: None,
            description: None,
            command: "npx".into(),
            args: vec!["-y".into(), "pkg".into()],
            extension_url: None,
            tool_names: vec![],
        };
        let mut list = read_custom_plugins(&path);
        list.push(def.clone());
        write_custom_plugins(&path, &list).unwrap();
        let back = read_custom_plugins(&path);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].name, "t");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
