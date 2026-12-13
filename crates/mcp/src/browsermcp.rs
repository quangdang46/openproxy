#![forbid(unsafe_code)]

//! Native Rust implementation of the `browsermcp` MCP plugin.
//!
//! Oracle evidence: `js/9router/src/shared/constants/coworkPlugins.js`
//! `LOCAL_STDIO_PLUGINS` defines one local plugin, `browsermcp`
//! ("Control your running Chrome (requires Chrome extension)"), spawned
//! as `npx -y @browsermcp/mcp@latest`, with tool names
//! `browser_navigate`, `browser_snapshot`, `browser_click`,
//! `browser_type`, `browser_screenshot`, `browser_get_console_logs`,
//! `browser_wait`, `browser_press_key`, `browser_go_back`,
//! `browser_go_forward`. The oracle bridge
//! (`js/9router/src/lib/mcp/stdioSseBridge.js`) is a dumb stdio<->SSE
//! pipe plus a snapshot text filter (`smartFilterText`, ported below);
//! the routes are `src/app/api/mcp/[plugin]/{sse,message}/route.js`.
//! No tool *schemas* exist anywhere in the oracle repo — only the
//! names above (also mirrored in `web/src/shared/constants/
//! coworkPlugins.ts` and the cowork `toolPolicy` allow-lists) — so the
//! input schemas here are reconstructed from those names and from the
//! bridge's `[ref=eXX]` snapshot convention, and argument handling is
//! deliberately tolerant (extra fields ignored, common aliases
//! accepted).
//!
//! GOAL.md requires the final product to have no Node/N-API
//! dependency and no silent fallback, so this module replaces the
//! `npx` child with an in-process MCP server: JSON-RPC
//! `initialize` / `ping` / `tools/list` / `tools/call` over the
//! existing SSE bridge transport, driving a real Chromium over CDP
//! through the [`BrowserBackend`] seam (the server crate supplies a
//! pooled-CDP backend; tests supply a fake). Nothing here spawns a
//! process. When no browser is available, `initialize` and
//! `tools/list` still answer (like the oracle child, which starts
//! without the extension) and every `tools/call` fails with an
//! explicit `isError` naming the Chrome/Chromium requirement —
//! never a fabricated success.
//!
//! Tool-by-tool matrix (oracle name -> native behaviour):
//!
//! | tool | native implementation |
//! |------|-----------------------|
//! | `browser_navigate` | CDP `Page.navigate`, waits for load, returns URL/title + snapshot |
//! | `browser_snapshot` | in-page DOM walk: role/name tree, interactive elements tagged `[ref=eN]` |
//! | `browser_click` | resolves `ref` from the last snapshot, scrolls into view, DOM `click()` |
//! | `browser_type` | resolves `ref`, sets value (native setter + input/change events) or inserts text into contenteditable; optional Enter submit |
//! | `browser_screenshot` | CDP `Page.captureScreenshot` (PNG) as MCP image content |
//! | `browser_get_console_logs` | in-page `console.*` hook installed before navigation; logs from before the hook existed are not captured |
//! | `browser_wait` | sleeps `time` seconds (0..=120) |
//! | `browser_press_key` | CDP `Input.dispatchKeyEvent`, incl. `Control+A`-style combos |
//! | `browser_go_back` / `browser_go_forward` | CDP navigation-history traversal; precise error when no such entry |
//!
//! Known parity gaps vs the oracle extension plugin (documented, not
//! hidden): the oracle controls the user's *running* Chrome profile
//! and its open tabs via the Browser MCP extension; the native
//! implementation drives a pooled, isolated Chromium profile owned by
//! OpenProxy (headless by default, `OPENPROXY_BROWSER_HEADLESS=0` for
//! headed), so existing logins/tabs of the user's Chrome are not
//! visible. Snapshot output is a DOM-derived accessibility-style tree,
//! not byte-identical to the extension's snapshot. Click is a DOM
//! click, not a trusted input event at coordinates.

use serde_json::{Value, json};

/// MCP protocol revisions this server can speak. `initialize` echoes
/// the client's revision when supported, else answers with the
/// newest supported one (MCP version-negotiation rule).
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];

/// The oracle tool list (`coworkPlugins.js` `toolNames`), in order.
pub const BROWSERMCP_TOOLS: &[&str] = &[
    "browser_navigate",
    "browser_snapshot",
    "browser_click",
    "browser_type",
    "browser_screenshot",
    "browser_get_console_logs",
    "browser_wait",
    "browser_press_key",
    "browser_go_back",
    "browser_go_forward",
];

/// One captured screenshot, MCP image-content shaped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screenshot {
    /// Base64-encoded image bytes.
    pub data: String,
    pub mime_type: String,
}

/// A live browser page the tools drive. Implementations must return
/// `Err(String)` with a precise, user-facing message on failure —
/// the engine surfaces it verbatim as an MCP `isError` result.
pub trait BrowserBackend: Send {
    fn navigate(&mut self, url: &str) -> Result<String, String>;
    fn snapshot(&mut self) -> Result<String, String>;
    fn click(&mut self, element: Option<&str>, reference: &str) -> Result<String, String>;
    fn type_text(
        &mut self,
        element: Option<&str>,
        reference: &str,
        text: &str,
        submit: bool,
    ) -> Result<String, String>;
    fn screenshot(&mut self) -> Result<Screenshot, String>;
    fn console_logs(&mut self) -> Result<String, String>;
    fn wait(&mut self, seconds: f64) -> Result<String, String>;
    fn press_key(&mut self, key: &str) -> Result<String, String>;
    fn go_back(&mut self) -> Result<String, String>;
    fn go_forward(&mut self) -> Result<String, String>;
}

impl BrowserBackend for Box<dyn BrowserBackend> {
    fn navigate(&mut self, url: &str) -> Result<String, String> {
        (**self).navigate(url)
    }
    fn snapshot(&mut self) -> Result<String, String> {
        (**self).snapshot()
    }
    fn click(&mut self, element: Option<&str>, reference: &str) -> Result<String, String> {
        (**self).click(element, reference)
    }
    fn type_text(
        &mut self,
        element: Option<&str>,
        reference: &str,
        text: &str,
        submit: bool,
    ) -> Result<String, String> {
        (**self).type_text(element, reference, text, submit)
    }
    fn screenshot(&mut self) -> Result<Screenshot, String> {
        (**self).screenshot()
    }
    fn console_logs(&mut self) -> Result<String, String> {
        (**self).console_logs()
    }
    fn wait(&mut self, seconds: f64) -> Result<String, String> {
        (**self).wait(seconds)
    }
    fn press_key(&mut self, key: &str) -> Result<String, String> {
        (**self).press_key(key)
    }
    fn go_back(&mut self) -> Result<String, String> {
        (**self).go_back()
    }
    fn go_forward(&mut self) -> Result<String, String> {
        (**self).go_forward()
    }
}

/// In-process MCP server for the `browsermcp` plugin. The backend is
/// created lazily on the first `tools/call` (so `initialize` /
/// `tools/list` work with no browser installed) and creation failure
/// is *not* cached: a browser installed later is picked up on the
/// next call.
pub struct BrowserMcpServer<F, B>
where
    F: FnMut() -> Result<B, String>,
    B: BrowserBackend,
{
    factory: F,
    backend: Option<B>,
}

impl<F, B> BrowserMcpServer<F, B>
where
    F: FnMut() -> Result<B, String>,
    B: BrowserBackend,
{
    pub fn new(factory: F) -> Self {
        Self {
            factory,
            backend: None,
        }
    }

    /// Handle one JSON-RPC message. Returns `None` for notifications
    /// (no reply, per JSON-RPC), `Some(response)` otherwise. A
    /// top-level array is treated as a batch (pre-2025-06-18 MCP)
    /// and answered with an array of the non-notification replies.
    pub fn handle(&mut self, message: &Value) -> Option<Value> {
        if let Some(batch) = message.as_array() {
            let replies: Vec<Value> = batch.iter().filter_map(|m| self.handle(m)).collect();
            return if replies.is_empty() {
                None
            } else {
                Some(Value::Array(replies))
            };
        }
        let Some(obj) = message.as_object() else {
            return Some(error_response(
                Value::Null,
                -32600,
                "Invalid Request: expected a JSON-RPC object",
            ));
        };
        let id = obj.get("id").cloned();
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            // A response from the client (result/error, no method):
            // nothing to answer. Anything else is malformed.
            if obj.contains_key("result") || obj.contains_key("error") {
                return None;
            }
            return Some(error_response(
                id.unwrap_or(Value::Null),
                -32600,
                "Invalid Request: missing method",
            ));
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => Ok(initialize_result(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_definitions() })),
            "tools/call" => Ok(self.call_tool(&params)),
            _ if method.starts_with("notifications/") => return None,
            _ => Err((
                -32601,
                format!(
                    "Method not found: {method} (browsermcp supports initialize, ping, tools/list, tools/call)"
                ),
            )),
        };
        // Notifications (no id) never get a reply, even on error.
        let id = id?;
        Some(match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => error_response(id, code, &message),
        })
    }

    fn backend(&mut self) -> Result<&mut B, String> {
        if self.backend.is_none() {
            self.backend = Some((self.factory)()?);
        }
        Ok(self.backend.as_mut().expect("backend just created"))
    }

    /// `tools/call`: execution failures (including "no browser") are
    /// MCP tool errors (`isError: true`), not JSON-RPC errors, so the
    /// calling model sees the precise reason.
    fn call_tool(&mut self, params: &Value) -> Value {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return tool_error("tools/call requires a string \"name\"");
        };
        if !BROWSERMCP_TOOLS.contains(&name) {
            return tool_error(format!(
                "Unknown tool: {name}. Available tools: {}",
                BROWSERMCP_TOOLS.join(", ")
            ));
        }
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        match self.dispatch(name, &args) {
            Ok(content) => json!({"content": content, "isError": false}),
            Err(message) => tool_error(message),
        }
    }

    fn dispatch(&mut self, name: &str, args: &Value) -> Result<Vec<Value>, String> {
        // Validate arguments before touching the browser so a bad
        // call fails precisely even when no browser is installed.
        let prepared = prepare(name, args)?;
        let backend = self.backend()?;
        let text = match &prepared {
            Prepared::Navigate(url) => {
                let out = backend.navigate(url)?;
                with_snapshot(backend, out)
            }
            Prepared::Snapshot => backend.snapshot()?,
            Prepared::Click { element, reference } => {
                let out = backend.click(element.as_deref(), reference)?;
                with_snapshot(backend, out)
            }
            Prepared::Type {
                element,
                reference,
                text,
                submit,
            } => {
                let out = backend.type_text(element.as_deref(), reference, text, *submit)?;
                with_snapshot(backend, out)
            }
            Prepared::Screenshot => {
                let shot = backend.screenshot()?;
                return Ok(vec![
                    text_content("Screenshot taken"),
                    json!({"type": "image", "data": shot.data, "mimeType": shot.mime_type}),
                ]);
            }
            Prepared::ConsoleLogs => backend.console_logs()?,
            Prepared::Wait(seconds) => backend.wait(*seconds)?,
            Prepared::PressKey(key) => backend.press_key(key)?,
            Prepared::GoBack => {
                let out = backend.go_back()?;
                with_snapshot(backend, out)
            }
            Prepared::GoForward => {
                let out = backend.go_forward()?;
                with_snapshot(backend, out)
            }
        };
        Ok(vec![text_content(smart_filter_text(&text))])
    }
}

enum Prepared {
    Navigate(String),
    Snapshot,
    Click {
        element: Option<String>,
        reference: String,
    },
    Type {
        element: Option<String>,
        reference: String,
        text: String,
        submit: bool,
    },
    Screenshot,
    ConsoleLogs,
    Wait(f64),
    PressKey(String),
    GoBack,
    GoForward,
}

fn prepare(name: &str, args: &Value) -> Result<Prepared, String> {
    let str_arg = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_string);
    match name {
        "browser_navigate" => {
            let url = str_arg("url")
                .filter(|u| !u.trim().is_empty())
                .ok_or("browser_navigate requires a non-empty string \"url\"")?;
            Ok(Prepared::Navigate(normalize_url(url.trim())))
        }
        "browser_snapshot" => Ok(Prepared::Snapshot),
        "browser_click" => Ok(Prepared::Click {
            element: str_arg("element"),
            reference: required_ref(args, name)?,
        }),
        "browser_type" => Ok(Prepared::Type {
            element: str_arg("element"),
            reference: required_ref(args, name)?,
            text: str_arg("text").ok_or("browser_type requires a string \"text\"")?,
            submit: args.get("submit").and_then(Value::as_bool).unwrap_or(false),
        }),
        "browser_screenshot" => Ok(Prepared::Screenshot),
        "browser_get_console_logs" => Ok(Prepared::ConsoleLogs),
        "browser_wait" => {
            let seconds = args
                .get("time")
                .or_else(|| args.get("seconds"))
                .and_then(Value::as_f64)
                .ok_or("browser_wait requires a numeric \"time\" (seconds)")?;
            if !seconds.is_finite() || !(0.0..=120.0).contains(&seconds) {
                return Err(format!(
                    "browser_wait \"time\" must be between 0 and 120 seconds, got {seconds}"
                ));
            }
            Ok(Prepared::Wait(seconds))
        }
        "browser_press_key" => {
            let key = str_arg("key")
                .filter(|k| !k.trim().is_empty())
                .ok_or("browser_press_key requires a non-empty string \"key\"")?;
            Ok(Prepared::PressKey(key.trim().to_string()))
        }
        "browser_go_back" => Ok(Prepared::GoBack),
        "browser_go_forward" => Ok(Prepared::GoForward),
        _ => Err(format!("Unknown tool: {name}")),
    }
}

/// Snapshot refs are `eN`; accept the bare form and the
/// `[ref=eN]` form the snapshot prints.
fn required_ref(args: &Value, tool: &str) -> Result<String, String> {
    let raw = args
        .get("ref")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .ok_or_else(|| {
            format!(
                "{tool} requires a string \"ref\" from the latest browser_snapshot (e.g. \"e3\")"
            )
        })?;
    let reference = raw
        .strip_prefix("[ref=")
        .and_then(|r| r.strip_suffix(']'))
        .unwrap_or(raw);
    Ok(reference.to_string())
}

/// Bare hosts get `https://` (the extension would reject them;
/// prefixing is a documented convenience, never a silent reroute of
/// an explicit scheme).
fn normalize_url(url: &str) -> String {
    if url.contains("://")
        || url.starts_with("about:")
        || url.starts_with("data:")
        || url.starts_with("file:")
    {
        url.to_string()
    } else {
        format!("https://{url}")
    }
}

/// Action tools return the post-action snapshot (Playwright-MCP
/// convention the extension follows) so the caller can pick the
/// next ref without a round-trip. Snapshot failure after a
/// successful action is reported inline, not as tool failure.
fn with_snapshot<B: BrowserBackend>(backend: &mut B, headline: String) -> String {
    match backend.snapshot() {
        Ok(snapshot) => format!("{headline}\n\n{snapshot}"),
        Err(e) => format!("{headline}\n\n(snapshot after action failed: {e})"),
    }
}

fn text_content(text: impl Into<String>) -> Value {
    json!({"type": "text", "text": text.into()})
}

fn tool_error(message: impl Into<String>) -> Value {
    json!({"content": [text_content(message)], "isError": true})
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn initialize_result(params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or("");
    let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
        requested
    } else {
        SUPPORTED_PROTOCOL_VERSIONS[SUPPORTED_PROTOCOL_VERSIONS.len() - 1]
    };
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {"name": "browsermcp", "version": env!("CARGO_PKG_VERSION")},
        "instructions": "Native OpenProxy browser automation over CDP against a pooled, isolated Chromium profile (not the user's running Chrome). Call browser_snapshot to get [ref=eN] element refs, then browser_click/browser_type with those refs. Requires a Chrome/Chromium binary discoverable by OpenProxy (OPENPROXY_BROWSER_BIN/CHROME_PATH/PATH/browser caches); tool calls fail explicitly when none is available."
    })
}

/// `tools/list` payload. Schemas reconstructed as documented in the
/// module header (oracle pins names only).
pub fn tool_definitions() -> Vec<Value> {
    let schema = |properties: Value, required: &[&str]| {
        json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        })
    };
    let element_ref = json!({
        "element": {"type": "string", "description": "Human-readable element description from the snapshot, for permission/logging"},
        "ref": {"type": "string", "description": "Element ref from the latest browser_snapshot, e.g. \"e3\""},
    });
    vec![
        json!({
            "name": "browser_navigate",
            "description": "Navigate the browser to a URL and return the page snapshot",
            "inputSchema": schema(json!({
                "url": {"type": "string", "description": "URL to navigate to (https:// is assumed when no scheme is given)"}
            }), &["url"]),
        }),
        json!({
            "name": "browser_snapshot",
            "description": "Capture an accessibility-style snapshot of the current page; interactive elements carry [ref=eN] refs for browser_click/browser_type",
            "inputSchema": schema(json!({}), &[]),
        }),
        json!({
            "name": "browser_click",
            "description": "Click an element identified by its snapshot ref",
            "inputSchema": schema(element_ref.clone(), &["ref"]),
        }),
        json!({
            "name": "browser_type",
            "description": "Type text into an editable element identified by its snapshot ref, optionally submitting with Enter",
            "inputSchema": schema(json!({
                "element": {"type": "string", "description": "Human-readable element description from the snapshot, for permission/logging"},
                "ref": {"type": "string", "description": "Element ref from the latest browser_snapshot, e.g. \"e3\""},
                "text": {"type": "string", "description": "Text to type into the element (replaces existing value)"},
                "submit": {"type": "boolean", "description": "Press Enter after typing"},
            }), &["ref", "text"]),
        }),
        json!({
            "name": "browser_screenshot",
            "description": "Take a PNG screenshot of the current page viewport",
            "inputSchema": schema(json!({}), &[]),
        }),
        json!({
            "name": "browser_get_console_logs",
            "description": "Return console logs captured since the page was opened/navigated",
            "inputSchema": schema(json!({}), &[]),
        }),
        json!({
            "name": "browser_wait",
            "description": "Wait for a number of seconds",
            "inputSchema": schema(json!({
                "time": {"type": "number", "description": "Seconds to wait (0-120)"}
            }), &["time"]),
        }),
        json!({
            "name": "browser_press_key",
            "description": "Press a key on the keyboard, e.g. \"Enter\", \"Tab\", \"ArrowDown\", \"Control+A\"",
            "inputSchema": schema(json!({
                "key": {"type": "string", "description": "Key name or +-separated combo, e.g. \"Enter\" or \"Control+Shift+P\""}
            }), &["key"]),
        }),
        json!({
            "name": "browser_go_back",
            "description": "Go back to the previous page in history and return the snapshot",
            "inputSchema": schema(json!({}), &[]),
        }),
        json!({
            "name": "browser_go_forward",
            "description": "Go forward to the next page in history and return the snapshot",
            "inputSchema": schema(json!({}), &[]),
        }),
    ]
}

// ---------------------------------------------------------------------------
// Snapshot text filter — port of the oracle bridge's smartFilterText /
// collapseRepeated (`stdioSseBridge.js`): drop noise nodes, collapse
// repeated siblings, hard-truncate. Preserve [ref=eXX].
// ---------------------------------------------------------------------------

const MAX_TEXT_CHARS: usize = 50000;
const COLLAPSE_THRESHOLD: usize = 30;
const COLLAPSE_KEEP_HEAD: usize = 10;
const COLLAPSE_KEEP_TAIL: usize = 5;

pub fn smart_filter_text(text: &str) -> String {
    if text.chars().count() < 2000 {
        return text.to_string();
    }
    let mut out = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "- generic" || trimmed == "- generic:" || trimmed == "- text: \"\"" {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if text.ends_with('\n') {
        // lines() already re-added every newline; nothing extra.
    } else if out.ends_with('\n') {
        out.pop();
    }
    let out = collapse_repeated(&out);
    if out.chars().count() > MAX_TEXT_CHARS {
        let head: String = out.chars().take(MAX_TEXT_CHARS - 300).collect();
        let truncated = text.chars().count() - head.chars().count();
        format!(
            "{head}\n\n... [truncated {truncated} chars by 9router bridge. Page is large; ask user to scroll/navigate to a specific section, or click an element with the refs shown above]"
        )
    } else {
        out
    }
}

/// `(indent, role)` for a snapshot line like `  - button "Go" [ref=e3]`.
fn line_role(line: &str) -> Option<(&str, &str)> {
    let indent_len = line.len() - line.trim_start_matches([' ', '\t']).len();
    let (indent, rest) = line.split_at(indent_len);
    let rest = rest.strip_prefix("- ")?;
    let role_len = rest
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(rest.len());
    if role_len == 0 {
        return None;
    }
    Some((indent, &rest[..role_len]))
}

fn collapse_repeated(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some((indent, role)) = line_role(lines[i]) else {
            out.push(lines[i].to_string());
            i += 1;
            continue;
        };
        let mut j = i;
        while j < lines.len() {
            match line_role(lines[j]) {
                Some((ind, r)) if ind == indent && r == role => j += 1,
                _ if lines[j].starts_with(&format!("{indent} "))
                    || lines[j].starts_with(&format!("{indent}\t")) =>
                {
                    j += 1
                }
                _ => break,
            }
        }
        let group_len = j - i;
        if group_len >= COLLAPSE_THRESHOLD {
            let head_end = find_nth_sibling_end(&lines, i, indent, role, COLLAPSE_KEEP_HEAD);
            let tail_start = find_last_n_sibling_start(&lines, j, indent, role, COLLAPSE_KEEP_TAIL);
            out.extend(lines[i..head_end].iter().map(|l| l.to_string()));
            out.push(format!(
                "{indent}... [{} similar \"{role}\" items omitted by 9router bridge]",
                group_len - COLLAPSE_KEEP_HEAD - COLLAPSE_KEEP_TAIL
            ));
            out.extend(lines[tail_start..j].iter().map(|l| l.to_string()));
        } else {
            out.extend(lines[i..j].iter().map(|l| l.to_string()));
        }
        i = j;
    }
    let mut joined = out.join("\n");
    if text.ends_with('\n') && !joined.is_empty() {
        joined.push('\n');
    }
    joined
}

fn find_nth_sibling_end(lines: &[&str], start: usize, indent: &str, role: &str, n: usize) -> usize {
    let mut count = 0;
    for (k, line) in lines.iter().enumerate().skip(start) {
        if let Some((ind, r)) = line_role(line)
            && ind == indent
            && r == role
        {
            count += 1;
            if count > n {
                return k;
            }
        }
    }
    lines.len()
}

fn find_last_n_sibling_start(
    lines: &[&str],
    end: usize,
    indent: &str,
    role: &str,
    n: usize,
) -> usize {
    let positions: Vec<usize> = lines[..end]
        .iter()
        .enumerate()
        .filter(|(_, line)| matches!(line_role(line), Some((ind, r)) if ind == indent && r == role))
        .map(|(k, _)| k)
        .collect();
    if positions.len() > n {
        positions[positions.len() - n]
    } else {
        end
    }
}
