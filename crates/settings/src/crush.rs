#![forbid(unsafe_code)]

//! Helpers + fs route handlers ported from
//! `src/app/api/cli-tools/crush-settings/route.js`: GET reads
//! `$XDG_CONFIG_HOME/crush/crush.json` (installed = `which crush` or
//! that file), DELETE edits it, POST writes it. Key resolution is
//! `resolveCliApiKey(apiKey)` (`route.js:112`): caller key wins, else
//! the first active dashboard API key from the `SqliteStore`.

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

fn config_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"));
    base.join("crush").join("crush.json")
}

fn config_dir() -> PathBuf {
    config_path()
        .parent()
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn path_str(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

fn read_config() -> Option<Value> {
    let content = std::fs::read_to_string(config_path()).ok()?;
    serde_json::from_str(&content).ok()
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
    Command::new(if cfg!(windows) { "where" } else { "which" })
        .arg(tool)
        .status()
        .is_ok_and(|s| s.success())
}

fn check_installed() -> bool {
    which_found("crush") || config_path().exists()
}

fn status_body(status: u32, body: Value) -> Value {
    json!({"status": status, "body": body})
}

/// `has9RouterConfig(settings)` (`base_url` spelling).
pub fn has_9_router_config(settings: &Value) -> bool {
    let Some(providers) = settings.get("providers").and_then(Value::as_object) else {
        return false;
    };
    if let Some(p) = providers.get("9router")
        && p.get("base_url")
            .and_then(Value::as_str)
            .is_some_and(|u| !u.is_empty())
    {
        return true;
    }
    providers.values().any(|prov| {
        prov.get("base_url")
            .and_then(Value::as_str)
            .is_some_and(|u| !u.is_empty() && u.contains("20128"))
    })
}

/// GET handler (`route.js:55`).
pub async fn get() -> Result<Value, String> {
    if !check_installed() {
        return Ok(json!({
            "installed": false,
            "config": null,
            "message": "Crush CLI is not installed",
        }));
    }
    let config = read_config();
    Ok(json!({
        "installed": true,
        "config": config.clone().unwrap_or(Value::Null),
        "has9Router": has_9_router_config(config.as_ref().unwrap_or(&Value::Null)),
        "configPath": path_str(&config_path()),
    }))
}

/// POST handler (`route.js:79`). Key resolution is
/// `resolveCliApiKey(apiKey)` (`resolveApiKey.js`): caller key wins,
/// else the first active dashboard API key, else `""`.
pub async fn post(request: Value) -> Result<Value, String> {
    post_with_store(request, crate::resolve_api_key::default_store().as_ref()).await
}

/// POST handler with an injected store (see `post`).
pub async fn post_with_store(
    request: Value,
    store: Option<&openproxy_db::sqlite_store::SqliteStore>,
) -> Result<Value, String> {
    let req = if request.is_object() {
        &request
    } else {
        &Value::Null
    };
    let Some(base_url) = req
        .get("baseUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Ok(status_body(
            400,
            json!({"error": {"message": "baseUrl is required"}}),
        ));
    };

    // resolveCliApiKey caller branch (resolveApiKey.js: clean caller key
    // wins, else first active dashboard key, else "").
    let api_key = crate::resolve_api_key::resolve_cli_api_key(
        req.get("apiKey").and_then(Value::as_str),
        store,
    );

    let fail = || json!({"error": {"message": "Failed to update crush settings"}});
    std::fs::create_dir_all(config_dir()).map_err(|_| fail().to_string())?;
    let mut existing = as_object(read_config());
    let providers = existing
        .entry("providers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !providers.is_object() {
        *providers = Value::Object(Map::new());
    }
    let normalized = if base_url.ends_with("/v1") {
        base_url.to_string()
    } else {
        format!("{base_url}/v1")
    };
    let model_id = req
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("provider/model-id");
    providers["9router"] = json!({
        "type": "openai-compat",
        "base_url": normalized,
        "api_key": api_key,
        "models": [{"id": model_id, "name": model_id, "context_window": 128000}],
    });
    write_json(&config_path(), &Value::Object(existing)).map_err(|_| fail().to_string())?;

    Ok(json!({
        "success": true,
        "message": "Crush settings applied successfully!",
        "configPath": path_str(&config_path()),
    }))
}

/// DELETE handler (`route.js:134`).
pub async fn delete() -> Result<Value, String> {
    let fail = || "Failed to reset crush settings".to_string();
    let Some(existing) = read_config() else {
        return Ok(json!({"success": true, "message": "No config file to reset"}));
    };
    let mut existing = as_object(Some(existing));
    if let Some(providers) = existing.get_mut("providers").and_then(Value::as_object_mut) {
        providers.shift_remove("9router");
    }
    if existing
        .get("providers")
        .and_then(Value::as_object)
        .is_some_and(|p| p.is_empty())
    {
        existing.shift_remove("providers");
    }
    write_json(&config_path(), &Value::Object(existing)).map_err(|_| fail())?;

    Ok(json!({
        "success": true,
        "message": "9Router removed from Crush",
    }))
}
