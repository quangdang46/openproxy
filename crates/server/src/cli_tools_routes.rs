//! `GET /api/cli-tools/all-statuses` — batch CLI-tool status aggregation.
//!
//! Mirrors `js/9router/src/app/api/cli-tools/all-statuses/route.js:24-60`,
//! which fans out to each per-tool `*-settings/route.js` GET and returns
//! `{toolId: status}` (a throwing getter becomes `null` there; here a
//! status function returning `Err` becomes `null`, same contract).
//! Per-tool payloads reproduce each JS GET's installed branch and its
//! not-installed branch (`{installed:false, ...}`), including the
//! `has9Router` connected-detection rule per tool.
//!
//! The OpenProxy UI also reads `hasOpenProxy` (absent from the JS
//! payloads): `web/src/components/cli-tools/ToolSummaryCard.tsx:28`
//! ("Connected") and the per-tool cards type it as
//! `hasOpenProxy?: boolean`. Each entry therefore additionally carries
//! `hasOpenProxy` mirroring its own `has9Router` flag (`false` when the
//! tool has none, e.g. devin).
//!
//! Installation detection ports the JS probes: `where`/`which <cmd>`
//! (with `%APPDATA%\npm` prepended to PATH on win32 for the npm-global
//! tools) OR the tool's config path existing. `where` is replaced by a
//! PATH directory scan (same lookup, no shell). All probe inputs sit
//! behind [`Probe`] so the pure status logic is unit-testable; the
//! production probe is [`RealProbe`]. DEVIATION (documented): devin's
//! `version` comes from running `devin --version` in JS
//! (`devin-settings/route.js`, `readDevinVersion`); here it is `null`
//! unless the injected probe provides `command_first_line`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use axum::response::{IntoResponse, Json, Response};
use serde_json::{json, Map, Value};

// ---- probe seam ----------------------------------------------------------------

/// Filesystem/process environment the status probes read. Production
/// uses [`RealProbe`]; tests inject a fake.
trait Probe {
    fn home_dir(&self) -> PathBuf;
    fn xdg_config_home(&self) -> Option<PathBuf>;
    fn local_app_data(&self) -> PathBuf;
    fn app_data(&self) -> PathBuf;
    fn program_files(&self) -> PathBuf;
    /// `where <cmd>` / `which <cmd>` succeeded.
    fn which(&self, cmd: &str) -> bool;
    /// `fs.access(path)` succeeded (file or directory).
    fn exists(&self, path: &Path) -> bool;
    /// File contents; `Ok(None)` = missing (ENOENT); `Err` = other IO error.
    fn read_text(&self, path: &Path) -> Result<Option<String>, String>;
    /// First line of `<program> <arg>` stdout, trimmed (JS `execAsync` +
    /// `stdout.trim().split("\n")[0]`); `None` on any failure.
    fn command_first_line(&self, program: &str, arg: &str) -> Option<String>;
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn default_home_dir() -> PathBuf {
    env_path("HOME")
        .or_else(|| env_path("USERPROFILE"))
        .or_else(std::env::home_dir)
        .unwrap_or_default()
}

struct RealProbe;

impl RealProbe {
    fn path_has_command(&self, cmd: &str) -> bool {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(path_var) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&path_var));
        }
        // JS prepends %APPDATA%\npm on win32 for the npm-global tools;
        // scanning it for every tool is a harmless superset.
        if cfg!(windows) {
            if let Some(appdata) = env_path("APPDATA") {
                dirs.insert(0, appdata.join("npm"));
            }
        }
        let mut names: Vec<String> = vec![cmd.to_string()];
        if cfg!(windows) {
            for ext in ["exe", "cmd", "bat", "com"] {
                names.push(format!("{cmd}.{ext}"));
            }
        }
        dirs.iter()
            .any(|d| names.iter().any(|n| d.join(n).exists()))
    }
}

impl Probe for RealProbe {
    fn home_dir(&self) -> PathBuf {
        default_home_dir()
    }
    fn xdg_config_home(&self) -> Option<PathBuf> {
        env_path("XDG_CONFIG_HOME")
    }
    fn local_app_data(&self) -> PathBuf {
        env_path("LOCALAPPDATA").unwrap_or_else(|| self.home_dir().join("AppData").join("Local"))
    }
    fn app_data(&self) -> PathBuf {
        env_path("APPDATA").unwrap_or_else(|| self.home_dir().join("AppData").join("Roaming"))
    }
    fn program_files(&self) -> PathBuf {
        env_path("ProgramFiles").unwrap_or_else(|| PathBuf::from(r"C:\Program Files"))
    }
    fn which(&self, cmd: &str) -> bool {
        self.path_has_command(cmd)
    }
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }
    fn read_text(&self, path: &Path) -> Result<Option<String>, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
    fn command_first_line(&self, program: &str, arg: &str) -> Option<String> {
        let out = std::process::Command::new(program).arg(arg).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let first = text.trim().lines().next()?;
        if first.is_empty() {
            None
        } else {
            Some(first.to_string())
        }
    }
}

// ---- small shared helpers --------------------------------------------------------

fn path_string(path: &Path) -> Value {
    Value::String(path.to_string_lossy().into_owned())
}

/// JSONC tolerance of the JS readers: strip a comma directly before `}`
/// or `]` (`content.replace(/,(\s*[}\]])/g, "$1")` in claude-settings,
/// opencode-settings, openclaw-settings, droid-settings,
/// cowork-settings `readJson`).
fn strip_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && (chars[j] == '}' || chars[j] == ']') {
                i += 1; // drop the comma
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn parse_jsonc_or_null(text: &str) -> Option<Value> {
    serde_json::from_str(&strip_trailing_commas(text)).ok()
}

fn read_jsonc(probe: &dyn Probe, path: &Path) -> Result<Option<Value>, String> {
    Ok(probe
        .read_text(path)?
        .and_then(|text| parse_jsonc_or_null(&text)))
}

fn read_json(probe: &dyn Probe, path: &Path) -> Result<Option<Value>, String> {
    Ok(probe
        .read_text(path)?
        .and_then(|text| serde_json::from_str(&text).ok()))
}

/// JS truthiness for plain JSON values.
fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn obj_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(key))
}

/// `JSON.stringify` drops `undefined` members; mirror that by inserting
/// only keys actually present on the source object.
fn pick_into(out: &mut Map<String, Value>, src: &Value, keys: &[&str]) {
    if let Some(obj) = src.as_object() {
        for key in keys {
            if let Some(v) = obj.get(*key) {
                out.insert((*key).to_string(), v.clone());
            }
        }
    }
}

/// Installed = `where/which <cmd>` OR any fallback path exists
/// (the shape of every JS `check*Installed`).
fn installed_via(probe: &dyn Probe, cmd: &str, fallbacks: &[PathBuf]) -> bool {
    probe.which(cmd) || fallbacks.iter().any(|p| probe.exists(p))
}

/// Simple TOML reader for the `key = "value"` / `[section]` subset the
/// deepseek-tui JS parser handles (`deepseek-tui-settings/route.js`
/// `parseToml`), reused for the confbox-parsed configs (jcode, forge,
/// codewhale, grok-build) whose status payloads only need the parsed
/// object / `has9Router` substring checks. Nested `[a.b]` sections stay
/// flat keys (`"a.b"`), like the deepseek parser.
fn parse_toml_simple(content: &str) -> Value {
    let mut root = Map::new();
    let mut section = String::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') && line.len() >= 2 {
            section = line[1..line.len() - 1].to_string();
            if !root.contains_key(&section) {
                root.insert(section.clone(), Value::Object(Map::new()));
            }
            continue;
        }
        let Some(eq) = line.find('=') else { continue };
        let key = line[..eq].trim();
        if key.is_empty() || !key.chars().all(|c| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let rest = line[eq + 1..].trim();
        let value = if rest.len() >= 2 && rest.starts_with('"') && rest.ends_with('"') {
            rest[1..rest.len() - 1].to_string()
        } else {
            rest.to_string()
        };
        if section.is_empty() {
            root.insert(key.to_string(), Value::String(value));
        } else if let Some(Value::Object(sec)) = root.get_mut(&section) {
            sec.insert(key.to_string(), Value::String(value));
        }
    }
    Value::Object(root)
}

/// Read a config file as text; missing → `Ok("")` where the JS reader
/// maps ENOENT to `""` (grok-build `readConfigToml`, hermes
/// `readTextFile`), other IO errors propagate.
fn read_text_or_empty(probe: &dyn Probe, path: &Path) -> Result<String, String> {
    Ok(probe.read_text(path)?.unwrap_or_default())
}

// ---- per-tool status payloads ----------------------------------------------------

// claude — GET `claude-settings/route.js:91-121`.
fn status_claude(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let settings_path = home.join(".claude").join("settings.json");
    if !installed_via(probe, "claude", std::slice::from_ref(&settings_path)) {
        return Ok(json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Claude CLI is not installed",
        }));
    }
    let settings = read_jsonc(probe, &settings_path)?;
    // `!!(settings?.env?.ANTHROPIC_BASE_URL)` (route.js:104).
    let has9 = settings
        .as_ref()
        .and_then(|s| obj_get(s, "env"))
        .and_then(|env| obj_get(env, "ANTHROPIC_BASE_URL"))
        .is_some_and(|v| matches!(v, Value::String(s) if !s.is_empty()));
    let claude_json = read_jsonc(probe, &home.join(".claude.json"))?;
    // `!!claudeJson?.mcpServers?.exa` (route.js:111).
    let exa = claude_json
        .as_ref()
        .and_then(|c| obj_get(c, "mcpServers"))
        .and_then(|m| obj_get(m, "exa"))
        .is_some_and(|v| !matches!(v, Value::Null));
    Ok(json!({
        "installed": true,
        "settings": settings.unwrap_or(Value::Null),
        "has9Router": has9,
        "exaMcpEnabled": exa,
        "settingsPath": path_string(&settings_path),
    }))
}

// codex — GET `codex-settings/route.js:83-107`; `has9RouterConfig` at :77-80.
fn status_codex(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let config_path = home.join(".codex").join("config.toml");
    if !installed_via(probe, "codex", std::slice::from_ref(&config_path)) {
        return Ok(json!({
            "installed": false,
            "config": Value::Null,
            "message": "Codex CLI is not installed",
        }));
    }
    let config = probe.read_text(&config_path)?;
    let has9 = config.as_ref().is_some_and(|c| {
        c.contains("model_provider = \"9router\"") || c.contains("[model_providers.9router]")
    });
    Ok(json!({
        "installed": true,
        "config": config.map(Value::String).unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": path_string(&config_path),
    }))
}

// opencode — GET `opencode-settings/route.js:78-109`.
fn status_opencode(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let config_path = home.join(".config").join("opencode").join("opencode.json");
    if !installed_via(probe, "opencode", std::slice::from_ref(&config_path)) {
        return Ok(json!({
            "installed": false,
            "config": Value::Null,
            "message": "OpenCode CLI is not installed",
        }));
    }
    let config = read_jsonc(probe, &config_path)?;
    let provider9 = config
        .as_ref()
        .and_then(|c| obj_get(c, "provider"))
        .and_then(|p| obj_get(p, "9router"));
    let has9 = js_truthy(provider9);
    let model_names: Vec<Value> = provider9
        .and_then(|p| obj_get(p, "models"))
        .and_then(Value::as_object)
        .map(|m| m.keys().map(|k| Value::String(k.clone())).collect())
        .unwrap_or_default();
    let active_model = config
        .as_ref()
        .and_then(|c| obj_get(c, "model"))
        .and_then(Value::as_str)
        .and_then(|m| m.strip_prefix("9router/"))
        .filter(|s| !s.is_empty())
        .map(|s| Value::String(s.to_string()))
        .unwrap_or(Value::Null);
    let base_url = provider9
        .and_then(|p| obj_get(p, "options"))
        .and_then(|o| obj_get(o, "baseURL"))
        .filter(|v| js_truthy(Some(v)))
        .cloned()
        .unwrap_or(Value::Null);
    Ok(json!({
        "installed": true,
        "config": config.unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": path_string(&config_path),
        "opencode": {
            "models": model_names,
            "activeModel": active_model,
            "baseURL": base_url,
        },
    }))
}

// droid — GET `droid-settings/route.js:56-80`; has9Router at :189-192 in
// the extracted helper listing (customModels id prefix).
fn status_droid(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let settings_path = home.join(".factory").join("settings.json");
    if !installed_via(probe, "droid", std::slice::from_ref(&settings_path)) {
        return Ok(json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Factory Droid CLI is not installed",
        }));
    }
    let settings = read_jsonc(probe, &settings_path)?;
    let has9 = settings
        .as_ref()
        .and_then(|s| obj_get(s, "customModels"))
        .and_then(Value::as_array)
        .is_some_and(|models| {
            models.iter().any(|m| {
                obj_get(m, "id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.starts_with("custom:9Router"))
            })
        });
    Ok(json!({
        "installed": true,
        "settings": settings.unwrap_or(Value::Null),
        "has9Router": has9,
        "settingsPath": path_string(&settings_path),
    }))
}

// openclaw — GET `openclaw-settings/route.js:79-115`.
fn status_openclaw(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let settings_path = home.join(".openclaw").join("openclaw.json");
    if !installed_via(probe, "openclaw", std::slice::from_ref(&settings_path)) {
        return Ok(json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Open Claw CLI is not installed",
        }));
    }
    let settings = read_jsonc(probe, &settings_path)?;
    // Enriched agents (route.js:96-102): per-agent `models.json` from
    // `agentDir`; `resolveAgentModel` picks `primary` for object models.
    let mut agents: Vec<Value> = Vec::new();
    if let Some(list) = settings
        .as_ref()
        .and_then(|s| obj_get(s, "agents"))
        .and_then(|a| obj_get(a, "list"))
        .and_then(Value::as_array)
    {
        for agent in list {
            let mut entry = agent.as_object().cloned().unwrap_or_default();
            let agent_model = obj_get(agent, "agentDir")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .and_then(|dir| read_json(probe, &dir.join("models.json")).ok().flatten())
                .and_then(|data| {
                    obj_get(&data, "providers")
                        .and_then(|p| obj_get(p, "9router"))
                        .and_then(|p| obj_get(p, "models"))
                        .and_then(Value::as_array)
                        .and_then(|models| models.first())
                        .and_then(|m| obj_get(m, "id"))
                        .cloned()
                })
                .unwrap_or(Value::Null);
            let model = match obj_get(agent, "model") {
                Some(Value::String(s)) => Value::String(s.clone()),
                Some(Value::Object(_)) => obj_get(agent, "model")
                    .and_then(|m| obj_get(m, "primary"))
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| Value::String(String::new())),
                _ => Value::String(String::new()),
            };
            entry.insert("model".to_string(), model);
            entry.insert("currentModel".to_string(), agent_model);
            agents.push(Value::Object(entry));
        }
    }
    let has9 = settings
        .as_ref()
        .and_then(|s| obj_get(s, "models"))
        .and_then(|m| obj_get(m, "providers"))
        .and_then(|p| obj_get(p, "9router"))
        .is_some_and(|v| js_truthy(Some(v)));
    Ok(json!({
        "installed": true,
        "settings": settings.unwrap_or(Value::Null),
        "agents": agents,
        "has9Router": has9,
        "settingsPath": path_string(&settings_path),
    }))
}

// ---- hermes YAML subset ------------------------------------------------------------
// Ports the block extraction of `hermesYaml.js` as implemented by the
// existing Rust core `crates/settings/src/hermes.rs` (`parse_*_block_value`,
// `has9_router_config_value`, `is9_router_stt_value`): block regexes
// `^<name>:[ \t]*\n((?:[ \t]+[^\n]*\n?|[ \t]*\n)*)`, kv pattern
// `^[ \t]+<key>:[ \t]*["']?([^"'\r\n]+)["']?`.

fn hermes_block_body(yaml: &str, header: &str) -> Option<String> {
    let lines: Vec<&str> = yaml.split('\n').collect();
    for (i, line) in lines.iter().enumerate() {
        let Some(rest) = line.strip_prefix(header) else {
            continue;
        };
        if !rest.trim_matches([' ', '\t', '\r']).is_empty() {
            continue;
        }
        let mut body = String::new();
        for next in &lines[i + 1..] {
            let blank = next.trim_matches([' ', '\t', '\r']).is_empty();
            let indented = next.starts_with(' ') || next.starts_with('\t');
            if !blank && !indented {
                break;
            }
            body.push_str(next);
            body.push('\n');
        }
        return Some(body);
    }
    None
}

fn hermes_kv(body: &str, key: &str) -> Option<String> {
    for line in body.lines() {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.len() == line.len() {
            continue; // JS pattern requires leading [ \t]+
        }
        let Some(rest) = trimmed.strip_prefix(key) else {
            continue;
        };
        let Some(after) = rest.strip_prefix(':') else {
            continue;
        };
        let mut value = after.trim_start_matches([' ', '\t']);
        if let Some(stripped) = value.strip_prefix('"').or_else(|| value.strip_prefix('\'')) {
            value = stripped;
        }
        let cut = value.find(['"', '\'', '\r']).unwrap_or(value.len());
        let captured = value[..cut].trim_matches([' ', '\t', '\r']).to_string();
        if !captured.is_empty() {
            return Some(captured);
        }
    }
    None
}

fn hermes_block_obj(body: &str, keys: &[&str]) -> Value {
    let mut obj = Map::new();
    for key in keys {
        let value = hermes_kv(body, key)
            .map(Value::String)
            .unwrap_or(Value::Null);
        obj.insert((*key).to_string(), value);
    }
    Value::Object(obj)
}

fn parse_hermes_model_block(yaml: &str) -> Value {
    match hermes_block_body(yaml, "model:") {
        Some(body) => hermes_block_obj(&body, &["default", "provider", "base_url", "api_key"]),
        None => Value::Null,
    }
}

fn parse_hermes_delegation_block(yaml: &str) -> Value {
    match hermes_block_body(yaml, "delegation:") {
        Some(body) => hermes_block_obj(&body, &["model", "provider", "base_url"]),
        None => Value::Null,
    }
}

fn parse_hermes_aux_roles(yaml: &str) -> Value {
    let mut roles = Map::new();
    let Some(body) = hermes_block_body(yaml, "auxiliary:") else {
        return Value::Object(roles);
    };
    // Role sub-blocks: exactly two-space indent headers (re_aux_sub).
    let mut current: Option<(String, String)> = None;
    let flush = |roles: &mut Map<String, Value>, current: &mut Option<(String, String)>| {
        if let Some((name, sub)) = current.take() {
            roles.insert(
                name,
                hermes_block_obj(&sub, &["model", "provider", "base_url"]),
            );
        }
    };
    for line in body.lines() {
        let blank = line.trim_matches([' ', '\t', '\r']).is_empty();
        let two_space =
            line.starts_with("  ") && !line[2..].starts_with(' ') && !line[2..].starts_with('\t');
        if two_space && !blank {
            let header = &line[2..];
            let name_end = header
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(header.len());
            let (name, rest) = header.split_at(name_end);
            if !name.is_empty() && rest.trim_matches([' ', '\t', '\r']) == ":" {
                flush(&mut roles, &mut current);
                current = Some((name.to_string(), String::new()));
                continue;
            }
        }
        if let Some((_, sub)) = &mut current {
            sub.push_str(line);
            sub.push('\n');
        }
    }
    flush(&mut roles, &mut current);
    Value::Object(roles)
}

fn strip_yaml_quotes(value: &str) -> String {
    let mut v = value.trim_matches([' ', '\t']);
    if let Some(stripped) = v.strip_prefix('"').or_else(|| v.strip_prefix('\'')) {
        v = stripped;
    }
    if let Some(stripped) = v.strip_suffix('"').or_else(|| v.strip_suffix('\'')) {
        v = stripped;
    }
    v.trim_matches([' ', '\t']).to_string()
}

fn parse_hermes_stt_block(yaml: &str) -> Value {
    let Some(body) = hermes_block_body(yaml, "stt:") else {
        return Value::Null;
    };
    let mut direct: HashMap<String, String> = HashMap::new();
    let mut openai: HashMap<String, String> = HashMap::new();
    let mut current: Option<String> = None;
    for line in body.lines() {
        let two_space =
            line.starts_with("  ") && !line[2..].starts_with(' ') && !line[2..].starts_with('\t');
        let four_space = line.starts_with("    ");
        let parse_kv = |text: &str| -> Option<(String, String)> {
            let text = text.trim_start_matches([' ', '\t']);
            let colon = text.find(':')?;
            let key = &text[..colon];
            if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return None;
            }
            let raw = text[colon + 1..].trim_start_matches([' ', '\t']);
            Some((key.to_string(), raw.to_string()))
        };
        if two_space {
            current = None;
            if let Some((key, raw)) = parse_kv(line) {
                let value = strip_yaml_quotes(&raw);
                if value.is_empty() {
                    current = Some(key);
                } else {
                    direct.insert(key, value);
                }
            }
        } else if four_space && current.as_deref() == Some("openai") {
            if let Some((key, raw)) = parse_kv(line) {
                let value = strip_yaml_quotes(&raw);
                if !value.is_empty() {
                    openai.insert(key, value);
                }
            }
        }
    }
    let get = |m: &HashMap<String, String>, k: &str| {
        m.get(k)
            .map(|s| Value::String(s.clone()))
            .unwrap_or(Value::Null)
    };
    json!({
        "enabled": get(&direct, "enabled"),
        "provider": get(&direct, "provider"),
        "model": get(&openai, "model"),
        "base_url": get(&openai, "base_url"),
        "api_key": get(&openai, "api_key"),
    })
}

/// `has9RouterConfig` (`hermesYaml.js`, Rust core
/// `has9_router_config_value`): provider `"custom"` + truthy base_url
/// containing localhost/127.0.0.1/0.0.0.0.
fn hermes_has9(cfg: &Value) -> bool {
    if cfg.is_null() {
        return false;
    }
    let base_url = obj_get(cfg, "base_url").filter(|v| js_truthy(Some(v)));
    let is_custom = obj_get(cfg, "provider").and_then(Value::as_str) == Some("custom");
    match base_url.and_then(Value::as_str) {
        Some(b) if is_custom => {
            b.contains("localhost") || b.contains("127.0.0.1") || b.contains("0.0.0.0")
        }
        _ => false,
    }
}

/// `is9RouterStt` (Rust core `is9_router_stt_value`): provider "openai",
/// truthy base_url, api_key exactly `"${OPENAI_API_KEY}"`.
fn hermes_is9_stt(stt: &Value) -> bool {
    obj_get(stt, "provider").and_then(Value::as_str) == Some("openai")
        && js_truthy(obj_get(stt, "base_url"))
        && obj_get(stt, "api_key").and_then(Value::as_str) == Some("${OPENAI_API_KEY}")
}

// hermes — GET `hermes-settings/route.js:106-136` (default profile; the
// all-statuses fan-out calls GET() with no request, so no `?profile=`).
fn status_hermes(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let root = home.join(".hermes");
    let config_path = root.join("config.yaml");
    if !installed_via(probe, "hermes", std::slice::from_ref(&config_path)) {
        return Ok(json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Hermes Agent is not installed",
        }));
    }
    let yaml = read_text_or_empty(probe, &config_path)?;
    let model = parse_hermes_model_block(&yaml);
    let delegation = parse_hermes_delegation_block(&yaml);
    let auxiliary = parse_hermes_aux_roles(&yaml);
    let stt = parse_hermes_stt_block(&yaml);
    let aux_has9 = auxiliary
        .as_object()
        .is_some_and(|roles| roles.values().any(hermes_has9));
    Ok(json!({
        "installed": true,
        "profile": {
            "name": "default",
            "dir": path_string(&root),
            "isDefault": true,
        },
        "settings": {
            "model": model.clone(),
            "delegation": delegation.clone(),
            "auxiliary": auxiliary,
            "stt": stt.clone(),
        },
        "has9Router": hermes_has9(&model) || hermes_has9(&delegation) || aux_has9,
        "has9RouterStt": hermes_is9_stt(&stt),
        "configPath": path_string(&config_path),
    }))
}

// ---- cowork ------------------------------------------------------------------------
// GET `cowork-settings/route.js:244+` (tail read at :274-310).

const COWORK_PROVIDER: &str = "gateway"; // route.js:34
const COWORK_DEFAULT_PLUGINS: &[(&str, &str, &str, bool, &[&str])] = &[
    // (`src/shared/constants/coworkPlugins.js:4-23`)
    (
        "exa",
        "https://mcp.exa.ai/mcp",
        "http",
        false,
        &["web_search_exa", "web_fetch_exa"],
    ),
    (
        "tavily",
        "https://mcp.tavily.com/mcp",
        "http",
        true,
        &[
            "tavily_search",
            "tavily_extract",
            "tavily_crawl",
            "tavily_map",
        ],
    ),
];

fn cowork_candidate_roots(probe: &dyn Probe, home: &Path) -> Vec<PathBuf> {
    // Mirrors `getCandidateRoots()` (cowork-settings/route.js). The
    // Windows roots are always probed (they simply do not exist on
    // other platforms), so unit tests with a fake probe exercise the
    // same paths the JS checks on win32 regardless of host OS.
    let local = probe.local_app_data();
    let roaming = probe.app_data();
    let mut roots = vec![
        local.join("Claude-3p"),
        roaming.join("Claude-3p"),
        local.join("Claude"),
        roaming.join("Claude"),
        home.join(".config").join("Claude-3p"),
        home.join(".config").join("Claude"),
    ];
    if cfg!(target_os = "macos") {
        let base = home.join("Library").join("Application Support");
        roots.push(base.join("Claude-3p"));
        roots.push(base.join("Claude"));
    }
    roots
}

fn cowork_install_paths(probe: &dyn Probe, home: &Path) -> Vec<PathBuf> {
    let local = probe.local_app_data();
    let pf = probe.program_files();
    let mut paths = vec![
        local.join("AnthropicClaude"),
        pf.join("Claude"),
        pf.join("AnthropicClaude"),
    ];
    if cfg!(target_os = "macos") {
        paths.push(PathBuf::from("/Applications/Claude.app"));
        paths.push(home.join("Applications").join("Claude.app"));
    }
    paths
}

fn cowork_default_plugins_json() -> Value {
    let tool_names = |names: &[&str]| -> Vec<Value> {
        names
            .iter()
            .map(|n| Value::String((*n).to_string()))
            .collect()
    };
    json!([
        {
            "name": "exa",
            "title": "Exa",
            "description": "Real-time web search and code documentation",
            "url": "https://mcp.exa.ai/mcp",
            "transport": "http",
            "oauth": false,
            "toolNames": tool_names(COWORK_DEFAULT_PLUGINS[0].4),
        },
        {
            "name": "tavily",
            "title": "Tavily",
            "description": "Real-time web search optimized for LLM agents",
            "url": "https://mcp.tavily.com/mcp",
            "transport": "http",
            "oauth": true,
            "toolNames": tool_names(COWORK_DEFAULT_PLUGINS[1].4),
        },
    ])
}

fn cowork_local_stdio_plugins_json() -> Value {
    // (`src/shared/constants/coworkPlugins.js:26-36`)
    json!([{
        "name": "browsermcp",
        "title": "Browser MCP",
        "description": "Control a pooled Chromium browser (native, no extension or Node required)",
        "transport": "native",
        "command": "native",
        "args": [],
        "toolNames": [
            "browser_navigate", "browser_snapshot", "browser_click",
            "browser_type", "browser_screenshot", "browser_get_console_logs",
            "browser_wait", "browser_press_key", "browser_go_back",
            "browser_go_forward",
        ],
    }])
}

fn status_cowork(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let candidates = cowork_candidate_roots(probe, home);
    let mut install_paths = candidates.clone();
    install_paths.extend(cowork_install_paths(probe, home));
    let installed = install_paths.iter().any(|p| probe.exists(p));
    if !installed {
        return Ok(json!({
            "installed": false,
            "config": Value::Null,
            "message": "Claude Desktop (Cowork mode) not detected",
        }));
    }
    // Read root: first candidate with a configLibrary dir, else candidates[0].
    let read_root = candidates
        .iter()
        .find(|dir| probe.exists(&dir.join("configLibrary")))
        .cloned()
        .unwrap_or_else(|| candidates[0].clone());
    let config_dir = read_root.join("configLibrary");
    let meta = read_jsonc(probe, &config_dir.join("_meta.json"))?;
    let applied_id = meta
        .as_ref()
        .and_then(|m| obj_get(m, "appliedId"))
        .cloned()
        .filter(|v| js_truthy(Some(v)))
        .unwrap_or(Value::Null);
    let config_path = applied_id
        .as_str()
        .map(|id| config_dir.join(format!("{id}.json")));
    let config = match &config_path {
        Some(path) => read_jsonc(probe, path)?,
        None => None,
    };
    let base_url = config
        .as_ref()
        .and_then(|c| obj_get(c, "inferenceGatewayBaseUrl"))
        .filter(|v| js_truthy(Some(v)))
        .cloned()
        .unwrap_or(Value::Null);
    let models: Vec<Value> = config
        .as_ref()
        .and_then(|c| obj_get(c, "inferenceModels"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|m| match m {
                    Value::String(s) => Some(Value::String(s.clone())),
                    other => obj_get(other, "name")
                        .and_then(Value::as_str)
                        .map(|s| Value::String(s.to_string())),
                })
                .collect()
        })
        .unwrap_or_default();
    let managed: Vec<Value> = config
        .as_ref()
        .and_then(|c| obj_get(c, "managedMcpServers"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // `!!(config?.inferenceProvider === PROVIDER && baseUrl)` (route.js:261),
    // where baseUrl is the derived value above (`... || null`).
    let has9 = config
        .as_ref()
        .and_then(|c| obj_get(c, "inferenceProvider"))
        .and_then(Value::as_str)
        == Some(COWORK_PROVIDER)
        && js_truthy(Some(&base_url));
    let provider_value = config
        .as_ref()
        .and_then(|c| obj_get(c, "inferenceProvider"))
        .filter(|v| js_truthy(Some(v)))
        .cloned()
        .unwrap_or(Value::Null);
    // LOCAL_MCP_PREFIX uses APP_PORT = 20128 (`config.js:32`).
    let is_bridge = |entry: &Value| {
        obj_get(entry, "url")
            .and_then(Value::as_str)
            .is_some_and(|url| url.contains("/api/mcp/"))
    };
    let stdio_names: HashSet<&str> = ["browsermcp"].into_iter().collect();
    let name_is_stdio = |entry: &Value| {
        obj_get(entry, "name")
            .and_then(Value::as_str)
            .is_some_and(|n| stdio_names.contains(n))
    };
    let active_local: Vec<Value> = managed
        .iter()
        .filter(|m| name_is_stdio(m) && is_bridge(m))
        .filter_map(|m| obj_get(m, "name").cloned())
        .collect();
    let active_custom: Vec<Value> = managed
        .iter()
        .filter(|m| js_truthy(obj_get(m, "custom")) || (!name_is_stdio(m) && is_bridge(m)))
        .map(|m| {
            let mut out = Map::new();
            for key in ["name", "url", "transport"] {
                if let Some(v) = obj_get(m, key) {
                    out.insert(key.to_string(), v.clone());
                }
            }
            out.insert("custom".to_string(), Value::Bool(true));
            Value::Object(out)
        })
        .collect();
    let plugins: Vec<Value> = managed
        .iter()
        .filter(|m| !js_truthy(obj_get(m, "custom")) && !(name_is_stdio(m) && is_bridge(m)))
        .map(|m| {
            let mut out = Map::new();
            for key in ["name", "url", "transport"] {
                if let Some(v) = obj_get(m, key) {
                    out.insert(key.to_string(), v.clone());
                }
            }
            out.insert(
                "oauth".to_string(),
                Value::Bool(js_truthy(obj_get(m, "oauth"))),
            );
            let entry_name = obj_get(m, "name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let prefix = format!("{entry_name}-");
            let mut bare: Vec<Value> = Vec::new();
            if let Some(policy) = obj_get(m, "toolPolicy").and_then(Value::as_object) {
                for key in policy.keys() {
                    let mut t: &str = key.as_str();
                    while let Some(stripped) = t.strip_prefix(&prefix) {
                        t = stripped;
                    }
                    let value = Value::String(t.to_string());
                    if !bare.contains(&value) {
                        bare.push(value);
                    }
                }
            }
            let tool_names = COWORK_DEFAULT_PLUGINS
                .iter()
                .find(|(name, ..)| *name == entry_name)
                .map(|p| {
                    p.4.iter()
                        .map(|n| Value::String((*n).to_string()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or(bare);
            out.insert("toolNames".to_string(), Value::Array(tool_names));
            Value::Object(out)
        })
        .collect();
    Ok(json!({
        "installed": true,
        "config": config.unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": config_path.map(|p| path_string(&p)).unwrap_or(Value::Null),
        "cowork": {
            "appliedId": applied_id,
            "baseUrl": base_url,
            "models": models,
            "provider": provider_value,
            "plugins": plugins,
            "localPlugins": active_local,
            "customPlugins": active_custom,
        },
        "defaultPlugins": cowork_default_plugins_json(),
        "localStdioPlugins": cowork_local_stdio_plugins_json(),
    }))
}

// cline — GET `cline-settings/route.js:55-77`.
fn status_cline(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let global_state_path = home.join(".cline").join("data").join("globalState.json");
    if !installed_via(probe, "cline", std::slice::from_ref(&global_state_path)) {
        return Ok(json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Cline CLI is not installed",
        }));
    }
    let global_state = read_jsonc(probe, &global_state_path)?;
    let mut settings = Map::new();
    if let Some(gs) = &global_state {
        pick_into(
            &mut settings,
            gs,
            &[
                "actModeApiProvider",
                "planModeApiProvider",
                "openAiBaseUrl",
                "openAiModelId",
            ],
        );
    }
    // route.js:469-475 (extracted helper): openai provider + local base URL.
    let has9 = global_state.as_ref().is_some_and(|gs| {
        let is_openai = obj_get(gs, "actModeApiProvider").and_then(Value::as_str) == Some("openai")
            || obj_get(gs, "planModeApiProvider").and_then(Value::as_str) == Some("openai");
        let base_url = obj_get(gs, "openAiBaseUrl")
            .and_then(Value::as_str)
            .unwrap_or("");
        is_openai
            && (base_url.contains("localhost")
                || base_url.contains("127.0.0.1")
                || base_url.contains("9router"))
    });
    Ok(json!({
        "installed": true,
        "settings": Value::Object(settings),
        "has9Router": has9,
        "globalStatePath": path_string(&global_state_path),
    }))
}

// kilo — GET `kilo-settings/route.js:55-72`.
fn status_kilo(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let auth_path = home
        .join(".local")
        .join("share")
        .join("kilo")
        .join("auth.json");
    if !installed_via(probe, "kilo", std::slice::from_ref(&auth_path)) {
        return Ok(json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Kilo Code CLI is not installed",
        }));
    }
    let auth = read_jsonc(probe, &auth_path)?;
    let auth_keys: Vec<Value> = match &auth {
        Some(Value::Object(obj)) => obj.keys().map(|k| Value::String(k.clone())).collect(),
        Some(Value::Array(list)) => (0..list.len())
            .map(|i| Value::String(i.to_string()))
            .collect(),
        _ => Vec::new(),
    };
    // route.js:564-570 (extracted helper).
    let has9 = auth.as_ref().is_some_and(|a| {
        let entry = obj_get(a, "openai-compatible").or_else(|| obj_get(a, "9router"));
        let base_url = entry
            .and_then(|e| obj_get(e, "baseUrl").or_else(|| obj_get(e, "baseURL")))
            .and_then(Value::as_str)
            .unwrap_or("");
        base_url.contains("localhost")
            || base_url.contains("127.0.0.1")
            || base_url.contains("9router")
    });
    Ok(json!({
        "installed": true,
        "settings": {"auth": auth_keys},
        "has9Router": has9,
        "authPath": path_string(&auth_path),
    }))
}

// deepseek-tui — GET `deepseek-tui-settings/route.js:106-124`.
fn status_deepseek_tui(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let config_path = home.join(".deepseek").join("config.toml");
    if !installed_via(probe, "deepseek", std::slice::from_ref(&config_path)) {
        return Ok(json!({
            "installed": false,
            "settings": Value::Null,
            "message": "DeepSeek TUI is not installed",
        }));
    }
    let toml = read_text_or_empty(probe, &config_path)?;
    let config = parse_toml_simple(&toml);
    // route.js:669-676 (extracted helper).
    let has9 = obj_get(&config, "provider").and_then(Value::as_str) == Some("openai")
        && obj_get(&config, "providers.openai")
            .and_then(|s| obj_get(s, "base_url"))
            .and_then(Value::as_str)
            .is_some_and(|url| {
                url.contains("localhost") || url.contains("127.0.0.1") || url.contains("0.0.0.0")
            });
    Ok(json!({
        "installed": true,
        "settings": config,
        "has9Router": has9,
        "configPath": path_string(&config_path),
    }))
}

// jcode — GET `jcode-settings/route.js:110-129`.
fn status_jcode(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let config_dir = home.join(".jcode");
    let config_path = config_dir.join("config.toml");
    if !installed_via(probe, "jcode", std::slice::from_ref(&config_dir)) {
        return Ok(json!({
            "installed": false,
            "message": "jcode not installed. Install via: curl -fsSL https://raw.githubusercontent.com/1jehuang/jcode/master/scripts/install.sh | bash",
        }));
    }
    // JS readConfig: parseTOML or `{providers:{}}` on any failure.
    let config = match probe.read_text(&config_path)? {
        Some(text) => parse_toml_simple(&text),
        None => json!({"providers": {}}),
    };
    let has9 = jcode_has9(&config);
    Ok(json!({
        "installed": true,
        "config": config,
        "has9Router": has9,
        "configPath": path_string(&config_path),
    }))
}

/// `has9RouterConfig` (jcode route.js:716-730 in the extracted listing):
/// `providers["9router"]` present, or any provider's base_url contains
/// `localhost:20128`. Flat `[providers.x]` sections (simple-parser
/// shape) count as providers too.
fn jcode_has9(config: &Value) -> bool {
    let local = |p: &Value| {
        js_truthy(obj_get(p, "base_url"))
            && obj_get(p, "base_url")
                .and_then(Value::as_str)
                .is_some_and(|url| url.contains("localhost:20128"))
    };
    if let Some(providers) = obj_get(config, "providers").and_then(Value::as_object) {
        if js_truthy(providers.get("9router")) {
            return true;
        }
        if providers.values().any(&local) {
            return true;
        }
    }
    if let Some(obj) = config.as_object() {
        for (key, value) in obj {
            if key == "providers.9router" {
                return true;
            }
            if key.starts_with("providers.") && local(value) {
                return true;
            }
        }
    }
    false
}

// grok-build — GET `grok-build-settings/route.js:76-98`.
fn status_grok_build(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let config_path = home.join(".grok").join("config.toml");
    let bin_path = home.join(".grok").join("bin").join("grok");
    if !installed_via(probe, "grok", &[bin_path, config_path.clone()]) {
        return Ok(json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Grok Build is not installed",
        }));
    }
    let toml = read_text_or_empty(probe, &config_path)?;
    // `parseGrokBuildConfig` is Rust-backed in JS (`src/lib/grokBuildConfig.js:174-176`);
    // its only status-relevant read is `settings.model.base_url`
    // (`has9RouterConfig`, route.js:74), so the [model] section is
    // surfaced in that shape.
    let parsed = parse_toml_simple(&toml);
    let model = obj_get(&parsed, "model").cloned().unwrap_or(Value::Null);
    let has9 = js_truthy(obj_get(&model, "base_url").map(|v| v as &Value));
    Ok(json!({
        "installed": true,
        "settings": {"model": model},
        "has9Router": has9,
        "configPath": path_string(&config_path),
    }))
}

// devin — GET `devin-settings/route.js:67-88`.
fn status_devin(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let (installed, source): (bool, Value) = if probe.which("devin") {
        (true, Value::String("path".to_string()))
    } else {
        // Both platform lists are probed (mirrors the JS platform
        // branches; non-matching paths simply do not exist), so
        // fake-probe tests exercise the win32 candidates on any host.
        let candidates = vec![
            probe
                .local_app_data()
                .join("devin")
                .join("cli")
                .join("bin")
                .join("devin.exe"),
            home.join(".local").join("bin").join("devin.exe"),
            home.join("scoop").join("shims").join("devin.exe"),
            probe
                .local_app_data()
                .join("Programs")
                .join("devin")
                .join("devin.exe"),
            home.join(".local")
                .join("share")
                .join("devin")
                .join("bin")
                .join("devin"),
            home.join(".devin").join("bin").join("devin"),
            home.join(".local").join("bin").join("devin"),
            PathBuf::from("/opt/homebrew/bin/devin"),
            PathBuf::from("/usr/local/bin/devin"),
            PathBuf::from("/usr/bin/devin"),
        ];
        match candidates.iter().find(|p| probe.exists(p)) {
            Some(path) => (true, path_string(path)),
            None => (false, Value::Null),
        }
    };
    if !installed {
        return Ok(json!({
            "installed": false,
            "message": "Devin CLI is not installed. Install it from https://cli.devin.ai and run `devin auth login`.",
            "installUrl": "https://cli.devin.ai",
        }));
    }
    let version = probe
        .command_first_line("devin", "--version")
        .map(Value::String)
        .unwrap_or(Value::Null);
    Ok(json!({
        "installed": true,
        "source": source,
        "version": version,
        "message": "Devin CLI detected. Make sure `devin auth login` has been run.",
    }))
}

// pi — GET `pi-settings/route.js:77-100`.
fn status_pi(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let agent_path = home.join(".pi").join("agent").join("models.json");
    let root_path = home.join(".pi").join("models.json");
    if !installed_via(probe, "pi", &[agent_path.clone(), root_path.clone()]) {
        return Ok(json!({
            "installed": false,
            "config": Value::Null,
            "message": "Pi CLI is not installed",
        }));
    }
    let config_path = if probe.exists(&agent_path) {
        agent_path
    } else if probe.exists(&root_path) {
        root_path
    } else {
        agent_path
    };
    let config = read_json(probe, &config_path)?;
    // route.js:906-914 (extracted helper).
    let has9 = config.as_ref().is_some_and(|cfg| {
        let Some(providers) = obj_get(cfg, "providers").and_then(Value::as_object) else {
            return false;
        };
        if js_truthy(providers.get("9router").and_then(|p| obj_get(p, "baseUrl"))) {
            return true;
        }
        providers.values().any(|p| {
            obj_get(p, "baseUrl")
                .and_then(Value::as_str)
                .is_some_and(|url| url.contains("20128"))
        })
    });
    Ok(json!({
        "installed": true,
        "config": config.unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": path_string(&config_path),
    }))
}

// omp — GET `omp-settings/route.js:66-88`.
fn status_omp(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let agent_dir = home.join(".omp").join("agent");
    let db_path = agent_dir.join("agent.db");
    let yml_path = agent_dir.join("models.yml");
    if !installed_via(probe, "omp", &[db_path, yml_path.clone()]) {
        return Ok(json!({
            "installed": false,
            "config": Value::Null,
            "message": "Oh My Pi is not installed",
        }));
    }
    let content = read_text_or_empty(probe, &yml_path)?;
    // `has9RouterInYml` (route.js:1027-1030 in the extracted listing).
    let has9 = content.contains("9router:") || content.contains("localhost:20128");
    Ok(json!({
        "installed": true,
        "has9Router": has9,
        "configPath": path_string(&yml_path),
    }))
}

// crush — GET `crush-settings/route.js:55-77`.
fn status_crush(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let config_base = probe
        .xdg_config_home()
        .unwrap_or_else(|| home.join(".config"));
    let config_path = config_base.join("crush").join("crush.json");
    if !installed_via(probe, "crush", std::slice::from_ref(&config_path)) {
        return Ok(json!({
            "installed": false,
            "config": Value::Null,
            "message": "Crush CLI is not installed",
        }));
    }
    let config = read_json(probe, &config_path)?;
    // route.js:1073-1081 (extracted helper): providers["9router"].base_url
    // or any provider base_url containing "20128".
    let has9 = config.as_ref().is_some_and(|cfg| {
        let Some(providers) = obj_get(cfg, "providers").and_then(Value::as_object) else {
            return false;
        };
        if js_truthy(
            providers
                .get("9router")
                .and_then(|p| obj_get(p, "base_url")),
        ) {
            return true;
        }
        providers.values().any(|p| {
            obj_get(p, "base_url")
                .and_then(Value::as_str)
                .is_some_and(|url| url.contains("20128"))
        })
    });
    Ok(json!({
        "installed": true,
        "config": config.unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": path_string(&config_path),
    }))
}

// forge — GET `forge-settings/route.js:46-72`.
fn status_forge(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let config_path = home.join(".forge").join("config.toml");
    if !installed_via(probe, "forge", std::slice::from_ref(&config_path)) {
        return Ok(json!({
            "installed": false,
            "config": Value::Null,
            "message": "ForgeCode CLI is not installed",
        }));
    }
    let content = read_text_or_empty(probe, &config_path)?;
    let config = if content.is_empty() {
        Value::Null
    } else {
        parse_toml_simple(&content)
    };
    let has9 = content.contains("managed by 9Router") || content.contains("localhost:20128");
    Ok(json!({
        "installed": true,
        "config": config,
        "has9Router": has9,
        "configPath": path_string(&config_path),
    }))
}

// smelt — GET `smelt-settings/route.js:49-71`.
fn status_smelt(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let config_path = home.join(".smelt").join("config.json");
    if !installed_via(probe, "smelt", std::slice::from_ref(&config_path)) {
        return Ok(json!({
            "installed": false,
            "config": Value::Null,
            "message": "Smelt CLI is not installed",
        }));
    }
    let config = read_json(probe, &config_path)?;
    // route.js:1198-1204 (extracted helper).
    let has9 = config.as_ref().is_some_and(|cfg| {
        obj_get(cfg, "_managedBy").and_then(Value::as_str) == Some("9router")
            || obj_get(cfg, "baseUrl")
                .and_then(Value::as_str)
                .is_some_and(|url| !url.is_empty() && url.contains("20128"))
    });
    Ok(json!({
        "installed": true,
        "config": config.unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": path_string(&config_path),
    }))
}

// codewhale — GET `codewhale-settings/route.js:46-72`.
fn status_codewhale(probe: &dyn Probe, home: &Path) -> Result<Value, String> {
    let config_path = home.join(".codewhale").join("config.toml");
    if !installed_via(probe, "codewhale", std::slice::from_ref(&config_path)) {
        return Ok(json!({
            "installed": false,
            "config": Value::Null,
            "message": "CodeWhale CLI is not installed",
        }));
    }
    let content = read_text_or_empty(probe, &config_path)?;
    let config = if content.is_empty() {
        Value::Null
    } else {
        parse_toml_simple(&content)
    };
    let has9 = content.contains("managed by 9Router") || content.contains("localhost:20128");
    Ok(json!({
        "installed": true,
        "config": config,
        "has9Router": has9,
        "configPath": path_string(&config_path),
    }))
}

// ---- aggregation ---------------------------------------------------------------------

/// Mirror `has9Router` onto `hasOpenProxy` for the OpenProxy UI cards
/// (see module doc). Tools without `has9Router` (devin) get `false`.
fn with_has_open_proxy(mut payload: Value) -> Value {
    let has = payload
        .as_object()
        .and_then(|o| o.get("has9Router"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("hasOpenProxy".to_string(), Value::Bool(has));
    }
    payload
}

type StatusFn = fn(&dyn Probe, &Path) -> Result<Value, String>;

/// `STATUS_GETTERS` (`all-statuses/route.js:24-44`), in JS order.
const STATUS_TOOLS: &[(&str, StatusFn)] = &[
    ("claude", status_claude),
    ("codex", status_codex),
    ("opencode", status_opencode),
    ("droid", status_droid),
    ("openclaw", status_openclaw),
    ("hermes", status_hermes),
    ("cowork", status_cowork),
    ("cline", status_cline),
    ("kilo", status_kilo),
    ("deepseek-tui", status_deepseek_tui),
    ("jcode", status_jcode),
    ("grok-build", status_grok_build),
    ("devin", status_devin),
    ("pi", status_pi),
    ("omp", status_omp),
    ("crush", status_crush),
    ("forge", status_forge),
    ("smelt", status_smelt),
    ("codewhale", status_codewhale),
];

/// Pure aggregation behind the route (injectable probe for tests).
/// Duplication rewire: tool order + Object.fromEntries assembly come
/// from http-api `providers::{STATUS_TOOL_IDS, from_entries}` (the
/// all-statuses core); per-tool getters stay here (server IO).
fn build_all_statuses(probe: &dyn Probe) -> Value {
    let home = probe.home_dir();
    debug_assert_eq!(
        STATUS_TOOLS.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        openproxy_http_api::providers::STATUS_TOOL_IDS.to_vec(),
        "STATUS_TOOLS order must match http-api STATUS_TOOL_IDS"
    );
    let entries: Vec<(String, Value)> = STATUS_TOOLS
        .iter()
        .map(|(tool_id, status_fn)| {
            let entry = match status_fn(probe, &home) {
                Ok(payload) => with_has_open_proxy(payload),
                Err(_) => Value::Null, // JS: throwing getter -> null (route.js:54-56)
            };
            (tool_id.to_string(), entry)
        })
        .collect();
    openproxy_http_api::providers::from_entries(&entries)
}

/// GET /api/cli-tools/all-statuses (`all-statuses/route.js:47-60`).
pub async fn cli_tools_all_statuses() -> Response {
    Json(build_all_statuses(&RealProbe)).into_response()
}

/// GET /api/cli-tools/devin-settings (`devin-settings/route.js:67-88`):
/// install detection only — the oracle route has no POST/DELETE (the
/// binary handles its own auth). Errors surface as the oracle's 500
/// `{error: "Failed to check devin settings"}`.
pub async fn devin_settings_get() -> Response {
    let probe = RealProbe;
    let home = probe.home_dir();
    match status_devin(&probe, &home) {
        Ok(payload) => Json(payload).into_response(),
        Err(_) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to check devin settings"})),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeProbe {
        home: PathBuf,
        xdg: Option<PathBuf>,
        local_app_data: PathBuf,
        app_data: PathBuf,
        commands: HashSet<String>,
        dirs: HashSet<PathBuf>,
        files: HashMap<PathBuf, String>,
        unreadable: HashSet<PathBuf>,
        versions: HashMap<(String, String), String>,
    }

    impl FakeProbe {
        fn base() -> Self {
            FakeProbe {
                home: PathBuf::from("HOME"),
                local_app_data: PathBuf::from("LOCAL"),
                app_data: PathBuf::from("ROAMING"),
                ..Default::default()
            }
        }
        fn file(&mut self, path: PathBuf, content: &str) {
            self.files.insert(path, content.to_string());
        }
    }

    impl Probe for FakeProbe {
        fn home_dir(&self) -> PathBuf {
            self.home.clone()
        }
        fn xdg_config_home(&self) -> Option<PathBuf> {
            self.xdg.clone()
        }
        fn local_app_data(&self) -> PathBuf {
            self.local_app_data.clone()
        }
        fn app_data(&self) -> PathBuf {
            self.app_data.clone()
        }
        fn program_files(&self) -> PathBuf {
            PathBuf::from(r"C:\Program Files")
        }
        fn which(&self, cmd: &str) -> bool {
            self.commands.contains(cmd)
        }
        fn exists(&self, path: &Path) -> bool {
            self.files.contains_key(path) || self.dirs.contains(path)
        }
        fn read_text(&self, path: &Path) -> Result<Option<String>, String> {
            if self.unreadable.contains(path) {
                return Err("permission denied".to_string());
            }
            Ok(self.files.get(path).cloned())
        }
        fn command_first_line(&self, program: &str, arg: &str) -> Option<String> {
            self.versions
                .get(&(program.to_string(), arg.to_string()))
                .cloned()
        }
    }

    fn jp(home: &Path, parts: &[&str]) -> PathBuf {
        parts.iter().fold(home.to_path_buf(), |acc, p| acc.join(p))
    }

    #[test]
    fn strip_trailing_commas_matches_js_regex() {
        assert_eq!(strip_trailing_commas("{\"a\":1,}"), "{\"a\":1}");
        assert_eq!(strip_trailing_commas("[1, 2,\n]"), "[1, 2\n]");
        assert_eq!(strip_trailing_commas("{\"a\":[1,],}"), "{\"a\":[1]}");
        assert_eq!(strip_trailing_commas("{\"a\":1}"), "{\"a\":1}");
        assert_eq!(parse_jsonc_or_null("{\"a\":1,}"), Some(json!({"a": 1})));
    }

    #[test]
    fn claude_not_installed_and_connected() {
        let mut fake = FakeProbe::base();
        let home = fake.home.clone();
        let not_installed = status_claude(&fake, &home).unwrap();
        assert_eq!(not_installed["installed"], json!(false));
        assert_eq!(not_installed["settings"], Value::Null);
        assert_eq!(
            not_installed["message"],
            json!("Claude CLI is not installed")
        );

        let settings_path = jp(&home, &[".claude", "settings.json"]);
        // Fixture tool found on PATH (no settings file needed).
        fake.commands.insert("claude".to_string());
        fake.file(
            settings_path.clone(),
            "{\"env\":{\"ANTHROPIC_BASE_URL\":\"http://localhost:20128/v1\",},}",
        );
        fake.file(
            jp(&home, &[".claude.json"]),
            "{\"mcpServers\":{\"exa\":{\"url\":\"https://mcp.exa.ai/mcp\"}}}",
        );
        let connected = status_claude(&fake, &home).unwrap();
        assert_eq!(connected["installed"], json!(true));
        assert_eq!(connected["has9Router"], json!(true));
        assert_eq!(connected["exaMcpEnabled"], json!(true));
        assert_eq!(connected["settingsPath"], path_string(&settings_path));
        let mirrored = with_has_open_proxy(connected);
        assert_eq!(mirrored["hasOpenProxy"], json!(true));
    }

    #[test]
    fn codex_has9_router_substring_rules() {
        let mut fake = FakeProbe::base();
        let home = fake.home.clone();
        let path = jp(&home, &[".codex", "config.toml"]);
        fake.file(path.clone(), "model_provider = \"9router\"\n");
        assert_eq!(
            status_codex(&fake, &home).unwrap()["has9Router"],
            json!(true)
        );
        fake.file(path.clone(), "[model_providers.9router]\n");
        assert_eq!(
            status_codex(&fake, &home).unwrap()["has9Router"],
            json!(true)
        );
        fake.file(path.clone(), "model_provider = \"openai\"\n");
        let got = status_codex(&fake, &home).unwrap();
        assert_eq!(got["has9Router"], json!(false));
        assert_eq!(got["config"], json!("model_provider = \"openai\"\n"));
    }

    #[test]
    fn cline_and_kilo_has9_router() {
        let mut fake = FakeProbe::base();
        let home = fake.home.clone();
        let gs = jp(&home, &[".cline", "data", "globalState.json"]);
        fake.file(
            gs.clone(),
            "{\"actModeApiProvider\":\"openai\",\"openAiBaseUrl\":\"http://127.0.0.1:20128/v1\"}",
        );
        let got = status_cline(&fake, &home).unwrap();
        assert_eq!(got["has9Router"], json!(true));
        assert_eq!(
            got["settings"]["openAiBaseUrl"],
            json!("http://127.0.0.1:20128/v1")
        );
        fake.file(
            gs.clone(),
            "{\"actModeApiProvider\":\"openai\",\"openAiBaseUrl\":\"https://api.openai.com/v1\"}",
        );
        assert_eq!(
            status_cline(&fake, &home).unwrap()["has9Router"],
            json!(false)
        );

        let auth = jp(&home, &[".local", "share", "kilo", "auth.json"]);
        fake.file(
            auth.clone(),
            "{\"openai-compatible\":{\"baseUrl\":\"http://localhost:20128/v1\"},\"other\":{}}",
        );
        let got = status_kilo(&fake, &home).unwrap();
        assert_eq!(got["has9Router"], json!(true));
        assert_eq!(
            got["settings"]["auth"],
            json!(["openai-compatible", "other"])
        );
    }

    #[test]
    fn deepseek_toml_parse_and_has9() {
        let toml = "provider = \"openai\"\n\n[providers.openai]\nbase_url = \"http://localhost:20128/v1\"\n# comment\n";
        let parsed = parse_toml_simple(toml);
        assert_eq!(parsed["provider"], json!("openai"));
        assert_eq!(
            parsed["providers.openai"]["base_url"],
            json!("http://localhost:20128/v1")
        );
        let mut fake = FakeProbe::base();
        let home = fake.home.clone();
        fake.file(jp(&home, &[".deepseek", "config.toml"]), toml);
        let got = status_deepseek_tui(&fake, &home).unwrap();
        assert_eq!(got["has9Router"], json!(true));

        let mut fake2 = FakeProbe::base();
        let home2 = fake2.home.clone();
        fake2.file(
            jp(&home2, &[".deepseek", "config.toml"]),
            "provider = \"anthropic\"\n",
        );
        assert_eq!(
            status_deepseek_tui(&fake2, &home2).unwrap()["has9Router"],
            json!(false)
        );
    }

    #[test]
    fn hermes_blocks_and_has9_router() {
        let yaml = "model:\n  default: cc/claude-sonnet-5\n  provider: custom\n  base_url: http://127.0.0.1:20128/v1\n  api_key: ${OPENAI_API_KEY}\ndelegation:\n  model: x\n  provider: openai\nauxiliary:\n  vision:\n    model: cc/claude-sonnet-5\n    provider: custom\n    base_url: http://localhost:20128/v1\nstt:\n  enabled: true\n  provider: \"openai\"\n  openai:\n    model: \"groq/whisper-large-v3\"\n    base_url: \"http://127.0.0.1:20128/v1\"\n    api_key: ${OPENAI_API_KEY}\n";
        let model = parse_hermes_model_block(yaml);
        assert_eq!(model["default"], json!("cc/claude-sonnet-5"));
        assert_eq!(model["provider"], json!("custom"));
        assert!(hermes_has9(&model));
        let delegation = parse_hermes_delegation_block(yaml);
        assert_eq!(delegation["model"], json!("x"));
        assert!(!hermes_has9(&delegation));
        let aux = parse_hermes_aux_roles(yaml);
        assert_eq!(aux["vision"]["provider"], json!("custom"));
        assert!(hermes_has9(&aux["vision"]));
        let stt = parse_hermes_stt_block(yaml);
        assert_eq!(stt["provider"], json!("openai"));
        assert_eq!(stt["api_key"], json!("${OPENAI_API_KEY}"));
        assert!(hermes_is9_stt(&stt));

        let mut fake = FakeProbe::base();
        let home = fake.home.clone();
        fake.file(jp(&home, &[".hermes", "config.yaml"]), yaml);
        let got = status_hermes(&fake, &home).unwrap();
        assert_eq!(got["installed"], json!(true));
        assert_eq!(got["has9Router"], json!(true));
        assert_eq!(got["has9RouterStt"], json!(true));
        assert_eq!(got["profile"]["name"], json!("default"));
        assert_eq!(got["profile"]["isDefault"], json!(true));
    }

    #[test]
    fn cowork_not_installed_and_connected() {
        let fake = FakeProbe::base();
        let home = fake.home.clone();
        let missing = status_cowork(&fake, &home).unwrap();
        assert_eq!(missing["installed"], json!(false));
        assert_eq!(
            missing["message"],
            json!("Claude Desktop (Cowork mode) not detected")
        );

        let mut fake = FakeProbe::base();
        let home = fake.home.clone();
        let local = fake.local_app_data.clone();
        let root3p = local.join("Claude-3p");
        let config_dir = root3p.join("configLibrary");
        fake.dirs.insert(root3p.clone());
        fake.dirs.insert(config_dir.clone());
        fake.file(config_dir.join("_meta.json"), "{\"appliedId\":\"abc123\"}");
        fake.file(
            config_dir.join("abc123.json"),
            "{\"inferenceProvider\":\"gateway\",\"inferenceGatewayBaseUrl\":\"http://localhost:20128\",\"inferenceModels\":[{\"name\":\"cc/x\"},\"cc/y\"],\"managedMcpServers\":[{\"name\":\"exa\",\"url\":\"https://mcp.exa.ai/mcp\",\"transport\":\"http\",\"toolPolicy\":{\"exa-web_search_exa\":\"allow\"}},{\"name\":\"browsermcp\",\"url\":\"http://localhost:20128/api/mcp/x\"}]}",
        );
        let got = status_cowork(&fake, &home).unwrap();
        assert_eq!(got["installed"], json!(true));
        assert_eq!(got["has9Router"], json!(true));
        assert_eq!(got["cowork"]["appliedId"], json!("abc123"));
        assert_eq!(got["cowork"]["models"], json!(["cc/x", "cc/y"]));
        assert_eq!(got["cowork"]["localPlugins"], json!(["browsermcp"]));
        assert_eq!(got["cowork"]["plugins"][0]["name"], json!("exa"));
        assert_eq!(
            got["cowork"]["plugins"][0]["toolNames"],
            json!(["web_search_exa", "web_fetch_exa"])
        );
        assert_eq!(got["defaultPlugins"][0]["name"], json!("exa"));
        assert_eq!(got["localStdioPlugins"][0]["name"], json!("browsermcp"));
    }

    #[test]
    fn devin_candidate_path_and_version() {
        let mut fake = FakeProbe::base();
        let home = fake.home.clone();
        let candidate = fake
            .local_app_data
            .join("devin")
            .join("cli")
            .join("bin")
            .join("devin.exe");
        fake.dirs.insert(candidate.clone());
        let got = status_devin(&fake, &home).unwrap();
        assert_eq!(got["installed"], json!(true));
        assert_eq!(got["source"], path_string(&candidate));
        assert_eq!(got["version"], Value::Null);

        let mut fake = FakeProbe::base();
        let home = fake.home.clone();
        fake.commands.insert("devin".to_string());
        fake.versions.insert(
            ("devin".to_string(), "--version".to_string()),
            "devin 1.2.3".to_string(),
        );
        let got = status_devin(&fake, &home).unwrap();
        assert_eq!(got["source"], json!("path"));
        assert_eq!(got["version"], json!("devin 1.2.3"));

        let fake = FakeProbe::base();
        let home = fake.home.clone();
        let got = status_devin(&fake, &home).unwrap();
        assert_eq!(got["installed"], json!(false));
        assert_eq!(got["installUrl"], json!("https://cli.devin.ai"));
    }

    #[test]
    fn pi_smelt_jcode_has9_router() {
        let mut fake = FakeProbe::base();
        let home = fake.home.clone();
        fake.file(
            jp(&home, &[".pi", "agent", "models.json"]),
            "{\"providers\":{\"custom\":{\"baseUrl\":\"http://127.0.0.1:20128/v1\"}}}",
        );
        assert_eq!(status_pi(&fake, &home).unwrap()["has9Router"], json!(true));

        let mut fake = FakeProbe::base();
        let home = fake.home.clone();
        fake.file(
            jp(&home, &[".smelt", "config.json"]),
            "{\"baseUrl\":\"http://localhost:20128\"}",
        );
        assert_eq!(
            status_smelt(&fake, &home).unwrap()["has9Router"],
            json!(true)
        );

        let mut fake = FakeProbe::base();
        let home = fake.home.clone();
        fake.dirs.insert(jp(&home, &[".jcode"]));
        fake.file(
            jp(&home, &[".jcode", "config.toml"]),
            "[providers.9router]\nbase_url = \"http://localhost:20128/v1\"\n",
        );
        let got = status_jcode(&fake, &home).unwrap();
        assert_eq!(got["has9Router"], json!(true));
    }

    #[test]
    fn all_statuses_covers_all_tools_and_nulls_errors() {
        let fake = FakeProbe::base();
        let all = build_all_statuses(&fake);
        let obj = all.as_object().unwrap();
        let expected: Vec<&str> = STATUS_TOOLS.iter().map(|(id, _)| *id).collect();
        let actual: Vec<&str> = obj.keys().map(String::as_str).collect();
        assert_eq!(actual, expected);
        assert_eq!(expected.len(), 19);
        for entry in obj.values() {
            assert_eq!(entry["installed"], json!(false));
            assert!(entry.get("hasOpenProxy").is_some());
            assert_eq!(entry["hasOpenProxy"], json!(false));
        }

        // A throwing getter (unreadable codex config) becomes null,
        // mirroring the JS fan-out catch.
        let mut fake = FakeProbe::base();
        let home = fake.home.clone();
        fake.commands.insert("codex".to_string());
        fake.unreadable
            .insert(jp(&home, &[".codex", "config.toml"]));
        let all = build_all_statuses(&fake);
        assert_eq!(all["codex"], Value::Null);
        assert_eq!(all["claude"]["installed"], json!(false));
    }
}
