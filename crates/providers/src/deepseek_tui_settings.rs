#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};
use std::path::PathBuf;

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

fn deepseek_dir() -> PathBuf {
    home_dir().join(".deepseek")
}

fn config_path() -> PathBuf {
    deepseek_dir().join("config.toml")
}

const DEFAULT_CONFIG: &str = "provider = \"deepseek\"\n";

/// `parseToml` — section + `key = "value"` / bare pairs into a nested
/// object keyed by the literal section name (`providers.openai`).
fn parse_toml(content: &str) -> Value {
    let mut result = Map::new();
    let mut current_section: Option<String> = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let name = trimmed[1..trimmed.len() - 1].to_string();
            if !result.contains_key(&name) {
                result.insert(name.clone(), Value::Object(Map::new()));
            }
            current_section = Some(name);
            continue;
        }
        let Some((key, raw)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            continue;
        }
        let raw = raw.trim();
        let value = if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
            raw[1..raw.len() - 1].to_string()
        } else {
            raw.to_string()
        };
        match &current_section {
            Some(section) => {
                if let Some(obj) = result.get_mut(section).and_then(Value::as_object_mut) {
                    obj.insert(key.to_string(), Value::String(value));
                }
            }
            None => {
                result.insert(key.to_string(), Value::String(value));
            }
        }
    }
    Value::Object(result)
}

fn read_config_toml() -> Result<String, String> {
    match std::fs::read_to_string(config_path()) {
        Ok(c) => Ok(c),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("Failed to check deepseek-tui settings: {e}")),
    }
}

fn check_installed() -> bool {
    let cmd = if cfg!(windows) { "where" } else { "which" };
    let ok = std::process::Command::new(cmd)
        .arg("deepseek")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    ok || config_path().exists()
}

/// `has9RouterConfig(config)` — provider is `openai` with a local
/// `base_url` (`localhost|127.0.0.1|0.0.0.0`).
pub fn has_9_router_config(config: &Value) -> bool {
    if config.get("provider") != Some(&Value::String("openai".into())) {
        return false;
    }
    let Some(url) = config
        .get("providers.openai")
        .and_then(|s| s.get("base_url"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    url.contains("localhost") || url.contains("127.0.0.1") || url.contains("0.0.0.0")
}

/// `build9RouterConfig(baseUrl, apiKey, model)` — TOML template
/// with `/v1` normalisation, reproduced byte-for-byte.
pub fn build_9_router_config(base_url: &str, api_key: &str, model: &str) -> String {
    let normalized = if base_url.ends_with("/v1") {
        base_url.to_string()
    } else {
        format!("{base_url}/v1")
    };
    format!(
        "provider = \"openai\"\n\n[providers.openai]\nbase_url = \"{normalized}\"\napi_key = \"{api_key}\"\nmodel = \"{model}\"\n"
    )
}

/// GET (`route.js`): installed flag, parsed config, has9Router.
pub async fn get() -> Result<Value, String> {
    if !check_installed() {
        return Ok(json!({
            "installed": false,
            "settings": null,
            "message": "DeepSeek TUI is not installed",
        }));
    }
    let toml = read_config_toml()?;
    let config = parse_toml(&toml);
    Ok(json!({
        "installed": true,
        "settings": config.clone(),
        "has9Router": has_9_router_config(&config),
        "configPath": config_path().to_string_lossy(),
    }))
}

/// POST (`route.js`): write the 9Router TOML config. The JS route
/// resolves an empty/`sk_9router` key against the DB (`resolveCliApiKey`);
/// here the caller's key is used with the placeholder dropped to empty
/// — DB key lookup stays with the caller.
pub async fn post(request: Value) -> Result<Value, String> {
    let base_url = request.get("baseUrl").and_then(Value::as_str);
    let model = request.get("model").and_then(Value::as_str);
    let (Some(base_url), Some(model)) = (base_url, model) else {
        return Err("baseUrl and model are required".to_string());
    };
    if base_url.is_empty() || model.is_empty() {
        return Err("baseUrl and model are required".to_string());
    }
    let api_key = request
        .get("apiKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let api_key = if api_key == "sk_9router" { "" } else { api_key };
    std::fs::create_dir_all(deepseek_dir())
        .map_err(|e| format!("Failed to update deepseek-tui settings: {e}"))?;
    let content = build_9_router_config(base_url, api_key, model);
    std::fs::write(config_path(), content)
        .map_err(|e| format!("Failed to update deepseek-tui settings: {e}"))?;
    Ok(json!({
        "success": true,
        "message": "DeepSeek TUI settings applied successfully!",
        "configPath": config_path().to_string_lossy(),
    }))
}

/// DELETE (`route.js`): reset the config to provider defaults.
pub async fn delete() -> Result<Value, String> {
    let path = config_path();
    if !path.exists() {
        return Ok(json!({"success": true, "message": "No config file to reset"}));
    }
    std::fs::write(&path, DEFAULT_CONFIG)
        .map_err(|e| format!("Failed to reset deepseek-tui settings: {e}"))?;
    Ok(json!({
        "success": true,
        "message": "9router config reset to DeepSeek defaults",
    }))
}
