#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

fn home_dir() -> PathBuf {
    if let Ok(h) = std::env::var("HOME")
        && !h.is_empty()
    {
        return PathBuf::from(h);
    }
    if let Ok(h) = std::env::var("USERPROFILE")
        && !h.is_empty()
    {
        return PathBuf::from(h);
    }
    PathBuf::new()
}

fn claude_dir() -> PathBuf {
    home_dir().join(".claude")
}

fn settings_path() -> PathBuf {
    claude_dir().join("settings.json")
}

fn claude_json_path() -> PathBuf {
    home_dir().join(".claude.json")
}

/// JSONC trailing-comma strip (`/,(\\s*[}\\]])/g` → `$1`), as in the JS
/// readSettings/readClaudeJson helpers.
fn strip_trailing_commas(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let chars: Vec<char> = content.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ',' {
            let mut j = i + 1;
            let mut ws = String::new();
            while j < chars.len() && chars[j].is_whitespace() {
                ws.push(chars[j]);
                j += 1;
            }
            if j < chars.len() && (chars[j] == '}' || chars[j] == ']') {
                out.push_str(&ws);
                out.push(chars[j]);
                i = j + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// `readSettings` — parse settings.json (trailing commas tolerated);
/// unparseable/missing reads as null.
fn read_settings() -> Option<Value> {
    let content = std::fs::read_to_string(settings_path()).ok()?;
    serde_json::from_str(&strip_trailing_commas(&content)).ok()
}

/// `readClaudeJson` — same tolerance for ~/.claude.json.
fn read_claude_json() -> Option<Value> {
    let content = std::fs::read_to_string(claude_json_path()).ok()?;
    serde_json::from_str(&strip_trailing_commas(&content)).ok()
}

/// `writeClaudeJsonMcp(mcpServers)`: merge when non-empty; otherwise
/// remove `exa` (and the key entirely when it becomes empty).
fn write_claude_json_mcp(mcp_servers: Option<Value>) -> Result<(), String> {
    let path = claude_json_path();
    let mut data: Value = match std::fs::read_to_string(&path) {
        Ok(c) => {
            serde_json::from_str(&c).map_err(|e| format!("Failed to parse claude.json: {e}"))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(format!("Failed to read claude.json: {e}")),
    };
    let data = data
        .as_object_mut()
        .ok_or_else(|| "claude.json root is not an object".to_string())?;
    let has_entries = mcp_servers
        .as_ref()
        .and_then(Value::as_object)
        .is_some_and(|o| !o.is_empty());
    if has_entries {
        let incoming = mcp_servers.unwrap();
        let existing = data
            .entry("mcpServers".to_string())
            .or_insert_with(|| json!({}));
        if let (Some(dst), Some(src)) = (existing.as_object_mut(), incoming.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
    } else if let Some(servers) = data.get_mut("mcpServers").and_then(Value::as_object_mut) {
        servers.shift_remove("exa");
        if servers.is_empty() {
            data.shift_remove("mcpServers");
        }
    }
    let text =
        serde_json::to_string_pretty(&Value::Object(data.clone())).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| format!("Failed to write claude.json: {e}"))
}

/// `checkClaudeInstalled`: `which claude` (or `where` on Windows),
/// falling back to the settings file existing. ponytail: shells out via
/// `std::process::Command` instead of exec — same PATH semantics.
fn check_claude_installed() -> bool {
    let cmd = if cfg!(windows) { "where" } else { "which" };
    let ok = std::process::Command::new(cmd)
        .arg("claude")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    ok || settings_path().exists()
}

fn read_settings_strict() -> Result<Option<Value>, String> {
    match std::fs::read_to_string(settings_path()) {
        Ok(c) => Ok(Some(
            serde_json::from_str(&c).map_err(|e| format!("Failed to parse settings: {e}"))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Failed to read settings: {e}")),
    }
}

fn write_json_pretty(path: &Path, value: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| e.to_string())
}

const RESET_ENV_KEYS: &[&str] = &[
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "API_TIMEOUT_MS",
    "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
];

/// Exa plugin transport/url — `DEFAULT_PLUGINS` entry named `exa`
/// (`coworkPlugins.js:5-13`).
pub const EXA_TRANSPORT: &str = "http";
pub const EXA_URL: &str = "https://mcp.exa.ai/mcp";

/// `buildExaMcpEntry()` (`route.js:15`).
pub fn build_exa_mcp_entry() -> Value {
    json!({"type": EXA_TRANSPORT, "url": EXA_URL})
}

/// `has9Router = !!(settings?.env?.ANTHROPIC_BASE_URL)` (`route.js:104`).
pub fn has_9_router(settings: &Value) -> bool {
    settings
        .get("env")
        .and_then(|e| e.get("ANTHROPIC_BASE_URL"))
        .is_some_and(|v| match v {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
            Value::String(s) => !s.is_empty(),
            _ => true,
        })
}

/// GET (`route.js`): installed flag, settings, has9Router, exa flag.
pub async fn get() -> Result<Value, String> {
    if !check_claude_installed() {
        return Ok(json!({
            "installed": false,
            "settings": null,
            "message": "Claude CLI is not installed",
        }));
    }
    let settings = read_settings().unwrap_or(Value::Null);
    let has9 = has_9_router(&settings);
    let claude_json = read_claude_json();
    let exa_enabled = claude_json
        .as_ref()
        .and_then(|c| c.get("mcpServers"))
        .and_then(|m| m.get("exa"))
        .is_some_and(|v| !v.is_null());
    Ok(json!({
        "installed": true,
        "settings": settings,
        "has9Router": has9,
        "exaMcpEnabled": exa_enabled,
        "settingsPath": settings_path().to_string_lossy(),
    }))
}

/// POST (`route.js`): merge env into ~/.claude/settings.json + Exa toggle.
pub async fn post(request: Value) -> Result<Value, String> {
    let env = request.get("env");
    if !env.is_some_and(Value::is_object) {
        return Err("Invalid env object".to_string());
    }
    let mut env = env.unwrap().clone();
    let exa_enabled = request
        .get("exaMcpEnabled")
        .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
    let auto_compact = request.get("autoCompactWindow").cloned();

    std::fs::create_dir_all(claude_dir())
        .map_err(|e| format!("Failed to update claude settings: {e}"))?;
    let mut current = match read_settings_strict()? {
        Some(v) => v,
        None => json!({}),
    };
    if !current.is_object() {
        current = json!({});
    }
    // Keep an existing token; drop the incoming one when present.
    let has_token = current
        .get("env")
        .and_then(|e| e.get("ANTHROPIC_AUTH_TOKEN"))
        .is_some_and(|v| !v.is_null());
    if has_token && let Some(obj) = env.as_object_mut() {
        obj.shift_remove("ANTHROPIC_AUTH_TOKEN");
    }
    // Normalize ANTHROPIC_BASE_URL to a /v1 suffix.
    if let Some(obj) = env.as_object_mut()
        && let Some(url) = obj
            .get("ANTHROPIC_BASE_URL")
            .and_then(Value::as_str)
            .map(str::to_string)
        && !url.is_empty()
        && !url.ends_with("/v1")
    {
        obj.insert(
            "ANTHROPIC_BASE_URL".to_string(),
            Value::String(format!("{url}/v1")),
        );
    }

    let mut merged_env = current
        .get("env")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(src) = env.as_object() {
        for (k, v) in src {
            merged_env.insert(k.clone(), v.clone());
        }
    }
    let obj = current.as_object_mut().expect("object");
    obj.insert("hasCompletedOnboarding".to_string(), Value::Bool(true));
    match auto_compact {
        Some(v)
            if !matches!(v, Value::Null | Value::Bool(false))
                && v.as_str().is_some_and(|s| !s.is_empty()) =>
        {
            let s = v.as_str().unwrap().to_string();
            merged_env.insert(
                "CLAUDE_CODE_AUTO_COMPACT_WINDOW".to_string(),
                Value::String(s),
            );
        }
        Some(Value::Number(n)) => {
            merged_env.insert(
                "CLAUDE_CODE_AUTO_COMPACT_WINDOW".to_string(),
                Value::String(n.to_string()),
            );
        }
        _ => {
            merged_env.shift_remove("CLAUDE_CODE_AUTO_COMPACT_WINDOW");
        }
    }
    obj.insert("env".to_string(), Value::Object(merged_env));
    write_json_pretty(&settings_path(), &current)
        .map_err(|e| format!("Failed to update claude settings: {e}"))?;

    if exa_enabled {
        write_claude_json_mcp(Some(json!({"exa": build_exa_mcp_entry()})))?;
    } else {
        write_claude_json_mcp(None)?;
    }
    Ok(json!({"success": true, "message": "Settings updated successfully"}))
}

/// DELETE (`route.js`): reset env fields + remove Exa MCP entry.
pub async fn delete() -> Result<Value, String> {
    let mut current = match read_settings_strict()? {
        Some(v) => v,
        None => {
            return Ok(json!({"success": true, "message": "No settings file to reset"}));
        }
    };
    if let Some(env) = current.get_mut("env").and_then(Value::as_object_mut) {
        for key in RESET_ENV_KEYS {
            env.shift_remove(*key);
        }
        if env.is_empty() {
            current.as_object_mut().expect("object").shift_remove("env");
        }
    }
    write_claude_json_mcp(None)?;
    write_json_pretty(&settings_path(), &current)
        .map_err(|e| format!("Failed to reset claude settings: {e}"))?;
    Ok(json!({"success": true, "message": "Settings reset successfully"}))
}

// ponytail: warn-free anchor for Map import used by json! expansion paths.
#[allow(dead_code)]
fn _anchor() -> Map<String, Value> {
    Map::new()
}
