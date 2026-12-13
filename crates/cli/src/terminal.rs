//! Pure core ported from `cli/src/cli/terminalUI.js`
//! (`renderHeader` text shaping + header placeholder) +
//! round-3 `startTerminalUI` menu loop with raw-mode IO and live
//! header fetch (SWR cache refresh loop not ported).
//!
//! The `keys`/`tunnel` inputs are the already-fetched API results
//! (parameters), matching `refreshHeaderBg` success/failure
//! fallbacks (`keys || []`, `tunnel || {}`).

#![forbid(unsafe_code)]

use serde_json::Value; // ponytail: `json` was unused in the source port too; dropped on merge.
/// One boxed main-menu action; returns continue?.
type MenuActionBox = Box<dyn FnMut(&mut dyn crate::menus::MenuIo) -> bool>;

/// ANSI palette (`terminalUI.js:8-14`).
pub mod colors {
    pub const RESET: &str = "\u{1b}[0m";
    pub const GREEN: &str = "\u{1b}[32m";
    pub const RED: &str = "\u{1b}[31m";
    pub const DIM: &str = "\u{1b}[2m";
    pub const CYAN: &str = "\u{1b}[36m";
}

/// `renderHeader(port, keys, tunnel)` (`terminalUI.js:21-38`):
/// tunnel-on when `tunnel.enabled === true` and `publicUrl`
/// present; keys list with first key inline, rest indented.
pub fn render_header(port: i64, keys: &Value, tunnel: &Value) -> String {
    let tunnel_on = tunnel.get("enabled") == Some(&Value::Bool(true))
        && tunnel.get("publicUrl").is_some_and(|u| {
            !u.is_null()
                && u != &Value::Bool(false)
                && !(u.is_string() && u.as_str().unwrap().is_empty())
        });
    let mut lines: Vec<String> = Vec::new();
    if tunnel_on {
        let public_url = tunnel
            .get("publicUrl")
            .and_then(Value::as_str)
            .unwrap_or("");
        let short_id = tunnel.get("shortId").cloned().unwrap_or(Value::Null);
        lines.push(format!(
            "Endpoint: {}{public_url}/v1{}",
            colors::GREEN,
            colors::RESET
        ));
        lines.push(format!(
            "Tunnel:   {green}ON{reset} {dim}({short}){reset}",
            green = colors::GREEN,
            reset = colors::RESET,
            dim = colors::DIM,
            short = js_string(&short_id)
        ));
    } else {
        lines.push(format!("Endpoint: http://localhost:{port}/v1"));
        lines.push(format!(
            "Tunnel:   {}OFF{}{} (local only){}",
            colors::RED,
            colors::RESET,
            colors::DIM,
            colors::RESET
        ));
    }
    let key_list: Vec<&Value> = keys
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    if key_list.is_empty() {
        lines.push(format!(
            "Key:      {dim}No API keys yet{reset}",
            dim = colors::DIM,
            reset = colors::RESET
        ));
    } else {
        for (i, k) in key_list.iter().enumerate() {
            let key = k.get("key").cloned().unwrap_or(Value::Null);
            if i == 0 {
                lines.push(format!(
                    "Key:      {cyan}{}{reset}",
                    js_string(&key),
                    cyan = colors::CYAN,
                    reset = colors::RESET
                ));
            } else {
                lines.push(format!(
                    "          {cyan}{}{reset}",
                    js_string(&key),
                    cyan = colors::CYAN,
                    reset = colors::RESET
                ));
            }
        }
    }
    lines.join("\n")
}

fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// First-render placeholder (`terminalUI.js:59`): the literal
/// three-line `...` header shown before the first refresh.
pub fn placeholder_header(port: i64) -> String {
    format!(
        "Endpoint: http://localhost:{port}/v1\nTunnel:   {}...{}\nKey:      {}...{}",
        colors::DIM,
        colors::RESET,
        colors::DIM,
        colors::RESET
    )
}

/// `startTerminalUI(port)` (`terminalUI.js:76-118`) with injected
/// IO + header data. Non-TTY: oracle `selectMenu` resolves -1 and
/// the menu returns immediately (no output loop).
pub fn start_terminal_ui_with_io(
    io: &mut dyn crate::menus::MenuIo,
    port: f64,
    keys: &Value,
    tunnel: &Value,
) -> Result<Value, String> {
    if !io.is_tty() {
        return Ok(serde_json::json!(-1));
    }
    let port_i = port as i64;
    let header = render_header(port_i, keys, tunnel);
    let bc = vec!["OpenProxy".to_string()];
    let labels = ["Providers", "API Keys", "Combos", "CLI Tools", "Settings"];
    let mut actions: Vec<MenuActionBox> = vec![
        Box::new(|io| {
            let _ = crate::menus::show_providers_menu_with_io(
                io,
                Some(vec!["OpenProxy".into(), "Providers".into()]),
            );
            true
        }),
        Box::new(move |io| {
            let _ = crate::menus::show_api_keys_menu_with_io(
                io,
                port,
                Some(vec!["OpenProxy".into(), "API Keys".into()]),
            );
            true
        }),
        Box::new(|io| {
            let _ = crate::menus::show_combos_menu_with_io(
                io,
                Some(vec!["OpenProxy".into(), "Combos".into()]),
            );
            true
        }),
        Box::new(move |io| {
            let _ = crate::menus::show_cli_tools_menu_with_io(
                io,
                port,
                Some(vec!["OpenProxy".into(), "CLI Tools".into()]),
            );
            true
        }),
        Box::new(|io| {
            let _ = crate::menus::show_settings_menu_with_io(
                io,
                Some(vec!["OpenProxy".into(), "Settings".into()]),
            );
            true
        }),
    ];
    let mut items: Vec<crate::menus::MenuItem<'_>> = labels
        .iter()
        .zip(actions.iter_mut())
        .map(|(l, f)| {
            (
                l.to_string(),
                f.as_mut() as &mut dyn FnMut(&mut dyn crate::menus::MenuIo) -> bool,
            )
        })
        .collect();
    crate::menus::show_menu_with_back(
        io,
        "\u{1f4e1} OpenProxy Terminal UI",
        &header,
        &bc,
        "\u{2190} Back to Interface Menu",
        &mut items,
    );
    Ok(serde_json::json!(-1))
}

/// `startTerminalUI` — real stdin/stdout with raw-mode menus;
/// header data fetched from the local dashboard API (best-effort:
/// placeholder shapes when the server is unreachable). Non-TTY
/// returns -1 without touching the network (oracle behavior).
pub fn start_terminal_ui(port: f64) -> Result<Value, String> {
    let mut io = crate::menus::StdMenuIo::new();
    use crate::menus::MenuIo as _;
    if !io.is_tty() {
        return Ok(serde_json::json!(-1));
    }
    let client = crate::api::HttpApiClient::new(if port > 0.0 { port as u16 } else { 20128 });
    let keys = client
        .execute(&crate::api::get_api_keys())
        .pointer("/data/keys")
        .cloned()
        .unwrap_or_else(|| Value::Array(vec![]));
    let tunnel = client
        .execute(&crate::api::get_tunnel_status())
        .get("data")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    start_terminal_ui_with_io(&mut io, port, &keys, &tunnel)
}
