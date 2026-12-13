#![forbid(unsafe_code)]

//! Helpers + fs route handlers ported from
//! `src/app/api/cli-tools/pi-settings/route.js`: GET reads
//! `~/.pi/agent/models.json` (installed = `which pi` or either pi
//! models path), DELETE edits it, POST writes it. Key resolution is
//! `apiKey || existingProvider.apiKey || resolveCliApiKey(null)`
//! (`route.js:171`); the DB branch reads the first active dashboard
//! API key via `crate::resolve_api_key` (`SqliteStore`).

use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .unwrap_or_default()
}

fn agent_models_path() -> PathBuf {
    home().join(".pi").join("agent").join("models.json")
}

fn root_models_path() -> PathBuf {
    home().join(".pi").join("models.json")
}

/// `resolveModelsJsonPath` (`route.js:50`): agent path if it exists,
/// else root path if it exists, else the agent path.
fn resolve_models_json_path() -> PathBuf {
    if agent_models_path().exists() {
        agent_models_path()
    } else if root_models_path().exists() {
        root_models_path()
    } else {
        agent_models_path()
    }
}

fn path_str(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

fn read_json_at(path: &PathBuf) -> Option<Value> {
    let content = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

fn read_config() -> Option<Value> {
    read_json_at(&resolve_models_json_path())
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
    which_found("pi") || agent_models_path().exists() || root_models_path().exists()
}

fn status_body(status: u32, body: Value) -> Value {
    json!({"status": status, "body": body})
}

/// JS truthiness for JSON values.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `cap(v, fallback, max)` (`route.js:137`): finite, > 0, <= max else fallback.
fn cap(v: Option<&Value>, fallback: f64, max: f64) -> f64 {
    let n = v.and_then(Value::as_f64).unwrap_or(f64::NAN);
    if n.is_finite() && n > 0.0 && n <= max {
        n
    } else {
        fallback
    }
}

fn num_json(n: f64) -> Value {
    serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
}

/// withDefaults (`route.js:140`): merge previous model fields, keep a
/// hand-set display name when the payload name equals the id.
fn with_defaults(
    m: Map<String, Value>,
    prev_models: &HashMap<String, Map<String, Value>>,
) -> Value {
    let id = m.get("id").cloned().unwrap_or(Value::Null);
    let id_key = id.to_string();
    let prev = prev_models.get(&id_key).cloned().unwrap_or_default();
    let mut out = prev.clone();
    for (k, v) in &m {
        out.insert(k.clone(), v.clone());
    }
    let name_is_unset = match (m.get("name"), m.get("id")) {
        (Some(n), Some(i)) => n == i,
        _ => false,
    };
    if name_is_unset || !m.contains_key("name") || m.get("name").is_none_or(|n| !js_truthy(n)) {
        let name = prev
            .get("name")
            .filter(|n| js_truthy(n))
            .cloned()
            .or_else(|| m.get("id").cloned())
            .unwrap_or(Value::Null);
        out.insert("name".to_string(), name);
    }
    let cw = cap(
        m.get("contextWindow").or_else(|| prev.get("contextWindow")),
        200000.0,
        2000000.0,
    );
    out.insert("contextWindow".to_string(), num_json(cw));
    let mt = cap(
        m.get("maxTokens").or_else(|| prev.get("maxTokens")),
        64000.0,
        200000.0,
    );
    out.insert("maxTokens".to_string(), num_json(mt));
    Value::Object(out)
}

/// `has9RouterConfig(settings)` (`baseUrl` spelling).
pub fn has_9_router_config(settings: &Value) -> bool {
    let Some(providers) = settings.get("providers").and_then(Value::as_object) else {
        return false;
    };
    if let Some(p) = providers.get("9router")
        && p.get("baseUrl")
            .and_then(Value::as_str)
            .is_some_and(|u| !u.is_empty())
    {
        return true;
    }
    providers.values().any(|prov| {
        prov.get("baseUrl")
            .and_then(Value::as_str)
            .is_some_and(|u| !u.is_empty() && u.contains("20128"))
    })
}

/// GET handler (`route.js:77`).
pub async fn get() -> Result<Value, String> {
    if !check_installed() {
        return Ok(json!({
            "installed": false,
            "config": null,
            "message": "Pi CLI is not installed",
        }));
    }
    let config = read_config();
    Ok(json!({
        "installed": true,
        "config": config.clone().unwrap_or(Value::Null),
        "has9Router": has_9_router_config(config.as_ref().unwrap_or(&Value::Null)),
        "configPath": path_str(&resolve_models_json_path()),
    }))
}

/// POST handler (`route.js:102`). Key resolution: caller key, then the
/// existing 9router entry's `apiKey`, then a DB lookup.
pub async fn post(request: Value) -> Result<Value, String> {
    post_with_store(request, crate::resolve_api_key::default_store().as_ref()).await
}

/// POST handler with an injected store (`route.js:102`, `route.js:171`):
/// `apiKey || existingProvider.apiKey || resolveCliApiKey(null)` — the
/// DB branch returns the first active dashboard API key, or `""`
/// when the store is absent/empty (JS writes no Authorization value
/// then; `requireApiKey=false` deployments still work).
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

    let fail = || "Failed to update pi settings".to_string();
    let config_path = resolve_models_json_path();
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| fail())?;
    }
    let mut existing = as_object(read_json_at(&config_path));
    let existing_provider = existing
        .get("providers")
        .and_then(|p| p.get("9router"))
        .cloned();
    let prev_models: HashMap<String, Map<String, Value>> = {
        let mut map = HashMap::new();
        if let Some(models) = existing_provider
            .as_ref()
            .and_then(|p| p.get("models"))
            .and_then(Value::as_array)
        {
            for m in models {
                let obj = match m {
                    Value::String(s) => {
                        let mut o = Map::new();
                        o.insert("id".to_string(), Value::String(s.clone()));
                        o
                    }
                    Value::Object(o) => o.clone(),
                    _ => continue,
                };
                if let Some(id) = obj.get("id").filter(|v| js_truthy(v)) {
                    map.insert(id.to_string(), obj);
                }
            }
        }
        map
    };

    // apiKey: apiKey || existingProvider.apiKey || resolveCliApiKey(null).
    let api_key: String = {
        let caller = req.get("apiKey").filter(|v| js_truthy(v));
        let existing_key = existing_provider
            .as_ref()
            .and_then(|p| p.get("apiKey"))
            .filter(|v| js_truthy(v));
        match (caller, existing_key) {
            (Some(v), _) => match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            },
            (None, Some(v)) => match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            },
            (None, None) => crate::resolve_api_key::resolve_cli_api_key(None, store),
        }
    };

    let normalized = if base_url.ends_with("/v1") {
        base_url.to_string()
    } else {
        format!("{base_url}/v1")
    };
    let model_list: Vec<Value> = match req
        .get("models")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        Some(models) => models
            .iter()
            .map(|m| match m {
                Value::String(s) => {
                    let mut o = Map::new();
                    o.insert("id".to_string(), Value::String(s.clone()));
                    with_defaults(o, &prev_models)
                }
                Value::Object(o) => {
                    let mut o = o.clone();
                    if !o
                        .get("id")
                        .is_some_and(|v| matches!(v, Value::String(s) if !s.is_empty()))
                    {
                        o.insert("id".to_string(), Value::String("provider/model-id".into()));
                    }
                    with_defaults(o, &prev_models)
                }
                _ => with_defaults(Map::new(), &prev_models),
            })
            .collect(),
        None => {
            let model_id = req
                .get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("provider/model-id");
            let mut o = Map::new();
            o.insert("id".to_string(), Value::String(model_id.to_string()));
            vec![with_defaults(o, &prev_models)]
        }
    };

    let providers = existing
        .entry("providers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !providers.is_object() {
        *providers = Value::Object(Map::new());
    }
    let mut provider = as_object(existing_provider);
    provider.insert("baseUrl".to_string(), json!(normalized));
    provider.insert("apiKey".to_string(), json!(api_key));
    if !provider.contains_key("api") {
        provider.insert(
            "api".to_string(),
            Value::String("openai-completions".into()),
        );
    }
    provider.insert("models".to_string(), Value::Array(model_list));
    providers["9router"] = Value::Object(provider);

    write_json(&config_path, &Value::Object(existing)).map_err(|_| fail())?;

    Ok(json!({
        "success": true,
        "message": "Pi settings applied! Use /model in Pi to select the 9Router model.",
        "configPath": path_str(&config_path),
    }))
}

/// DELETE handler (`route.js:188`).
pub async fn delete() -> Result<Value, String> {
    let fail = || "Failed to reset pi settings".to_string();
    let config_path = resolve_models_json_path();
    let Some(raw_existing) = read_json_at(&config_path) else {
        return Ok(json!({"success": true, "message": "No config file to reset"}));
    };
    let mut existing = as_object(Some(raw_existing));
    let mut providers_empty = false;
    if let Some(providers) = existing.get_mut("providers").and_then(Value::as_object_mut) {
        providers.shift_remove("9router");
        providers_empty = providers.is_empty();
    }
    if providers_empty {
        existing.shift_remove("providers");
    }
    write_json(&config_path, &Value::Object(existing)).map_err(|_| fail())?;

    Ok(json!({"success": true, "message": "9Router removed from Pi"}))
}
