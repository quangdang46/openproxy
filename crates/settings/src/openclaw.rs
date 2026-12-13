#![forbid(unsafe_code)]

//! Helpers + fs route handlers ported from
//! `src/app/api/cli-tools/openclaw-settings/route.js`: GET reads
//! `~/.openclaw/openclaw.json` (installed = `which openclaw` or that
//! file) and enriches agents from per-agent `models.json`; POST merges
//! the 9router provider + per-agent files; DELETE removes 9router keys.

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

fn openclaw_dir() -> PathBuf {
    home().join(".openclaw")
}

fn settings_path() -> PathBuf {
    openclaw_dir().join("openclaw.json")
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

/// `readSettings` (`route.js:45`): tolerant parse; missing/unparseable → None.
fn read_settings() -> Option<Value> {
    let content = std::fs::read_to_string(settings_path()).ok()?;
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
    which_found("openclaw") || settings_path().exists()
}

fn status_body(status: u32, body: Value) -> Value {
    json!({"status": status, "body": body})
}

/// `readAgentModel(agentDir)` (`route.js:66`): first 9router model id.
fn read_agent_model(agent_dir: &str) -> Option<Value> {
    let path = PathBuf::from(agent_dir).join("models.json");
    let content = std::fs::read_to_string(path).ok()?;
    let data: Value = serde_json::from_str(&content).ok()?;
    data.get("providers")?
        .get("9router")?
        .get("models")?
        .as_array()?
        .first()?
        .get("id")
        .cloned()
        .filter(|v| !matches!(v, Value::Null))
}

/// `writeAgentModels` (`route.js:120`).
fn write_agent_models(
    agent_dir: &str,
    model: &str,
    base_url: &str,
    api_key: &str,
) -> Result<(), String> {
    let dir = PathBuf::from(agent_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("models.json");
    let mut existing = match std::fs::read_to_string(&path)
        .ok()
        .and_then(|c| serde_json::from_str::<Value>(&c).ok())
    {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    let providers = existing
        .entry("providers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !providers.is_object() {
        *providers = Value::Object(Map::new());
    }
    let short = model
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(model);
    providers["9router"] = json!({
        "baseUrl": base_url,
        "apiKey": if api_key.is_empty() { "your_api_key" } else { api_key },
        "api": "openai-completions",
        "models": [{"id": model, "name": short}],
    });
    write_json(&path, &Value::Object(existing))
}

fn ensure_obj<'a>(map: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let entry = map
        .entry(key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    entry.as_object_mut().expect("just ensured object")
}

/// `resolveAgentModel(m)` — string passes through; object yields
/// `primary ?? ""`; anything else yields `""`.
pub fn resolve_agent_model(m: &Value) -> String {
    if let Some(s) = m.as_str() {
        return s.to_string();
    }
    if m.is_object() {
        return m
            .get("primary")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
    }
    String::new()
}

/// `has9RouterConfig(settings)` — `models.providers["9router"]`
/// truthy.
pub fn has_9_router_config(settings: &Value) -> bool {
    settings
        .get("models")
        .and_then(|m| m.get("providers"))
        .and_then(|p| p.get("9router"))
        .is_some_and(|v| match v {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
            Value::String(s) => !s.is_empty(),
            _ => true,
        })
}

/// GET handler (`route.js:79`).
pub async fn get() -> Result<Value, String> {
    if !check_installed() {
        return Ok(json!({
            "installed": false,
            "settings": null,
            "message": "Open Claw CLI is not installed",
        }));
    }
    let settings = read_settings();
    let agent_list: Vec<Value> = settings
        .as_ref()
        .and_then(|s| s.get("agents"))
        .and_then(|a| a.get("list"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let enriched: Vec<Value> = agent_list
        .iter()
        .map(|agent| {
            let mut agent = as_object(Some(agent.clone()));
            let current = agent
                .get("agentDir")
                .and_then(Value::as_str)
                .and_then(read_agent_model)
                .unwrap_or(Value::Null);
            let model = agent
                .get("model")
                .map(resolve_agent_model)
                .unwrap_or_default();
            agent.insert("model".to_string(), Value::String(model));
            agent.insert("currentModel".to_string(), current);
            Value::Object(agent)
        })
        .collect();
    Ok(json!({
        "installed": true,
        "settings": settings.clone().unwrap_or(Value::Null),
        "agents": enriched,
        "has9Router": has_9_router_config(settings.as_ref().unwrap_or(&Value::Null)),
        "settingsPath": path_str(&settings_path()),
    }))
}

/// POST handler (`route.js:138`).
pub async fn post(request: Value) -> Result<Value, String> {
    let req = if request.is_object() {
        &request
    } else {
        &Value::Null
    };
    let base_url = req
        .get("baseUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let model = req
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let (Some(base_url), Some(model)) = (base_url, model) else {
        return Ok(status_body(
            400,
            json!({"error": "baseUrl and model are required"}),
        ));
    };
    let api_key = req
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let agent_models: Map<String, Value> = match req.get("agentModels") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };

    let fail = || "Failed to update openclaw settings".to_string();
    std::fs::create_dir_all(openclaw_dir()).map_err(|_| fail())?;

    // JS parses strictly (no trailing-comma strip) and falls back to {}.
    let mut settings = match std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|c| serde_json::from_str::<Value>(&c).ok())
    {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };

    let normalized = if base_url.ends_with("/v1") {
        base_url.to_string()
    } else {
        format!("{base_url}/v1")
    };
    let full_model_id = format!("9router/{model}");

    {
        let agents = ensure_obj(&mut settings, "agents");
        let defaults = ensure_obj(agents, "defaults");
        // `if (!defaults.model) defaults.model = {}` — truthy kept as-is;
        // ensure_obj only replaces non-objects, so re-check truthiness.
        if !defaults
            .get("model")
            .is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false)))
        {
            defaults.insert("model".to_string(), Value::Object(Map::new()));
        }
        let defaults_models = ensure_obj(defaults, "models");
        let stale: Vec<String> = defaults_models
            .keys()
            .filter(|k| k.starts_with("9router/"))
            .cloned()
            .collect();
        for k in stale {
            defaults_models.shift_remove(&k);
        }
        if let Some(m) = defaults.get_mut("model").and_then(Value::as_object_mut) {
            m.insert("primary".to_string(), Value::String(full_model_id.clone()));
        }
    }

    // Unique model ids: default first, then per-agent values (JS Set order).
    let mut all_ids: Vec<String> = vec![model.to_string()];
    for v in agent_models.values() {
        if let Some(s) = v.as_str().filter(|s| !s.is_empty())
            && !all_ids.iter().any(|x| x == s)
        {
            all_ids.push(s.to_string());
        }
    }
    {
        let agents = ensure_obj(&mut settings, "agents");
        let defaults = ensure_obj(agents, "defaults");
        let defaults_models = ensure_obj(defaults, "models");
        for id in &all_ids {
            defaults_models.insert(format!("9router/{id}"), Value::Object(Map::new()));
        }
    }

    // Strip 9router/* model from each listed agent.
    {
        let agents = settings
            .get_mut("agents")
            .and_then(Value::as_object_mut)
            .expect("agents ensured above");
        if let Some(list) = agents.get_mut("list").and_then(Value::as_array_mut) {
            for agent in list.iter_mut() {
                let is_9r = agent
                    .get("model")
                    .map(resolve_agent_model)
                    .is_some_and(|m| m.starts_with("9router/"));
                if is_9r && let Some(obj) = agent.as_object_mut() {
                    obj.shift_remove("model");
                }
            }
        }
    }

    {
        let models_obj = ensure_obj(&mut settings, "models");
        let providers = ensure_obj(models_obj, "providers");
        let key_for_api = if api_key.is_empty() {
            "your_api_key"
        } else {
            api_key
        };
        providers.insert(
            "9router".to_string(),
            json!({
                "baseUrl": normalized,
                "apiKey": key_for_api,
                "api": "openai-completions",
                "models": all_ids.iter().map(|id| {
                    let short = id.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(id.as_str());
                    json!({"id": id, "name": short})
                }).collect::<Vec<_>>(),
            }),
        );
    }

    // Per-agent model assignment + models.json writes.
    let mut per_agent_writes: Vec<(String, String)> = Vec::new();
    {
        let agents = settings
            .get_mut("agents")
            .and_then(Value::as_object_mut)
            .expect("agents ensured above");
        if let Some(list) = agents.get_mut("list").and_then(Value::as_array_mut) {
            for agent in list.iter_mut() {
                let id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
                let agent_model = agent_models
                    .get(id)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                if let Some(am) = agent_model
                    && let Some(obj) = agent.as_object_mut()
                {
                    obj.insert("model".to_string(), Value::String(format!("9router/{am}")));
                }
                if let Some(dir) = agent.get("agentDir").and_then(Value::as_str) {
                    let to_write = agent_model.unwrap_or(model);
                    per_agent_writes.push((dir.to_string(), to_write.to_string()));
                }
            }
        }
    }
    for (dir, to_write) in &per_agent_writes {
        write_agent_models(dir, to_write, &normalized, api_key).map_err(|_| fail())?;
    }

    write_json(&settings_path(), &Value::Object(settings)).map_err(|_| fail())?;

    Ok(json!({
        "success": true,
        "message": "Open Claw settings applied successfully!",
        "settingsPath": path_str(&settings_path()),
    }))
}

/// DELETE handler (`route.js:238`).
pub async fn delete() -> Result<Value, String> {
    let fail = || "Failed to reset openclaw settings".to_string();
    // JS: ENOENT → "No settings file to reset"; other read errors throw.
    // Strict parse (no strip) — a parse error is a non-ENOENT throw → 500.
    let raw = match std::fs::read_to_string(settings_path()) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({"success": true, "message": "No settings file to reset"}));
        }
        Err(_) => {
            return Ok(status_body(
                500,
                json!({"error": "Failed to reset openclaw settings"}),
            ));
        }
    };
    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => {
            return Ok(status_body(
                500,
                json!({"error": "Failed to reset openclaw settings"}),
            ));
        }
    };
    let mut settings = as_object(Some(parsed));

    if let Some(providers) = settings
        .get_mut("models")
        .and_then(|m| m.get_mut("providers"))
        .and_then(Value::as_object_mut)
    {
        providers.shift_remove("9router");
    }
    let providers_empty = settings
        .get("models")
        .and_then(|m| m.get("providers"))
        .and_then(Value::as_object)
        .is_some_and(|p| p.is_empty());
    if providers_empty
        && let Some(models) = settings.get_mut("models").and_then(Value::as_object_mut)
    {
        models.shift_remove("providers");
    }

    if let Some(defaults_models) = settings
        .get_mut("agents")
        .and_then(|a| a.get_mut("defaults"))
        .and_then(|d| d.get_mut("models"))
        .and_then(Value::as_object_mut)
    {
        let keys: Vec<String> = defaults_models
            .keys()
            .filter(|k| k.starts_with("9router/"))
            .cloned()
            .collect();
        for k in keys {
            defaults_models.shift_remove(&k);
        }
    }
    let defaults_models_empty = settings
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("models"))
        .and_then(Value::as_object)
        .is_some_and(|m| m.is_empty());
    if defaults_models_empty
        && let Some(defaults) = settings
            .get_mut("agents")
            .and_then(|a| a.get_mut("defaults"))
            .and_then(Value::as_object_mut)
    {
        defaults.shift_remove("models");
    }

    let primary_is_9r = settings
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("model"))
        .and_then(|m| m.get("primary"))
        .and_then(Value::as_str)
        .is_some_and(|s| s.starts_with("9router/"));
    if primary_is_9r
        && let Some(model) = settings
            .get_mut("agents")
            .and_then(|a| a.get_mut("defaults"))
            .and_then(|d| d.get_mut("model"))
            .and_then(Value::as_object_mut)
    {
        model.shift_remove("primary");
    }

    write_json(&settings_path(), &Value::Object(settings)).map_err(|_| fail())?;

    Ok(json!({
        "success": true,
        "message": "9Router settings removed successfully",
    }))
}
