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

fn codex_dir() -> PathBuf {
    home_dir().join(".codex")
}

fn config_path() -> PathBuf {
    codex_dir().join("config.toml")
}

fn auth_path() -> PathBuf {
    codex_dir().join("auth.json")
}

fn check_codex_installed() -> bool {
    let cmd = if cfg!(windows) { "where" } else { "which" };
    let ok = std::process::Command::new(cmd)
        .arg("codex")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    ok || config_path().exists()
}

/// Minimal TOML subset reader for the merge path: root scalars,
/// `[dotted.section]` tables, string/bool/int values, inline tables.
/// ponytail: no new toml dep for this crate — covers the shapes the
/// route writes and typical hand-edited codex configs; add the `toml`
/// crate when array/table-of-tables configs need round-tripping.
fn toml_scalar(raw: &str) -> Option<Value> {
    let raw = raw.trim();
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        Some(Value::String(raw[1..raw.len() - 1].to_string()))
    } else if raw == "true" {
        Some(Value::Bool(true))
    } else if raw == "false" {
        Some(Value::Bool(false))
    } else if let Ok(n) = raw.parse::<i64>() {
        Some(json!(n))
    } else if let Ok(n) = raw.parse::<f64>()
        && n.is_finite()
    {
        Some(json!(n))
    } else {
        None
    }
}

fn parse_simple_toml(content: &str) -> Value {
    let mut root = Value::Object(Map::new());
    let mut section: Vec<String> = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') && !trimmed.starts_with("[[") {
            section = trimmed[1..trimmed.len() - 1]
                .split('.')
                .map(|s| s.trim().trim_matches('"').to_string())
                .collect();
            // Ensure the section object exists.
            let mut probe = Value::Object(Map::new());
            let _ = &mut probe;
            let mut current = &mut root;
            for part in &section {
                if !current.as_object().is_some_and(|o| o.contains_key(part)) {
                    if let Value::Object(m) = current {
                        m.insert(part.clone(), Value::Object(Map::new()));
                    }
                    break;
                }
                current = current.get_mut(part).expect("checked");
            }
            continue;
        }
        let Some((key, raw)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_matches('"');
        if key.is_empty() {
            continue;
        }
        // Inline table `{ k = v, ... }` (flat).
        let raw = raw.trim();
        let value = if raw.starts_with('{') && raw.ends_with('}') {
            let mut table = Map::new();
            for part in raw[1..raw.len() - 1].split(',') {
                if let Some((k, v)) = part.split_once('=')
                    && let Some(sv) = toml_scalar(v)
                {
                    table.insert(k.trim().trim_matches('"').to_string(), sv);
                }
            }
            Value::Object(table)
        } else if let Some(sv) = toml_scalar(raw) {
            sv
        } else {
            continue;
        };
        fn descend<'a>(mut cur: &'a mut Value, section: &[String]) -> Option<&'a mut Value> {
            for part in section {
                cur = cur.get_mut(part)?;
            }
            Some(cur)
        }
        if let Some(target) = descend(&mut root, &section)
            && (section.is_empty() || target.is_object())
            && let Value::Object(m) = target
        {
            m.insert(key.to_string(), value);
        }
    }
    root
}

/// `stringifyTOML(parsed)` subset: root scalars first, then sections
/// recursively. Values the subset cannot represent (arrays, nested
/// inline tables beyond one level) render via the scalar path only
/// when simple; others are skipped.
fn toml_value_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(format!(
            "\"{}\"",
            s.replace('\\', "\\\\").replace('"', "\\\"")
        )),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Object(o) => {
            let mut parts = Vec::new();
            for (k, val) in o {
                if let Some(s) = toml_value_string(val) {
                    parts.push(format!("{k} = {s}"));
                }
            }
            Some(format!("{{ {} }}", parts.join(", ")))
        }
        _ => None,
    }
}

fn stringify_toml(root: &Value) -> String {
    let mut out = String::new();
    let Some(obj) = root.as_object() else {
        return out;
    };
    let mut sections: Vec<(String, &Value)> = Vec::new();
    for (k, v) in obj {
        if v.is_object() {
            sections.push((k.clone(), v));
        } else if let Some(s) = toml_value_string(v) {
            out.push_str(&format!("{k} = {s}\n"));
        }
    }
    fn emit(out: &mut String, prefix: &str, value: &Value) {
        let Some(obj) = value.as_object() else {
            return;
        };
        let mut scalars = String::new();
        let mut subs: Vec<(String, &Value)> = Vec::new();
        for (k, v) in obj {
            let path = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            if v.is_object() {
                // Inline only when the table has no nested tables.
                let flat = v
                    .as_object()
                    .is_some_and(|o| o.values().all(|x| !x.is_object()));
                if flat {
                    if let Some(s) = toml_value_string(v) {
                        scalars.push_str(&format!("{k} = {s}\n"));
                    }
                } else {
                    subs.push((path, v));
                }
            } else if let Some(s) = toml_value_string(v) {
                scalars.push_str(&format!("{k} = {s}\n"));
            }
        }
        if !prefix.is_empty() {
            out.push_str(&format!("[{prefix}]\n"));
        }
        out.push_str(&scalars);
        out.push('\n');
        for (path, v) in subs {
            emit(out, &path, v);
        }
    }
    for (name, v) in sections {
        emit(&mut out, &name, v);
    }
    out.trim_end().to_string() + "\n"
}

fn read_existing_parsed() -> Value {
    match std::fs::read_to_string(config_path()) {
        Ok(c) => parsed_to_writable(Some(parse_simple_toml(&c))),
        Err(_) => json!({}),
    }
}

/// `has9RouterConfig(config)` — TOML text mentions the 9router
/// model provider.
pub fn has_9_router_config(config: &str) -> bool {
    config.contains("model_provider = \"9router\"") || config.contains("[model_providers.9router]")
}

/// `parsedToWritable(obj)` — `obj ?? {}`.
pub fn parsed_to_writable(obj: Option<Value>) -> Value {
    match obj {
        None | Some(Value::Null) => Value::Object(Default::default()),
        Some(v) => v,
    }
}

/// `setNestedSection(obj, dottedKey, value)` — creates intermediate
/// objects as needed, then sets the leaf.
pub fn set_nested_section(obj: &mut Value, dotted_key: &str, value: Value) {
    let keys: Vec<&str> = dotted_key.split('.').collect();
    let Some((leaf, parents)) = keys.split_last() else {
        return;
    };
    let mut cur = obj;
    for k in parents {
        let need_new = match cur {
            Value::Object(m) => !m.get(*k).is_some_and(Value::is_object),
            _ => return,
        };
        if need_new && let Value::Object(m) = cur {
            m.insert((*k).to_string(), Value::Object(Default::default()));
        }
        cur = match cur.get_mut(*k) {
            Some(v) => v,
            None => return,
        };
    }
    if let Value::Object(m) = cur {
        m.insert((*leaf).to_string(), value);
    }
}

/// `deleteNestedSection(obj, dottedKey)` — walks the optional chain
/// and deletes the leaf if reached.
pub fn delete_nested_section(obj: &mut Value, dotted_key: &str) {
    let keys: Vec<&str> = dotted_key.split('.').collect();
    let Some((leaf, parents)) = keys.split_last() else {
        return;
    };
    fn walk<'a>(cur: &'a mut Value, parents: &[&str]) -> Option<&'a mut Value> {
        if parents.is_empty() {
            return Some(cur);
        }
        match cur {
            Value::Object(m) => {
                let next = m.get_mut(parents[0])?;
                if next.is_null() {
                    return None;
                }
                walk(next, &parents[1..])
            }
            _ => None,
        }
    }
    if let Some(parent) = walk(obj, parents)
        && let Value::Object(m) = parent
    {
        m.shift_remove(*leaf);
    }
}

/// GET (`route.js`): installed flag, raw config text, has9Router.
pub async fn get() -> Result<Value, String> {
    if !check_codex_installed() {
        return Ok(json!({
            "installed": false,
            "config": null,
            "message": "Codex CLI is not installed",
        }));
    }
    let config = match std::fs::read_to_string(config_path()) {
        Ok(c) => Some(Value::String(c)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("Failed to check codex settings: {e}")),
    };
    let has9 = config
        .as_ref()
        .and_then(Value::as_str)
        .is_some_and(has_9_router_config);
    Ok(json!({
        "installed": true,
        "config": config,
        "has9Router": has9,
        "configPath": config_path().to_string_lossy(),
    }))
}

/// POST (`route.js`): merge 9Router fields into ~/.codex/config.toml.
pub async fn post(request: Value) -> Result<Value, String> {
    let base_url = request.get("baseUrl").and_then(Value::as_str);
    let api_key = request.get("apiKey").and_then(Value::as_str);
    let model = request.get("model").and_then(Value::as_str);
    let (Some(base_url), Some(api_key), Some(model)) = (base_url, api_key, model) else {
        return Err("baseUrl, apiKey and model are required".to_string());
    };
    if base_url.is_empty() || api_key.is_empty() || model.is_empty() {
        return Err("baseUrl, apiKey and model are required".to_string());
    }
    let subagent = request
        .get("subagentModel")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(model);

    std::fs::create_dir_all(codex_dir())
        .map_err(|e| format!("Failed to update codex settings: {e}"))?;
    let mut parsed = read_existing_parsed();
    if let Some(obj) = parsed.as_object_mut() {
        obj.insert("model".to_string(), Value::String(model.to_string()));
        obj.insert(
            "model_provider".to_string(),
            Value::String("9router".to_string()),
        );
    }
    let normalized = if base_url.ends_with("/v1") {
        base_url.to_string()
    } else {
        format!("{base_url}/v1")
    };
    let mut headers = Map::new();
    headers.insert(
        "Authorization".to_string(),
        Value::String(format!("Bearer {api_key}")),
    );
    let mut provider = Map::new();
    provider.insert("name".to_string(), Value::String("9Router".to_string()));
    provider.insert("base_url".to_string(), Value::String(normalized));
    provider.insert(
        "wire_api".to_string(),
        Value::String("responses".to_string()),
    );
    provider.insert("http_headers".to_string(), Value::Object(headers));
    set_nested_section(
        &mut parsed,
        "model_providers.9router",
        Value::Object(provider),
    );
    delete_nested_section(&mut parsed, "agents.subagent");
    set_nested_section(
        &mut parsed,
        "agents.default_subagent_model",
        Value::String(subagent.to_string()),
    );
    std::fs::write(config_path(), stringify_toml(&parsed))
        .map_err(|e| format!("Failed to update codex settings: {e}"))?;
    Ok(json!({
        "success": true,
        "message": "Codex settings applied successfully!",
        "configPath": config_path().to_string_lossy(),
    }))
}

/// DELETE (`route.js`): strip 9Router fields; clear auth.json keys.
pub async fn delete() -> Result<Value, String> {
    let path = config_path();
    if !path.exists() {
        return Ok(json!({"success": true, "message": "No config file to reset"}));
    }
    let mut parsed = read_existing_parsed();
    if parsed
        .get("model_provider")
        .and_then(Value::as_str)
        .is_some_and(|s| s == "9router")
        && let Some(obj) = parsed.as_object_mut()
    {
        obj.shift_remove("model");
        obj.shift_remove("model_provider");
    }
    delete_nested_section(&mut parsed, "model_providers.9router");
    delete_nested_section(&mut parsed, "agents.default_subagent_model");
    delete_nested_section(&mut parsed, "agents.subagent");
    std::fs::write(&path, stringify_toml(&parsed))
        .map_err(|e| format!("Failed to reset codex settings: {e}"))?;

    // Remove OPENAI_API_KEY / auth_mode from auth.json (best-effort).
    let auth = auth_path();
    if let Ok(text) = std::fs::read_to_string(&auth)
        && let Ok(mut data) = serde_json::from_str::<Value>(&text)
        && let Some(obj) = data.as_object_mut()
    {
        obj.shift_remove("OPENAI_API_KEY");
        obj.shift_remove("auth_mode");
        if obj.is_empty() {
            let _ = std::fs::remove_file(&auth);
        } else if let Ok(pretty) = serde_json::to_string_pretty(&data) {
            let _ = std::fs::write(&auth, pretty);
        }
    }
    Ok(json!({
        "success": true,
        "message": "9Router settings removed successfully",
    }))
}
