#![forbid(unsafe_code)]

//! Helpers + fs route handlers ported from
//! `src/app/api/cli-tools/kilo-settings/route.js`: GET reads
//! `~/.local/share/kilo/auth.json` (installed = `which kilo` or that
//! file), POST writes the `openai-compatible` entry plus a best-effort
//! VS Code settings update, DELETE removes both entries.

use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::process::Command;

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .unwrap_or_default()
}

fn data_dir() -> PathBuf {
    home().join(".local").join("share").join("kilo")
}

fn auth_path() -> PathBuf {
    data_dir().join("auth.json")
}

fn vscode_settings_path() -> PathBuf {
    home()
        .join(".config")
        .join("Code")
        .join("User")
        .join("settings.json")
}

fn path_str(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

/// JS `content.replace(/,(\s*[}\]])/g, "$1")` byte scan (ASCII-safe:
/// UTF-8 continuation bytes are never ASCII punctuation).
fn strip_trailing_commas(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    for (i, &c) in b.iter().enumerate() {
        if c == b',' {
            let mut j = i + 1;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < b.len() && (b[j] == b'}' || b[j] == b']') {
                continue;
            }
        }
        out.push(c);
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `readJson` (`route.js:35`): tolerant parse; missing/unparseable → None.
fn read_json(path: &PathBuf) -> Option<Value> {
    let content = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&strip_trailing_commas(&content)).ok()
}

fn as_object(v: Option<Value>) -> Map<String, Value> {
    match v {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

/// `fs.writeFile(path, JSON.stringify(v, null, 2))`; parents are only
/// created where the JS handler mkdirs first.
fn write_json(path: &PathBuf, v: &Value, mkdir_parent: bool) -> Result<(), String> {
    if mkdir_parent && let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| e.to_string())
}

fn which_found(tool: &str) -> bool {
    let mut cmd = Command::new(if cfg!(windows) { "where" } else { "which" });
    cmd.arg(tool);
    if cfg!(windows)
        && let Some(appdata) = std::env::var_os("APPDATA")
    {
        let mut path_val = appdata;
        path_val.push("\\npm");
        if let Some(old) = std::env::var_os("PATH") {
            path_val.push(";");
            path_val.push(old);
        }
        cmd.env("PATH", path_val);
    }
    cmd.status().is_ok_and(|s| s.success())
}

fn check_installed() -> bool {
    which_found("kilo") || auth_path().exists()
}

fn req_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn status_body(status: u32, body: Value) -> Value {
    json!({"status": status, "body": body})
}

/// `has9RouterConfig(auth)` (`route.js:47`) — `openai-compatible`
/// or `9router` entry whose baseUrl/baseURL looks local/9router.
pub fn has_9_router_config(auth: &Value) -> bool {
    if matches!(auth, Value::Null) {
        return false;
    }
    let Some(entry) = auth
        .get("openai-compatible")
        .or_else(|| auth.get("9router"))
    else {
        return false;
    };
    let base_url = entry
        .get("baseUrl")
        .or_else(|| entry.get("baseURL"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    base_url.contains("localhost") || base_url.contains("127.0.0.1") || base_url.contains("9router")
}

/// GET handler (`route.js:55`).
pub async fn get() -> Result<Value, String> {
    if !check_installed() {
        return Ok(json!({
            "installed": false,
            "settings": null,
            "message": "Kilo Code CLI is not installed",
        }));
    }
    let auth = read_json(&auth_path());
    let keys: Vec<Value> = match &auth {
        Some(Value::Object(m)) => m.keys().map(|k| Value::String(k.clone())).collect(),
        _ => Vec::new(),
    };
    let has = has_9_router_config(auth.as_ref().unwrap_or(&Value::Null));
    Ok(json!({
        "installed": true,
        "settings": {"auth": keys},
        "has9Router": has,
        "authPath": path_str(&auth_path()),
    }))
}

/// POST handler (`route.js:74`).
pub async fn post(request: Value) -> Result<Value, String> {
    let req = if request.is_object() {
        &request
    } else {
        &Value::Null
    };
    let (Some(base_url), Some(api_key), Some(model)) = (
        req_str(req, "baseUrl"),
        req_str(req, "apiKey"),
        req_str(req, "model"),
    ) else {
        return Ok(status_body(
            400,
            json!({"error": "baseUrl, apiKey and model are required"}),
        ));
    };
    let fail = || "Failed to update kilo settings".to_string();
    std::fs::create_dir_all(data_dir()).map_err(|_| fail())?;
    let normalized = if base_url.ends_with("/v1") {
        base_url.to_string()
    } else {
        format!("{base_url}/v1")
    };
    let mut auth = as_object(read_json(&auth_path()));
    auth.insert(
        "openai-compatible".to_string(),
        json!({
            "type": "api-key",
            "apiKey": api_key,
            "baseUrl": normalized,
            "model": model,
        }),
    );
    write_json(&auth_path(), &Value::Object(auth), false).map_err(|_| fail())?;

    // Best-effort: update VS Code extension settings (no mkdir in JS).
    let mut vscode = as_object(read_json(&vscode_settings_path()));
    vscode.insert(
        "kilocode.customProvider".to_string(),
        json!({"name": "9Router", "baseURL": normalized, "apiKey": api_key}),
    );
    vscode.insert(
        "kilocode.defaultModel".to_string(),
        Value::String(model.to_string()),
    );
    let _ = write_json(&vscode_settings_path(), &Value::Object(vscode), false);

    Ok(json!({
        "success": true,
        "message": "Kilo Code settings applied successfully!",
        "authPath": path_str(&auth_path()),
    }))
}

/// DELETE handler (`route.js:109`).
pub async fn delete() -> Result<Value, String> {
    let fail = || "Failed to reset kilo settings".to_string();
    let Some(auth) = read_json(&auth_path()) else {
        return Ok(json!({"success": true, "message": "No settings file to reset"}));
    };
    let mut auth = as_object(Some(auth));
    auth.shift_remove("openai-compatible");
    auth.shift_remove("9router");
    write_json(&auth_path(), &Value::Object(auth), false).map_err(|_| fail())?;

    if let Some(vscode) = read_json(&vscode_settings_path()) {
        let mut vscode = as_object(Some(vscode));
        vscode.shift_remove("kilocode.customProvider");
        vscode.shift_remove("kilocode.defaultModel");
        let _ = write_json(&vscode_settings_path(), &Value::Object(vscode), false);
    }

    Ok(json!({
        "success": true,
        "message": "9Router settings removed from Kilo Code",
    }))
}
