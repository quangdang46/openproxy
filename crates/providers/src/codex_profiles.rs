#![forbid(unsafe_code)]

use serde_json::{Value, json};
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

/// `content.match(/^\s*model\s*=\s*(["'])([^"\n]+)\1/m)` — model value or "".
fn model_from_content(content: &str) -> String {
    for line in content.lines() {
        let Some(rest) = line.trim_start().strip_prefix("model") else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(quote) = rest.chars().next() else {
            continue;
        };
        let quoted = &rest[quote.len_utf8()..];
        if quote != '"' && quote != '\'' {
            continue;
        }
        if let Some(end) = quoted.find(quote)
            && end > 0
        {
            return quoted[..end].to_string();
        }
    }
    String::new()
}

fn body_str<'a>(request: &'a Value, key: &str) -> Option<&'a str> {
    request.get(key).and_then(Value::as_str)
}

/// `isValidProfileName(name)` (`route.js:10`):
/// `/^[a-zA-Z0-9_-]+$/`, length ≤ 64, not `"config"` (any case).
pub fn is_valid_profile_name(name: &Value) -> bool {
    let Some(s) = name.as_str() else {
        return false;
    };
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !s.eq_ignore_ascii_case("config")
    // JS `.length` counts UTF-16 units; the ASCII gate above
    // makes the byte count equal for every passing string.
}

/// `isValidModel(model)` (`route.js:14`): non-blank trimmed,
/// length ≤ 256, no CR/LF/quote.
pub fn is_valid_model(model: &Value) -> bool {
    let Some(s) = model.as_str() else {
        return false;
    };
    !s.trim().is_empty()
        && s.chars().count() <= 256
        && !s.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'"'))
}

/// GET (`route.js`): list `~/.codex/*.config.toml` profiles; a missing
/// dir yields an empty list. Per-file read failures keep the profile
/// with an empty model, matching the JS.
pub async fn get() -> Result<Value, String> {
    let dir = codex_dir();
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(json!({"profiles": []}));
        }
        Err(e) => return Err(format!("Failed to read profiles: {e}")),
    };
    let mut profiles: Vec<Value> = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|e| format!("Failed to read profiles: {e}"))?;
        let file = entry.file_name().to_string_lossy().into_owned();
        if !file.ends_with(".config.toml") || file == "config.toml" {
            continue;
        }
        let name = file
            .strip_suffix(".config.toml")
            .unwrap_or(&file)
            .to_string();
        let model = std::fs::read_to_string(dir.join(&file))
            .map(|c| model_from_content(&c))
            .unwrap_or_default();
        profiles.push(json!({
            "name": name,
            "model": model,
            "command": format!("codex -p {name}"),
        }));
    }
    // ponytail: JS `localeCompare` sort approximated by byte order.
    profiles.sort_by(|a, b| {
        a.get("name")
            .and_then(Value::as_str)
            .cmp(&b.get("name").and_then(Value::as_str))
    });
    Ok(json!({"profiles": profiles}))
}

/// POST (`route.js`): create/update `~/.codex/<name>.config.toml`.
pub async fn post(request: Value) -> Result<Value, String> {
    let clean_name = body_str(&request, "name")
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    if !is_valid_profile_name(&Value::String(clean_name.clone())) {
        return Err("Profile name can only contain alphanumeric characters, dashes, underscores and cannot be 'config'".to_string());
    }
    let clean_model = body_str(&request, "model")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if !is_valid_model(&Value::String(clean_model.clone())) {
        return Err("Invalid model name".to_string());
    }
    let dir = codex_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to save profile: {e}"))?;
    let content = format!(
        "# codex -p {clean_name}\nmodel = \"{clean_model}\"\nmodel_provider = \"9router\"\n"
    );
    std::fs::write(dir.join(format!("{clean_name}.config.toml")), content)
        .map_err(|e| format!("Failed to save profile: {e}"))?;
    Ok(json!({
        "success": true,
        "profile": {"name": clean_name, "model": clean_model, "command": format!("codex -p {clean_name}")},
    }))
}

/// DELETE (`route.js`): remove `~/.codex/<name>.config.toml`.
pub async fn delete(request: Value) -> Result<Value, String> {
    let clean_name = body_str(&request, "name")
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_default();
    if !is_valid_profile_name(&Value::String(clean_name.clone())) {
        return Err("Invalid profile name".to_string());
    }
    match std::fs::remove_file(codex_dir().join(format!("{clean_name}.config.toml"))) {
        Ok(()) => Ok(json!({"success": true, "message": format!("Profile {clean_name} deleted")})),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err("Profile not found".to_string()),
        Err(e) => Err(format!("Failed to delete profile: {e}")),
    }
}
