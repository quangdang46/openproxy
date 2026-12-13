#![forbid(unsafe_code)]

//! Helpers + fs route handlers ported from
//! `src/app/api/cli-tools/cline-settings/route.js`: GET reads
//! `~/.cline/data/globalState.json` (installed = `which cline` or that
//! file), POST writes globalState + secrets, DELETE resets both.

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
    home().join(".cline").join("data")
}

fn global_state_path() -> PathBuf {
    data_dir().join("globalState.json")
}

fn secrets_path() -> PathBuf {
    data_dir().join("secrets.json")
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

/// `readJson` (`route.js:38`): tolerant parse; missing/unparseable → None.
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

fn write_json(path: &PathBuf, v: &Value) -> Result<(), String> {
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
    which_found("cline") || global_state_path().exists()
}

fn req_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn status_body(status: u32, body: Value) -> Value {
    json!({"status": status, "body": body})
}

/// `has9RouterConfig(globalState)` (`route.js:47`) — openai provider
/// in act/plan mode whose base URL looks local/9router.
pub fn has_9_router_config(global_state: &Value) -> bool {
    if matches!(global_state, Value::Null) {
        return false;
    }
    let is_open_ai = global_state.get("actModeApiProvider")
        == Some(&Value::String("openai".into()))
        || global_state.get("planModeApiProvider") == Some(&Value::String("openai".into()));
    let base_url = global_state
        .get("openAiBaseUrl")
        .and_then(Value::as_str)
        .unwrap_or_default();
    is_open_ai
        && (base_url.contains("localhost")
            || base_url.contains("127.0.0.1")
            || base_url.contains("9router"))
}

/// GET handler (`route.js:55`).
pub async fn get() -> Result<Value, String> {
    if !check_installed() {
        return Ok(json!({
            "installed": false,
            "settings": null,
            "message": "Cline CLI is not installed",
        }));
    }
    let global_state = read_json(&global_state_path());
    let pick = |key: &str| {
        global_state
            .as_ref()
            .and_then(|v| v.get(key))
            .cloned()
            .unwrap_or(Value::Null)
    };
    Ok(json!({
        "installed": true,
        "settings": {
            "actModeApiProvider": pick("actModeApiProvider"),
            "planModeApiProvider": pick("planModeApiProvider"),
            "openAiBaseUrl": pick("openAiBaseUrl"),
            "openAiModelId": pick("openAiModelId"),
        },
        "has9Router": has_9_router_config(global_state.as_ref().unwrap_or(&Value::Null)),
        "globalStatePath": path_str(&global_state_path()),
    }))
}

/// POST handler (`route.js:79`).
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
    let fail = || "Failed to update cline settings".to_string();
    std::fs::create_dir_all(data_dir()).map_err(|_| fail())?;

    // Cline expects base WITHOUT /v1.
    let normalized = base_url.strip_suffix("/v1").unwrap_or(base_url);
    let mut global_state = as_object(read_json(&global_state_path()));
    global_state.insert(
        "actModeApiProvider".to_string(),
        Value::String("openai".into()),
    );
    global_state.insert(
        "planModeApiProvider".to_string(),
        Value::String("openai".into()),
    );
    global_state.insert(
        "openAiBaseUrl".to_string(),
        Value::String(normalized.to_string()),
    );
    global_state.insert(
        "openAiModelId".to_string(),
        Value::String(model.to_string()),
    );
    global_state.insert(
        "planModeOpenAiModelId".to_string(),
        Value::String(model.to_string()),
    );
    write_json(&global_state_path(), &Value::Object(global_state)).map_err(|_| fail())?;

    let mut secrets = as_object(read_json(&secrets_path()));
    secrets.insert(
        "openAiApiKey".to_string(),
        Value::String(api_key.to_string()),
    );
    write_json(&secrets_path(), &Value::Object(secrets)).map_err(|_| fail())?;

    Ok(json!({
        "success": true,
        "message": "Cline settings applied successfully!",
        "globalStatePath": path_str(&global_state_path()),
    }))
}

/// DELETE handler (`route.js:110`).
pub async fn delete() -> Result<Value, String> {
    let fail = || "Failed to reset cline settings".to_string();
    let Some(state) = read_json(&global_state_path()) else {
        return Ok(json!({"success": true, "message": "No settings file to reset"}));
    };
    let mut global_state = as_object(Some(state));
    if global_state.get("actModeApiProvider") == Some(&Value::String("openai".into())) {
        global_state.shift_remove("openAiBaseUrl");
        global_state.shift_remove("openAiModelId");
        global_state.shift_remove("planModeOpenAiModelId");
        global_state.insert(
            "actModeApiProvider".to_string(),
            Value::String("cline".into()),
        );
        global_state.insert(
            "planModeApiProvider".to_string(),
            Value::String("cline".into()),
        );
    }
    write_json(&global_state_path(), &Value::Object(global_state)).map_err(|_| fail())?;

    let mut secrets = as_object(read_json(&secrets_path()));
    secrets.shift_remove("openAiApiKey");
    write_json(&secrets_path(), &Value::Object(secrets)).map_err(|_| fail())?;

    Ok(json!({
        "success": true,
        "message": "9Router settings removed from Cline",
    }))
}
