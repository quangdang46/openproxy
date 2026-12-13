#![forbid(unsafe_code)]

//! Helpers + fs route handlers ported from
//! `src/app/api/cli-tools/copilot-settings/route.js`: GET/DELETE read
//! VS Code `chatLanguageModels.json`; POST writes it. Key resolution
//! is `resolveCliApiKey(apiKey)` (`route.js:85`): caller key wins,
//! else the first active dashboard API key from the `SqliteStore`.

use serde_json::{Value, json};
use std::path::PathBuf;

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .unwrap_or_default()
}

fn config_path() -> PathBuf {
    if cfg!(windows) {
        let base = std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(home);
        base.join("Code")
            .join("User")
            .join("chatLanguageModels.json")
    } else if cfg!(target_os = "macos") {
        home()
            .join("Library")
            .join("Application Support")
            .join("Code")
            .join("User")
            .join("chatLanguageModels.json")
    } else {
        home()
            .join(".config")
            .join("Code")
            .join("User")
            .join("chatLanguageModels.json")
    }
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

/// `readConfig` (`route.js:21`): tolerant parse; missing/unparseable → None.
fn read_config() -> Option<Value> {
    let content = std::fs::read_to_string(config_path()).ok()?;
    serde_json::from_str(&strip_trailing_commas(&content)).ok()
}

fn write_config(v: &Value, mkdir_parent: bool) -> Result<(), String> {
    let path = config_path();
    if mkdir_parent && let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| e.to_string())
}

fn status_body(status: u32, body: Value) -> Value {
    json!({"status": status, "body": body})
}

/// `get9RouterEntry(config)` — first entry named `9Router`, or None.
pub fn get_9_router_entry(config: &Value) -> Option<Value> {
    let arr = config.as_array()?;
    arr.iter()
        .find(|e| e.get("name") == Some(&Value::String("9Router".into())))
        .cloned()
}

/// `has9RouterConfig(config)` — array contains a `9Router` entry.
pub fn has_9_router_config(config: &Value) -> bool {
    get_9_router_entry(config).is_some()
}

/// GET handler (`route.js:45`).
pub async fn get() -> Result<Value, String> {
    let config = read_config();
    let entry = config.as_ref().and_then(get_9_router_entry);
    let first_model = entry
        .as_ref()
        .and_then(|e| e.get("models"))
        .and_then(Value::as_array)
        .and_then(|a| a.first());
    let field = |key: &str| {
        first_model
            .and_then(|m| m.get(key))
            .cloned()
            .unwrap_or(Value::Null)
    };
    Ok(json!({
        "installed": true,
        "config": config.clone().unwrap_or(Value::Null),
        "has9Router": has_9_router_config(config.as_ref().unwrap_or(&Value::Null)),
        "configPath": path_str(&config_path()),
        "currentModel": field("id"),
        "currentUrl": field("url"),
    }))
}

/// POST handler (`route.js:65`). Key resolution is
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
    let base_url = req
        .get("baseUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let models = req.get("models").and_then(Value::as_array);
    if base_url.is_none() || models.is_none_or(|m| m.is_empty()) {
        return Ok(status_body(
            400,
            json!({"error": "baseUrl and models are required"}),
        ));
    }
    let base_url = base_url.unwrap();
    let models = models.unwrap();

    // resolveCliApiKey caller branch (resolveApiKey.js: clean caller key
    // wins, else first active dashboard key, else "").
    let api_key = crate::resolve_api_key::resolve_cli_api_key(
        req.get("apiKey").and_then(Value::as_str),
        store,
    );

    let fail = || "Failed to update copilot settings".to_string();
    let mut config: Vec<Value> = match read_config() {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    };
    let endpoint_url = format!("{base_url}/chat/completions#models.ai.azure.com");
    let new_entry = json!({
        "name": "9Router",
        "vendor": "azure",
        "apiKey": api_key,
        "models": models.iter().map(|id| json!({
            "id": id,
            "name": id,
            "url": endpoint_url,
            "toolCalling": true,
            "vision": false,
            "maxInputTokens": 128000,
            "maxOutputTokens": 16000,
        })).collect::<Vec<_>>(),
    });
    match config
        .iter()
        .position(|e| e.get("name") == Some(&Value::String("9Router".into())))
    {
        Some(idx) => config[idx] = new_entry,
        None => config.push(new_entry),
    }
    write_config(&Value::Array(config), true).map_err(|_| fail())?;

    Ok(json!({
        "success": true,
        "message": "Copilot settings applied! Reload VS Code to take effect.",
        "configPath": path_str(&config_path()),
    }))
}

/// DELETE handler (`route.js:124`).
pub async fn delete() -> Result<Value, String> {
    let fail = || "Failed to reset copilot settings".to_string();
    // JS: ENOENT → "No config file to reset"; other read errors throw → 500.
    // (Parse failure is caught by the inner try in JS, yielding [].)
    let raw = match std::fs::read_to_string(config_path()) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({"success": true, "message": "No config file to reset"}));
        }
        Err(_) => {
            return Ok(status_body(
                500,
                json!({"error": "Failed to reset copilot settings"}),
            ));
        }
    };
    let config: Vec<Value> = match serde_json::from_str(&raw) {
        Ok(Value::Array(a)) => a,
        _ => Vec::new(),
    };
    let kept: Vec<Value> = config
        .into_iter()
        .filter(|e| e.get("name") != Some(&Value::String("9Router".into())))
        .collect();
    write_config(&Value::Array(kept), false).map_err(|_| fail())?;

    Ok(json!({
        "success": true,
        "message": "9Router removed from Copilot config",
    }))
}
