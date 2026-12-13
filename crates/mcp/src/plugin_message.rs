#![forbid(unsafe_code)]

//! Pure cores ported from
//! `src/app/api/mcp/[plugin]/message/route.js` (unknown-plugin
//! 404 body + error body) plus the plugin registry.
//!
//! `browsermcp` used to be an external-tool plugin (oracle
//! `LOCAL_STDIO_PLUGINS`): it spawned `npx -y @browsermcp/mcp@latest`,
//! a Node.js runtime dependency in the final product path. It is now
//! implemented natively in-process — see [`crate::browsermcp`] — and
//! nothing in this crate spawns a process. The server crate
//! (`mcp_routes`) supplies the pooled-CDP browser backend; this
//! crate-level handler has no browser backend, so `initialize` /
//! `tools/list` answer normally and `tools/call` fails with an
//! explicit error naming the Chrome/Chromium requirement — never a
//! fake success.

use crate::browsermcp::{BrowserBackend, BrowserMcpServer, Screenshot};
use serde_json::{Value, json};
use std::sync::Mutex;

/// Unknown-plugin rejection (`route.js:9-11`).
pub fn unknown_plugin_body(plugin: &str) -> (u16, Value) {
    (404, json!({"error": format!("Unknown plugin: {plugin}")}))
}

/// Catch body (`route.js:17`): parse/send failure message.
pub fn error_body(message: Option<&str>) -> (u16, Value) {
    (500, json!({"error": message.unwrap_or("")}))
}

/// Local plugins served natively in-process (oracle
/// `coworkPlugins.js` `LOCAL_STDIO_PLUGINS`, minus the stdio child).
pub const LOCAL_PLUGINS: &[&str] = &["browsermcp"];

pub fn find_plugin(name: &str) -> Option<&'static str> {
    LOCAL_PLUGINS.iter().find(|n| **n == name).copied()
}

/// Error every tool call gets when no browser backend is wired.
/// Names the actual requirement (a Chrome/Chromium binary for the
/// pooled CDP browser), not Node/`npx`.
pub const NO_BROWSER_BACKEND: &str = "browsermcp requires a Chrome/Chromium browser: \
    no browser backend is available in this context (the server supplies a pooled \
    CDP browser; install Chrome/Chromium or set OPENPROXY_BROWSER_BIN/CHROME_PATH)";

/// Backend placeholder for contexts without a browser: construction
/// itself fails, so the engine reports [`NO_BROWSER_BACKEND`].
struct UnavailableBackend;

impl BrowserBackend for UnavailableBackend {
    fn navigate(&mut self, _url: &str) -> Result<String, String> {
        Err(NO_BROWSER_BACKEND.to_string())
    }
    fn snapshot(&mut self) -> Result<String, String> {
        Err(NO_BROWSER_BACKEND.to_string())
    }
    fn click(&mut self, _element: Option<&str>, _reference: &str) -> Result<String, String> {
        Err(NO_BROWSER_BACKEND.to_string())
    }
    fn type_text(
        &mut self,
        _element: Option<&str>,
        _reference: &str,
        _text: &str,
        _submit: bool,
    ) -> Result<String, String> {
        Err(NO_BROWSER_BACKEND.to_string())
    }
    fn screenshot(&mut self) -> Result<Screenshot, String> {
        Err(NO_BROWSER_BACKEND.to_string())
    }
    fn console_logs(&mut self) -> Result<String, String> {
        Err(NO_BROWSER_BACKEND.to_string())
    }
    fn wait(&mut self, _seconds: f64) -> Result<String, String> {
        Err(NO_BROWSER_BACKEND.to_string())
    }
    fn press_key(&mut self, _key: &str) -> Result<String, String> {
        Err(NO_BROWSER_BACKEND.to_string())
    }
    fn go_back(&mut self) -> Result<String, String> {
        Err(NO_BROWSER_BACKEND.to_string())
    }
    fn go_forward(&mut self) -> Result<String, String> {
        Err(NO_BROWSER_BACKEND.to_string())
    }
}

type NativeServer =
    BrowserMcpServer<fn() -> Result<UnavailableBackend, String>, UnavailableBackend>;

fn native_server() -> &'static Mutex<NativeServer> {
    static SERVER: std::sync::OnceLock<Mutex<NativeServer>> = std::sync::OnceLock::new();
    SERVER.get_or_init(|| {
        Mutex::new(BrowserMcpServer::new(
            || Err(NO_BROWSER_BACKEND.to_string()),
        ))
    })
}

/// POST handler (`route.js`): unknown plugin 404, success 202.
/// `request` = body (or `{body}`), `arg1` = plugin name string or
/// `{plugin}`. Unlike the oracle (202 with the reply arriving over
/// SSE from the child), the native handler returns the JSON-RPC
/// reply in `body` (`null` for notifications); the server bridge
/// still delivers replies over SSE.
pub async fn post(request: Value, arg1: Value) -> Result<Value, String> {
    let plugin = match &arg1 {
        Value::String(s) => s.clone(),
        _ => arg1
            .get("plugin")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    };
    if find_plugin(&plugin).is_none() {
        let (status, body) = unknown_plugin_body(&plugin);
        return Ok(json!({"status": status, "body": body}));
    }
    let payload = request.get("body").cloned().unwrap_or(request);
    let reply = native_server()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .handle(&payload);
    Ok(json!({"status": 202, "body": reply.unwrap_or(Value::Null)}))
}
