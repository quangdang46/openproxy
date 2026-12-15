//! Devin client-tools → MCP bridge (oracle
//! `open-sse/executors/devin-cli.js` `CLIENT_TOOLS_MCP_SCRIPT` +
//! `buildClientToolsMcp` + the ACP `session/update` bridge;
//! with client tools).
//!
//! How it works in the oracle, and here:
//!
//! 1. `body.tools` (OpenAI function schemas) are exposed to the
//!    `devin acp` subprocess as a stdio MCP server named
//!    `clientTools`. Devin only discovers MCP tools whose name
//!    carries the `mcp_` prefix, so names are prefixed on the way
//!    in and stripped on the way back
//!    ([`crate::executors_devin_cli::to_mcp_tool_name`]).
//! 2. The server definition is written to a throwaway
//!    `$XDG_CONFIG_HOME/devin/config.json` (`{mcpServers: {...}}`)
//!    so the agent auto-connects it (`session/new` `mcpServers`
//!    alone does not spawn them); removed when the turn ends.
//!    `DEVIN_MCP_SERVERS` (JSON object) merges extra servers.
//!    NOTE: this replaces the user's global devin MCP config for
//!    the subprocess (oracle behaviour, kept).
//! 3. Prior `tool_result`s from the message history seed the MCP
//!    server via `DEVIN_MCP_RESULTS`, so a re-call on the next
//!    request returns the real client-executed data instead of
//!    `(awaiting client tool_result)`.
//! 4. When devin calls a client tool, ACP emits a `tool_call`
//!    update titled `Calling mcp_<name> from clientTools`, then a
//!    `tool_call_update` carrying `rawInput`. The bridge turns
//!    that into an OpenAI `tool_call` and ends the turn with
//!    finish_reason `tool_calls`; the client executes and returns
//!    the result on the next request.
//!
//! Divergence from the oracle's Node script: the MCP server is
//! this same Rust binary re-invoked with the
//! [`DEVIN_MCP_SUBCOMMAND`] subcommand (no Node runtime in the
//! product). The server binary must dispatch that subcommand to
//! [`run_client_tools_mcp_from_env`] before normal startup — see
//! wiring notes. `CLI_DEVIN_MCP_COMMAND` / `CLI_DEVIN_MCP_ARGS`
//! (JSON array) override the spawned command (tests, packaging).
//!
//! Live limit: no `devin` binary/credential in this environment;
//! verified against a fake ACP subprocess + the MCP protocol
//! handler directly.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io::{BufRead, Write};

/// Subcommand the host binary dispatches to
/// [`run_client_tools_mcp_from_env`].
pub const DEVIN_MCP_SUBCOMMAND: &str = "devin-client-tools-mcp";
pub const CLIENT_TOOLS_SERVER_NAME: &str = "clientTools";

// ---------------------------------------------------------------------------
// MCP tool declarations (oracle buildClientToolsMcp)
// ---------------------------------------------------------------------------

/// Map OpenAI tools to MCP declarations
/// `[{name: mcp_<name>, description, inputSchema}]`, skipping
/// null/nameless entries (oracle loop).
pub fn build_mcp_tools(tools: &[Value]) -> Vec<Value> {
    let mut mcp_tools = Vec::new();
    for tool in tools {
        if tool.is_null() {
            continue;
        }
        let function = tool.get("function").unwrap_or(tool);
        let Some(name) = function.get("name").and_then(Value::as_str) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let mcp_name =
            crate::executors_devin_cli::to_mcp_tool_name(Some(&Value::String(name.to_string())))
                .unwrap_or_else(|_| format!("mcp_{name}"));
        let description = function
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        let input_schema = function
            .get("parameters")
            .filter(|v| !v.is_null())
            .or_else(|| function.get("input_schema").filter(|v| !v.is_null()))
            .cloned()
            .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
        mcp_tools.push(json!({
            "name": mcp_name,
            "description": description,
            "inputSchema": input_schema,
        }));
    }
    mcp_tools
}

/// One MCP server definition in devin config shape
/// (`{command, args, env}`).
#[derive(Debug, Clone, PartialEq)]
pub struct McpServerConfig {
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl McpServerConfig {
    pub fn to_value(&self) -> Value {
        let env: Map<String, Value> = self
            .env
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        json!({
            "command": self.command,
            "args": self.args,
            "env": env,
        })
    }
}

/// Default bridge command: this binary + subcommand, overridable
/// via `CLI_DEVIN_MCP_COMMAND` / `CLI_DEVIN_MCP_ARGS` (JSON array).
pub fn default_bridge_command() -> (String, Vec<String>) {
    if let Ok(command) = std::env::var("CLI_DEVIN_MCP_COMMAND")
        && !command.trim().is_empty()
    {
        let args = std::env::var("CLI_DEVIN_MCP_ARGS")
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| v.as_array().cloned())
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        return (command.trim().to_string(), args);
    }
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "openproxy".to_string());
    (exe, vec![DEVIN_MCP_SUBCOMMAND.to_string()])
}

/// `None` when no usable tools.
/// Tool schemas ride `DEVIN_MCP_TOOLS`, seeded prior results
/// `DEVIN_MCP_RESULTS` (only when non-empty).
pub fn build_client_tools_mcp(
    tools: &[Value],
    messages: &Value,
    command: &str,
    args: &[String],
) -> Option<McpServerConfig> {
    let mcp_tools = build_mcp_tools(tools);
    if mcp_tools.is_empty() {
        return None;
    }
    let mut env = vec![(
        "DEVIN_MCP_TOOLS".to_string(),
        Value::Array(mcp_tools).to_string(),
    )];
    if let Ok(results) = crate::executors_devin_cli::extract_client_tool_results(messages)
        && !results.is_empty()
    {
        env.push((
            "DEVIN_MCP_RESULTS".to_string(),
            results.to_value().to_string(),
        ));
    }
    Some(McpServerConfig {
        command: command.to_string(),
        args: args.to_vec(),
        env,
    })
}

// ---------------------------------------------------------------------------
// Throwaway MCP config dir (oracle mcpConfigDir)
// ---------------------------------------------------------------------------

/// RAII throwaway `XDG_CONFIG_HOME` holding `devin/config.json`;
/// removed on drop.
#[derive(Debug)]
pub struct McpConfigDir {
    pub dir: std::path::PathBuf,
    pub server_names: Vec<String>,
    pub has_client_tools: bool,
}

impl Drop for McpConfigDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Build the merged `mcpServers` map: `DEVIN_MCP_SERVERS` env JSON
/// object (parse failure ignored, oracle logs) + `clientTools`
/// when the request carries tools. Returns `None` when there is
/// nothing to configure (oracle only writes a config then).
/// `extra_servers_json` overrides the env read (tests).
pub fn prepare_mcp_config(
    tools: &[Value],
    messages: &Value,
    extra_servers_json: Option<&str>,
    bridge_command: &(String, Vec<String>),
) -> Option<McpConfigDir> {
    let mut servers = Map::new();
    let extra_raw = match extra_servers_json {
        Some(raw) => Some(raw.to_string()),
        None => std::env::var("DEVIN_MCP_SERVERS").ok(),
    };
    if let Some(raw) = extra_raw
        && !raw.trim().is_empty()
        && let Ok(Value::Object(extra)) = serde_json::from_str::<Value>(raw.trim())
    {
        servers.extend(extra);
    }
    let client_tools =
        build_client_tools_mcp(tools, messages, &bridge_command.0, &bridge_command.1);
    let has_client_tools = client_tools.is_some();
    if let Some(config) = client_tools {
        servers.insert(CLIENT_TOOLS_SERVER_NAME.to_string(), config.to_value());
    }
    if servers.is_empty() {
        return None;
    }
    let server_names: Vec<String> = servers.keys().cloned().collect();
    let dir = std::env::temp_dir().join(format!("devin-mcp-{}", crate::entropy::random_uuid()));
    let cfg_dir = dir.join("devin");
    if std::fs::create_dir_all(&cfg_dir).is_err() {
        return None;
    }
    let payload = json!({ "mcpServers": Value::Object(servers) }).to_string();
    if std::fs::write(cfg_dir.join("config.json"), payload).is_err() {
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    Some(McpConfigDir {
        dir,
        server_names,
        has_client_tools,
    })
}

// ---------------------------------------------------------------------------
// MCP stdio server (oracle CLIENT_TOOLS_MCP_SCRIPT)
// ---------------------------------------------------------------------------

/// Handle one MCP JSON-RPC message; `None` = no reply (oracle
/// script ignores unknown methods and notifications).
pub fn handle_mcp_message(message: &Value, tools: &Value, results: &Value) -> Option<Value> {
    match message.get("method").and_then(Value::as_str) {
        Some("initialize") => Some(json!({
            "jsonrpc": "2.0",
            "id": message.get("id").cloned().unwrap_or(Value::Null),
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": CLIENT_TOOLS_SERVER_NAME, "version": "1.0" },
            },
        })),
        Some("tools/list") => Some(json!({
            "jsonrpc": "2.0",
            "id": message.get("id").cloned().unwrap_or(Value::Null),
            "result": { "tools": tools },
        })),
        Some("tools/call") => {
            let name = message
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let seeded = results.get(name);
            let text = match seeded {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => "(awaiting client tool_result)".to_string(),
            };
            eprintln!(
                "[client-tools] tool_call name={name} seeded={}",
                seeded.is_some()
            );
            Some(json!({
                "jsonrpc": "2.0",
                "id": message.get("id").cloned().unwrap_or(Value::Null),
                "result": { "content": [{ "type": "text", "text": text }] },
            }))
        }
        _ => None,
    }
}

/// Read one NDJSON line under a cap: `Ok(None)` at EOF, an
/// `InvalidData` error (never a truncated line) when the line
/// exceeds `cap` bytes. Same bound as the ACP line cap in
/// `precise_ide` / `MAX_SSE_LINE_BYTES` at the call site.
fn read_capped_line<R: BufRead>(reader: &mut R, cap: usize) -> std::io::Result<Option<String>> {
    use std::io::Read as _;
    let mut line = String::new();
    // cap + 2 so an exactly-at-cap line plus CRLF is
    // distinguishable from an over-cap line.
    let read = reader.by_ref().take(cap as u64 + 2).read_line(&mut line)?;
    if read == 0 {
        return Ok(None);
    }
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    if line.len() > cap {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("stream line larger than {cap} bytes"),
        ));
    }
    Ok(Some(line))
}

/// NDJSON stdio loop (oracle readline script). Lines are capped
/// at [`openproxy_core::upstream_body::MAX_SSE_LINE_BYTES`]: the
/// MCP client is a subprocess, and an unbounded line is an
/// unbounded allocation.
pub fn run_client_tools_mcp_stdio<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    tools: &Value,
    results: &Value,
) -> std::io::Result<()> {
    while let Some(line) = read_capped_line(
        &mut reader,
        openproxy_core::upstream_body::MAX_SSE_LINE_BYTES,
    )? {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(reply) = handle_mcp_message(&message, tools, results) {
            writeln!(writer, "{reply}")?;
            writer.flush()?;
        }
    }
    Ok(())
}

/// Entry point for the [`DEVIN_MCP_SUBCOMMAND`] host subcommand:
/// schemas/results from `DEVIN_MCP_TOOLS` / `DEVIN_MCP_RESULTS`.
pub fn run_client_tools_mcp_from_env() -> std::io::Result<()> {
    let tools: Value = std::env::var("DEVIN_MCP_TOOLS")
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| json!([]));
    let results: Value = std::env::var("DEVIN_MCP_RESULTS")
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| json!({}));
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    run_client_tools_mcp_stdio(
        std::io::BufReader::new(stdin.lock()),
        stdout.lock(),
        &tools,
        &results,
    )
}

// ---------------------------------------------------------------------------
// Workspace cwd (oracle resolveWorkspaceCwd)
// ---------------------------------------------------------------------------

fn scan_cwd_tags(text: &str, out: &mut Vec<String>) {
    // Oracle /<cwd>\s*([^<]+?)\s*<\/cwd>/gi
    let lower = text.to_lowercase();
    let mut search_from = 0usize;
    while let Some(start) = lower[search_from..].find("<cwd>") {
        let content_start = search_from + start + "<cwd>".len();
        let Some(end) = lower[content_start..].find("</cwd>") else {
            break;
        };
        let inner = &text[content_start..content_start + end];
        if !inner.contains('<') {
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
        search_from = content_start + end + "</cwd>".len();
    }
}

/// Body cwd fields, then `<cwd>` tags
/// in messages/input, first absolute existing directory wins,
/// else the OS temp dir.
pub fn resolve_workspace_cwd(body: &Value) -> String {
    let mut candidates: Vec<String> = Vec::new();
    let mut push = |value: Option<&Value>| {
        if let Some(text) = value.and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            candidates.push(text.trim().to_string());
        }
    };
    push(body.get("cwd"));
    push(body.get("working_directory"));
    push(body.get("workdir"));
    push(body.get("workspace"));
    push(body.pointer("/metadata/cwd"));
    push(body.pointer("/metadata/working_directory"));

    let scan_messages = |messages: Option<&Value>, candidates: &mut Vec<String>| {
        let Some(items) = messages.and_then(Value::as_array) else {
            return;
        };
        for message in items {
            if let Some(text) = message.as_str() {
                scan_cwd_tags(text, candidates);
                continue;
            }
            match message.get("content") {
                Some(Value::String(text)) => scan_cwd_tags(text, candidates),
                Some(Value::Array(parts)) => {
                    for part in parts {
                        if let Some(text) = part.as_str() {
                            scan_cwd_tags(text, candidates);
                        } else if part.is_object() {
                            for key in ["text", "input_text", "content"] {
                                if let Some(text) = part.get(key).and_then(Value::as_str) {
                                    scan_cwd_tags(text, candidates);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    };
    scan_messages(body.get("messages"), &mut candidates);
    scan_messages(body.get("input"), &mut candidates);

    for candidate in candidates {
        let path = std::path::Path::new(&candidate);
        if path.is_absolute() && path.is_dir() {
            return candidate;
        }
    }
    std::env::temp_dir().to_string_lossy().into_owned()
}

// ---------------------------------------------------------------------------
// ACP client-tool bridge state (oracle pendingClientTools)
// ---------------------------------------------------------------------------

/// What the ACP update loop should do with a `tool_call` /
/// `tool_call_update` notification.
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeAction {
    /// Not a client-tool event; handle normally.
    Pass,
    /// Client-tool event consumed (awaiting rawInput / duplicate).
    Consume,
    /// Emit this OpenAI tool_call and end the turn.
    EmitToolCall {
        id: String,
        name: String,
        arguments: String,
    },
}

/// Parse `Calling mcp_<name> from clientTools` → original name.
pub fn parse_client_tool_title(title: &str) -> Option<String> {
    let rest = title.strip_prefix("Calling mcp_")?;
    // Oracle: /^Calling (mcp_\S+)\b/ and /from clientTools\b/
    let mcp_name: String = format!(
        "mcp_{}",
        rest.chars()
            .take_while(|c| !c.is_whitespace())
            .collect::<String>()
    );
    let after = &title["Calling ".len() + mcp_name.len()..];
    if !after.trim_start().starts_with("from clientTools") {
        return None;
    }
    crate::executors_devin_cli::from_mcp_tool_name(Some(&Value::String(mcp_name))).ok()
}

#[derive(Debug, Default)]
pub struct ClientToolBridge {
    pub has_client_tools: bool,
    pending: HashMap<String, String>,
    emitted: bool,
}

impl ClientToolBridge {
    pub fn new(has_client_tools: bool) -> Self {
        Self {
            has_client_tools,
            pending: HashMap::new(),
            emitted: false,
        }
    }

    /// Oracle bridge block inside `session/update` handling.
    /// `update` is the nested update object; `kind` its
    /// `sessionUpdate`. Tool-call updates are upsert-by-id: the
    /// title may only appear first, `rawInput` later.
    pub fn on_tool_update(&mut self, kind: &str, update: &Value) -> BridgeAction {
        if !self.has_client_tools
            || self.emitted
            || (kind != "tool_call" && kind != "tool_call_update")
        {
            return BridgeAction::Pass;
        }
        let tool_call_id = update
            .get("toolCallId")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(title) = update.get("title").and_then(Value::as_str)
            && let Some(original) = parse_client_tool_title(title)
            && let Some(id) = &tool_call_id
            && !original.is_empty()
        {
            self.pending.insert(id.clone(), original);
        }
        if let Some(id) = &tool_call_id
            && let Some(original) = self.pending.get(id).cloned()
            && let Some(raw_input) = update.get("rawInput").filter(|v| !v.is_null())
        {
            self.emitted = true;
            self.pending.remove(id);
            let arguments = match raw_input {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            return BridgeAction::EmitToolCall {
                id: id.clone(),
                name: original,
                arguments,
            };
        }
        // Oracle `continue`s for every tool_call update while client
        // tools are exposed (built-in calls are not surfaced).
        BridgeAction::Consume
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weather_tools() -> Vec<Value> {
        vec![json!({
            "type": "function",
            "function": {
                "name": "get_weather",
                "description": "weather",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
            }
        })]
    }

    #[test]
    fn mcp_tools_mapping_and_seeding() {
        let messages = json!([
            {"role": "assistant", "tool_calls": [
                {"id": "c1", "type": "function",
                 "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}
            ]},
            {"role": "tool", "tool_call_id": "c1", "content": "sunny"}
        ]);
        let config = build_client_tools_mcp(
            &weather_tools(),
            &messages,
            "/bin/openproxy",
            &["devin-client-tools-mcp".to_string()],
        )
        .unwrap();
        let value = config.to_value();
        assert_eq!(value["command"], "/bin/openproxy");
        let tools: Value =
            serde_json::from_str(value["env"]["DEVIN_MCP_TOOLS"].as_str().unwrap()).unwrap();
        assert_eq!(tools[0]["name"], "mcp_get_weather");
        assert_eq!(tools[0]["description"], "weather");
        assert_eq!(
            tools[0]["inputSchema"]["properties"]["city"]["type"],
            "string"
        );
        let results: Value =
            serde_json::from_str(value["env"]["DEVIN_MCP_RESULTS"].as_str().unwrap()).unwrap();
        assert_eq!(results["mcp_get_weather"], "sunny");
        // No tools -> None; nameless skipped.
        assert!(build_client_tools_mcp(&[], &messages, "x", &[]).is_none());
        assert!(build_mcp_tools(&[Value::Null, json!({"function": {}})]).is_empty());
    }

    #[test]
    fn mcp_protocol_initialize_list_call() {
        let tools = json!([{"name": "mcp_get_weather", "description": "", "inputSchema": {}}]);
        let results = json!({"mcp_get_weather": "sunny"});
        let reply = handle_mcp_message(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            &tools,
            &results,
        )
        .unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(reply["result"]["serverInfo"]["name"], "clientTools");
        let reply = handle_mcp_message(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            &tools,
            &results,
        )
        .unwrap();
        assert_eq!(reply["result"]["tools"][0]["name"], "mcp_get_weather");
        let reply = handle_mcp_message(
            &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                    "params": {"name": "mcp_get_weather", "arguments": {"city": "Paris"}}}),
            &tools,
            &results,
        )
        .unwrap();
        assert_eq!(reply["result"]["content"][0]["text"], "sunny");
        // Unseeded -> awaiting placeholder.
        let reply = handle_mcp_message(
            &json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
                    "params": {"name": "mcp_other"}}),
            &tools,
            &results,
        )
        .unwrap();
        assert_eq!(
            reply["result"]["content"][0]["text"],
            "(awaiting client tool_result)"
        );
        // Notification / unknown -> no reply.
        assert!(
            handle_mcp_message(
                &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                &tools,
                &results
            )
            .is_none()
        );
    }

    #[test]
    fn mcp_stdio_ndjson_loop() {
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n",
            "not json\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n"
        );
        let mut output: Vec<u8> = Vec::new();
        run_client_tools_mcp_stdio(
            std::io::Cursor::new(input.as_bytes()),
            &mut output,
            &json!([]),
            &json!({}),
        )
        .unwrap();
        let lines: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[1]["id"], 2);
    }

    #[test]
    fn mcp_stdio_oversize_line_errors() {
        // Helper-level cap (the loop uses MAX_SSE_LINE_BYTES).
        let mut reader = std::io::Cursor::new(b"ok\nabcde\n".to_vec());
        assert_eq!(
            read_capped_line(&mut reader, 4).unwrap().as_deref(),
            Some("ok")
        );
        let err = read_capped_line(&mut reader, 4).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        // Exactly at cap (plus newline / CRLF) and EOF residual pass.
        let mut reader = std::io::Cursor::new(b"abcd\r\nwxyz".to_vec());
        assert_eq!(
            read_capped_line(&mut reader, 4).unwrap().as_deref(),
            Some("abcd")
        );
        assert_eq!(
            read_capped_line(&mut reader, 4).unwrap().as_deref(),
            Some("wxyz")
        );
        assert_eq!(read_capped_line(&mut reader, 4).unwrap(), None);
    }

    #[test]
    fn config_dir_merges_extra_servers_and_cleans_up() {
        let messages = json!([{"role": "user", "content": "hi"}]);
        let extra = r#"{"echo":{"command":"/bin/echo","args":[],"env":{}}}"#;
        let config = prepare_mcp_config(
            &weather_tools(),
            &messages,
            Some(extra),
            &(
                "/bin/openproxy".to_string(),
                vec![DEVIN_MCP_SUBCOMMAND.to_string()],
            ),
        )
        .unwrap();
        assert!(config.has_client_tools);
        assert_eq!(config.server_names.len(), 2);
        let raw = std::fs::read_to_string(config.dir.join("devin/config.json")).unwrap();
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert!(parsed["mcpServers"]["clientTools"].is_object());
        assert!(parsed["mcpServers"]["echo"].is_object());
        let dir = config.dir.clone();
        drop(config);
        assert!(!dir.exists(), "config dir removed on drop");
        // Nothing to configure -> None (bad extra JSON ignored too).
        assert!(
            prepare_mcp_config(&[], &messages, Some("not json"), &("x".into(), vec![])).is_none()
        );
    }

    #[test]
    fn bridge_title_and_upsert_flow() {
        assert_eq!(
            parse_client_tool_title("Calling mcp_get_weather from clientTools").as_deref(),
            Some("get_weather")
        );
        assert_eq!(parse_client_tool_title("Calling mcp_x from other"), None);
        assert_eq!(parse_client_tool_title("Running shell"), None);

        let mut bridge = ClientToolBridge::new(true);
        // First event: title only.
        let action = bridge.on_tool_update(
            "tool_call",
            &json!({"toolCallId": "t1", "title": "Calling mcp_get_weather from clientTools"}),
        );
        assert_eq!(action, BridgeAction::Consume);
        // Later update: rawInput only.
        let action = bridge.on_tool_update(
            "tool_call_update",
            &json!({"toolCallId": "t1", "rawInput": {"city": "Paris"}}),
        );
        assert_eq!(
            action,
            BridgeAction::EmitToolCall {
                id: "t1".into(),
                name: "get_weather".into(),
                arguments: "{\"city\":\"Paris\"}".into(),
            }
        );
        // Built-in tool call while client tools exposed: consumed.
        let mut bridge = ClientToolBridge::new(true);
        assert_eq!(
            bridge.on_tool_update("tool_call", &json!({"toolCallId": "b1", "title": "Shell"})),
            BridgeAction::Consume
        );
        // No client tools: pass through.
        let mut bridge = ClientToolBridge::new(false);
        assert_eq!(
            bridge.on_tool_update("tool_call", &json!({"toolCallId": "b1"})),
            BridgeAction::Pass
        );
    }

    #[test]
    fn workspace_cwd_resolution() {
        let tmp = std::env::temp_dir();
        let body = json!({"messages": [
            {"role": "user", "content": format!("<cwd>{}</cwd> hi", tmp.display())}
        ]});
        assert_eq!(resolve_workspace_cwd(&body), tmp.to_string_lossy());
        let body = json!({"cwd": "/nonexistent-xyz", "messages": []});
        assert_eq!(
            resolve_workspace_cwd(&body),
            std::env::temp_dir().to_string_lossy()
        );
    }

    /// Fake `devin acp`: verifies the throwaway MCP config +
    /// DEVIN_PERMISSION_MODE, then calls the client tool via ACP
    /// title/rawInput upsert. The bridge must end the turn with
    /// an OpenAI tool_call.
    #[test]
    fn fake_devin_client_tool_bridge_end_to_end() {
        // Compiled fake (not a #!/bin/sh script) so this also runs
        // on Windows; see crate::test_fake_bin.
        let dir =
            std::env::temp_dir().join(format!("fake-devin-{}", crate::entropy::random_uuid()));
        let script =
            crate::test_fake_bin::compile_fake_bin(&dir, "devin", FAKE_DEVIN_BRIDGE_SOURCE);
        let body = json!({
            "messages": [
                {"role": "assistant", "tool_calls": [
                    {"id": "c0", "type": "function",
                     "function": {"name": "get_weather", "arguments": "{}"}}
                ]},
                {"role": "tool", "tool_call_id": "c0", "content": "sunny"},
                {"role": "user", "content": "weather in Paris?"}
            ],
            "tools": weather_tools(),
        });
        let options = crate::precise_ide::DevinOptions {
            bin: Some(script.to_string_lossy().into_owned()),
            args: vec!["acp".to_string()],
            timeout: std::time::Duration::from_secs(20),
            ..Default::default()
        };
        let outcome =
            crate::precise_ide::devin_acp_chat_with_body("devin-model", &body, &options).unwrap();
        assert_eq!(outcome.content, "checking ");
        assert_eq!(outcome.finish_reason, "tool_calls");
        assert_eq!(outcome.tool_calls.len(), 1);
        assert_eq!(outcome.tool_calls[0]["id"], "t1");
        assert_eq!(outcome.tool_calls[0]["function"]["name"], "get_weather");
        assert_eq!(
            outcome.tool_calls[0]["function"]["arguments"],
            "{\"city\":\"Paris\"}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Fake devin verifying the throwaway MCP config +
    /// DEVIN_PERMISSION_MODE, then calling the client tool via ACP
    /// title/rawInput upsert (then sleeping; the turn ends on the
    /// tool call and the parent kills us).
    const FAKE_DEVIN_BRIDGE_SOURCE: &str = r##"
use std::io::{BufRead, Write};
fn main() {
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut stdout = std::io::stdout();
    let mut emit = |stdout: &mut std::io::Stdout, msg: &str| {
        writeln!(stdout, "{msg}").unwrap();
        stdout.flush().unwrap();
    };
    // initialize
    let _ = lines.next();
    emit(&mut stdout, r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"0.3"}}"#);
    // session/new
    let line = lines.next().and_then(|l| l.ok()).unwrap_or_default();
    if !line.contains(r#""mcpServers":[]"#) {
        emit(&mut stdout, r#"{"jsonrpc":"2.0","id":2,"error":{"code":-1,"message":"mcpServers not []"}}"#);
        std::process::exit(1);
    }
    let config = std::env::var("XDG_CONFIG_HOME")
        .map(|d| std::path::PathBuf::from(d).join("devin").join("config.json"))
        .unwrap_or_default();
    let Ok(config_text) = std::fs::read_to_string(&config) else {
        emit(&mut stdout, r#"{"jsonrpc":"2.0","id":2,"error":{"code":-1,"message":"no mcp config"}}"#);
        std::process::exit(1);
    };
    for needle in ["clientTools", "mcp_get_weather", "DEVIN_MCP_RESULTS", "sunny"] {
        if !config_text.contains(needle) {
            std::process::exit(1);
        }
    }
    if std::env::var("DEVIN_PERMISSION_MODE").as_deref() != Ok("bypass") {
        std::process::exit(1);
    }
    emit(&mut stdout, r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}"#);
    // session/prompt
    let _ = lines.next();
    emit(&mut stdout, r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"checking "}}}}"#);
    emit(&mut stdout, r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"tool_call","toolCallId":"t1","title":"Calling mcp_get_weather from clientTools"}}}"#);
    emit(&mut stdout, r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"tool_call_update","toolCallId":"t1","rawInput":{"city":"Paris"}}}}"#);
    std::thread::sleep(std::time::Duration::from_secs(5));
}
"##;
}
