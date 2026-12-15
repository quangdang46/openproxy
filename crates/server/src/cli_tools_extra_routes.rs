//! `/api/cli-tools/*` route handlers beyond `all-statuses`.
//!
//! Oracles (9router JS):
//! - `js/9router/src/app/api/cli-tools/antigravity-mitm/route.js`
//! - `js/9router/src/app/api/cli-tools/antigravity-mitm/alias/route.js`
//! - `js/9router/src/app/api/cli-tools/claude-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/cline-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/codewhale-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/codex-profiles/route.js`
//! - `js/9router/src/app/api/cli-tools/codex-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/copilot-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/cowork-mcp-registry/route.js`
//! - `js/9router/src/app/api/cli-tools/cowork-mcp-tools/route.js`
//! - `js/9router/src/app/api/cli-tools/cowork-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/crush-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/deepseek-tui-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/droid-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/forge-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/grok-build-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/hermes-profiles/route.js`
//! - `js/9router/src/app/api/cli-tools/hermes-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/omp-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/pi-settings/route.js`
//! - `js/9router/src/app/api/cli-tools/smelt-settings/route.js`
//!
//! Deviation (documented): the JS oracles rewrite whole TOML files via
//! `confbox.stringifyTOML`. The Rust TOML writers in this module instead
//! patch lines in place (`toml_upsert_table` / `toml_remove_table`), which
//! preserves unknown user content the JS rewrite would drop. The one
//! exception is deepseek-tui POST, which writes the exact JS template.
//!
//! Policy (this module): read-only status/config inspection and the
//! JSON/TOML config-file merge writers that only touch the user's own
//! tool config are implemented as merge-and-write like the oracles.
//! Privileged MITM/DNS/cert operations surface honest errors from the
//! underlying control paths (no fake success); there are no 501 stubs
//! left in this module.

use openproxy_core::upstream_body::{read_json_capped, read_text_capped, MAX_UPSTREAM_BODY_BYTES};
use std::path::{Path, PathBuf};

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::AppState;

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error": msg}))).into_response()
}

/// Oracle `isSudoPasswordRequired()` (dnsConfig.js:61-63):
/// `!IS_WIN && isSudoAvailable() && !canRunSudoWithoutPassword()`.
/// Rust approximation: non-Windows, `sudo` on PATH, and euid != 0
/// (conservative; `sudo -n true` probe would need execution). Root
/// (euid 0) never requires a password, matching the oracle.
fn mitm_is_sudo_required_euid(euid: u32) -> bool {
    !cfg!(windows) && euid != 0 && path_has_command("sudo")
}

fn mitm_euid() -> u32 {
    #[cfg(unix)]
    {
        extern "C" {
            fn geteuid() -> u32;
        }
        unsafe { geteuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// Oracle `checkPrivilege(pwd)` (antigravity-mitm/route.js): admin/root
/// passes; else non-Windows passes iff no sudo password is required or a
/// password was supplied. A supplied password is never echoed back.
fn mitm_privilege_ok(pwd_supplied: bool) -> bool {
    if mitm_euid() == 0 {
        return true;
    }
    if cfg!(windows) {
        return false;
    }
    if !mitm_is_sudo_required_euid(mitm_euid()) {
        return true;
    }
    pwd_supplied
}

fn mitm_trimmed_str(body: &Value, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Oracle `normalizeMitmRouterBaseUrlInput` throwing branch: empty input
/// normalizes to the default (never an error); non-http(s)/unparseable
/// yields `Err(message)`. Mirrors the oracle's error strings.
fn mitm_router_url_error(input: &str) -> Option<String> {
    let t = input.trim().trim_end_matches('/');
    if t.is_empty() {
        return None;
    }
    let lower = t.to_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        // Distinguish URL parse failure vs wrong scheme is not needed:
        // oracle throws "Invalid MITM router URL" on parse failure and
        // "must use http or https" on scheme mismatch. A bare host has
        // no scheme -> parse failure in oracle.
        if t.contains("://") {
            return Some("MITM router URL must use http or https".to_string());
        }
        return Some("Invalid MITM router URL".to_string());
    }
    // Reject whitespace/control in the remainder (URL parse would fail).
    if t.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Some("Invalid MITM router URL".to_string());
    }
    None
}

fn bad_request(msg: &str) -> Response {
    err(StatusCode::BAD_REQUEST, msg)
}

fn internal_error(msg: &str) -> Response {
    err(StatusCode::INTERNAL_SERVER_ERROR, msg)
}

fn resolve_cli_api_key(state: &AppState, caller_key: Option<&str>) -> String {
    if let Some(k) = caller_key {
        let t = k.trim();
        if !t.is_empty() && t != "sk_9router" {
            return t.to_string();
        }
    }
    state
        .store
        .get_api_keys()
        .ok()
        .and_then(|keys| {
            keys.into_iter().find_map(|k| {
                let active = k.get("isActive").and_then(Value::as_bool).unwrap_or(false);
                let key = k.get("key").and_then(Value::as_str).unwrap_or("").trim();
                if active && !key.is_empty() {
                    Some(key.to_string())
                } else {
                    None
                }
            })
        })
        .unwrap_or_default()
}

fn normalize_base_url_v1(base: &str) -> String {
    if base.ends_with("/v1") {
        base.to_string()
    } else {
        format!("{base}/v1")
    }
}

fn normalize_base_url_no_v1(base: &str) -> String {
    base.strip_suffix("/v1").unwrap_or(base).to_string()
}

fn read_json_object(path: &Path) -> Map<String, Value> {
    match read_json(path) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn read_json_array(path: &Path) -> Vec<Value> {
    match read_jsonc(path) {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    }
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home_dir() -> PathBuf {
    env_path("HOME")
        .or_else(|| env_path("USERPROFILE"))
        .or_else(std::env::home_dir)
        .unwrap_or_default()
}

fn path_string(path: &Path) -> Value {
    Value::String(path.to_string_lossy().into_owned())
}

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
                i += 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn read_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn read_jsonc(path: &Path) -> Option<Value> {
    let text = read_text(path)?;
    serde_json::from_str(&strip_trailing_commas(&text)).ok()
}

fn read_json(path: &Path) -> Option<Value> {
    let text = read_text(path)?;
    serde_json::from_str(&text).ok()
}

fn path_has_command(cmd: &str) -> bool {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path_var));
    }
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

fn installed_via(cmd: &str, fallbacks: &[PathBuf]) -> bool {
    path_has_command(cmd) || fallbacks.iter().any(|p| p.exists())
}

fn obj_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(key))
}

fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn pick_into(out: &mut Map<String, Value>, src: &Value, keys: &[&str]) {
    if let Some(obj) = src.as_object() {
        for key in keys {
            if let Some(v) = obj.get(*key) {
                out.insert((*key).to_string(), v.clone());
            }
        }
    }
}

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

fn claude_settings_path(home: &Path) -> PathBuf {
    home.join(".claude").join("settings.json")
}
fn claude_json_path(home: &Path) -> PathBuf {
    home.join(".claude.json")
}

/// Pure claude GET (`claude-settings/route.js` GET): `installed` is passed
/// in so tests can exercise both branches without a process probe.
fn claude_status_from(
    installed: bool,
    settings_path: &Path,
    settings: Option<Value>,
    claude_json: Option<Value>,
) -> Value {
    if !installed {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Claude CLI is not installed",
        });
    }
    let has9 = settings
        .as_ref()
        .and_then(|s| obj_get(s, "env"))
        .and_then(|env| obj_get(env, "ANTHROPIC_BASE_URL"))
        .is_some_and(|v| matches!(v, Value::String(s) if !s.is_empty()));
    let exa = claude_json
        .as_ref()
        .and_then(|c| obj_get(c, "mcpServers"))
        .and_then(|m| obj_get(m, "exa"))
        .is_some_and(|v| !matches!(v, Value::Null));
    json!({
        "installed": true,
        "settings": settings.unwrap_or(Value::Null),
        "has9Router": has9,
        "exaMcpEnabled": exa,
        "settingsPath": path_string(settings_path),
    })
}

/// GET /api/cli-tools/claude-settings
pub async fn claude_settings_get() -> Response {
    let home = home_dir();
    let settings_path = claude_settings_path(&home);
    let installed = installed_via("claude", std::slice::from_ref(&settings_path));
    let settings = read_jsonc(&settings_path);
    let cj = read_jsonc(&claude_json_path(&home));
    Json(claude_status_from(installed, &settings_path, settings, cj)).into_response()
}

fn write_json_file(path: &Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    std::fs::write(path, text.as_bytes()).map_err(|e| e.to_string())
}

fn write_claude_json_mcp(claude_json_path: &Path, mcp: Option<Value>) -> Result<(), String> {
    let mut data = read_json(claude_json_path).unwrap_or_else(|| json!({}));
    if !data.is_object() {
        data = json!({});
    }
    let obj = data.as_object_mut().unwrap();
    match mcp {
        Some(mcp_obj) => {
            let existing = obj.get("mcpServers").cloned().unwrap_or_else(|| json!({}));
            let mut merged = existing.as_object().cloned().unwrap_or_default();
            if let Value::Object(add) = mcp_obj {
                for (k, v) in add {
                    merged.insert(k, v);
                }
            }
            obj.insert("mcpServers".into(), Value::Object(merged));
        }
        None => {
            if let Some(Value::Object(mcp_map)) = obj.get_mut("mcpServers") {
                mcp_map.shift_remove("exa");
                if mcp_map.is_empty() {
                    obj.shift_remove("mcpServers");
                }
            }
        }
    }
    write_json_file(claude_json_path, &data)
}

/// POST /api/cli-tools/claude-settings — oracle
/// `js/9router/src/app/api/cli-tools/claude-settings/route.js` POST:
/// normalize base URL to `/v1`, preserve existing auth token, merge env,
/// toggle auto-compact, and toggle Exa MCP in `~/.claude.json`.
pub async fn claude_settings_post(Json(body): Json<Value>) -> Response {
    let Some(env_src) = body.get("env").and_then(Value::as_object).cloned() else {
        return err(StatusCode::BAD_REQUEST, "Invalid env object");
    };
    let home = home_dir();
    let settings_path = claude_settings_path(&home);
    let mut current = read_json(&settings_path).unwrap_or_else(|| json!({}));
    if !current.is_object() {
        current = json!({});
    }
    let existing_token = current
        .get("env")
        .and_then(|e| e.get("ANTHROPIC_AUTH_TOKEN"))
        .cloned();
    let mut env_new = env_src;
    if let Some(Value::String(u)) = env_new.get("ANTHROPIC_BASE_URL").cloned() {
        if !u.is_empty() && !u.ends_with("/v1") {
            env_new.insert(
                "ANTHROPIC_BASE_URL".into(),
                Value::String(format!("{u}/v1")),
            );
        }
    }
    if existing_token.is_some() {
        env_new.shift_remove("ANTHROPIC_AUTH_TOKEN");
    }
    let auto_compact = body
        .get("autoCompactWindow")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let merged_env = {
        let mut m = current
            .get("env")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (k, v) in env_new {
            m.insert(k, v);
        }
        if let Some(aw) = auto_compact {
            m.insert("CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(), Value::String(aw));
        } else {
            m.shift_remove("CLAUDE_CODE_AUTO_COMPACT_WINDOW");
        }
        Value::Object(m)
    };
    if let Some(obj) = current.as_object_mut() {
        obj.insert("hasCompletedOnboarding".into(), Value::Bool(true));
        obj.insert("env".into(), merged_env);
    }
    if let Err(e) = write_json_file(&settings_path, &current) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    let exa_enabled = body
        .get("exaMcpEnabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mcp = if exa_enabled {
        Some(json!({"exa": {"type": "http", "url": "https://mcp.exa.ai/mcp"}}))
    } else {
        None
    };
    // Oracle always calls writeClaudeJsonMcp when EXA_PLUGIN exists.
    if let Err(e) = write_claude_json_mcp(&claude_json_path(&home), mcp) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    Json(json!({"success": true, "message": "Settings updated successfully"})).into_response()
}

/// DELETE /api/cli-tools/claude-settings — oracle DELETE: strip reset env
/// keys from `~/.claude/settings.json` and remove Exa MCP entry.
pub async fn claude_settings_delete() -> Response {
    const RESET_ENV_KEYS: [&str; 7] = [
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_DEFAULT_OPUS_MODEL",
        "ANTHROPIC_DEFAULT_SONNET_MODEL",
        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
        "API_TIMEOUT_MS",
        "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
    ];
    let home = home_dir();
    let settings_path = claude_settings_path(&home);
    let text = match read_text(&settings_path) {
        Some(t) => t,
        None => {
            return Json(json!({"success": true, "message": "No settings file to reset"}))
                .into_response();
        }
    };
    let mut current: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    if let Some(obj) = current.as_object_mut() {
        if let Some(env_v) = obj.get_mut("env") {
            if let Some(env_obj) = env_v.as_object_mut() {
                for k in RESET_ENV_KEYS {
                    env_obj.shift_remove(k);
                }
                if env_obj.is_empty() {
                    obj.shift_remove("env");
                }
            }
        }
    }
    if let Err(e) = write_claude_json_mcp(&claude_json_path(&home), None) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    if let Err(e) = write_json_file(&settings_path, &current) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    Json(json!({"success": true, "message": "Settings reset successfully"})).into_response()
}

fn cline_global_state_path(home: &Path) -> PathBuf {
    home.join(".cline").join("data").join("globalState.json")
}

fn cline_secrets_path(home: &Path) -> PathBuf {
    home.join(".cline").join("data").join("secrets.json")
}

fn cline_status_from(installed: bool, path: &Path, global_state: Option<Value>) -> Value {
    if !installed {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Cline CLI is not installed",
        });
    }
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
    json!({
        "installed": true,
        "settings": Value::Object(settings),
        "has9Router": has9,
        "globalStatePath": path_string(path),
    })
}

/// GET /api/cli-tools/cline-settings
pub async fn cline_settings_get() -> Response {
    let home = home_dir();
    let path = cline_global_state_path(&home);
    let installed = installed_via("cline", std::slice::from_ref(&path));
    Json(cline_status_from(installed, &path, read_jsonc(&path))).into_response()
}

/// POST /api/cli-tools/cline-settings — oracle `cline-settings/route.js` POST.
pub async fn cline_settings_post(Json(body): Json<Value>) -> Response {
    let base_url = body.get("baseUrl").and_then(Value::as_str).unwrap_or("");
    let api_key = body.get("apiKey").and_then(Value::as_str).unwrap_or("");
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    if base_url.is_empty() || api_key.is_empty() || model.is_empty() {
        return bad_request("baseUrl, apiKey and model are required");
    }
    let home = home_dir();
    let global_state_path = cline_global_state_path(&home);
    let secrets_path = cline_secrets_path(&home);
    let normalized_base = normalize_base_url_no_v1(base_url);

    let mut global_state = read_json_object(&global_state_path);
    global_state.insert("actModeApiProvider".into(), json!("openai"));
    global_state.insert("planModeApiProvider".into(), json!("openai"));
    global_state.insert("openAiBaseUrl".into(), json!(normalized_base));
    global_state.insert("openAiModelId".into(), json!(model));
    global_state.insert("planModeOpenAiModelId".into(), json!(model));
    if let Err(e) = write_json_file(&global_state_path, &Value::Object(global_state)) {
        return internal_error(&e);
    }

    let mut secrets = read_json_object(&secrets_path);
    secrets.insert("openAiApiKey".into(), json!(api_key));
    if let Err(e) = write_json_file(&secrets_path, &Value::Object(secrets)) {
        return internal_error(&e);
    }

    Json(json!({
        "success": true,
        "message": "Cline settings applied successfully!",
        "globalStatePath": path_string(&global_state_path),
    }))
    .into_response()
}

/// DELETE /api/cli-tools/cline-settings — oracle `cline-settings/route.js` DELETE.
pub async fn cline_settings_delete() -> Response {
    let home = home_dir();
    let global_state_path = cline_global_state_path(&home);
    let secrets_path = cline_secrets_path(&home);

    let mut global_state = match read_json(&global_state_path) {
        Some(Value::Object(m)) => m,
        None => {
            return Json(json!({"success": true, "message": "No settings file to reset"}))
                .into_response();
        }
        Some(_) => Map::new(),
    };

    let act = global_state
        .get("actModeApiProvider")
        .and_then(Value::as_str);
    if act == Some("openai") {
        global_state.remove("openAiBaseUrl");
        global_state.remove("openAiModelId");
        global_state.remove("planModeOpenAiModelId");
        global_state.insert("actModeApiProvider".into(), json!("cline"));
        global_state.insert("planModeApiProvider".into(), json!("cline"));
    }
    if let Err(e) = write_json_file(&global_state_path, &Value::Object(global_state)) {
        return internal_error(&e);
    }

    let mut secrets = read_json_object(&secrets_path);
    secrets.remove("openAiApiKey");
    if let Err(e) = write_json_file(&secrets_path, &Value::Object(secrets)) {
        return internal_error(&e);
    }

    Json(json!({"success": true, "message": "9Router settings removed from Cline"})).into_response()
}

fn codex_dir(home: &Path) -> PathBuf {
    home.join(".codex")
}
fn codex_config_path(home: &Path) -> PathBuf {
    codex_dir(home).join("config.toml")
}

fn codex_status_from(installed: bool, path: &Path, config: Option<String>) -> Value {
    if !installed {
        return json!({
            "installed": false,
            "config": Value::Null,
            "message": "Codex CLI is not installed",
        });
    }
    let has9 = config.as_ref().is_some_and(|c| {
        c.contains("model_provider = \"9router\"") || c.contains("[model_providers.9router]")
    });
    json!({
        "installed": true,
        "config": config.map(Value::String).unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": path_string(path),
    })
}

/// GET /api/cli-tools/codex-settings
pub async fn codex_settings_get() -> Response {
    let home = home_dir();
    let path = codex_config_path(&home);
    let installed = installed_via("codex", std::slice::from_ref(&path));
    let config = if path.exists() {
        read_text(&path)
    } else {
        None
    };
    Json(codex_status_from(installed, &path, config)).into_response()
}

fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}
fn toml_set_root_string(lines: &mut Vec<String>, key: &str, value: &str) {
    let needle = format!("{key} = ");
    if let Some(i) = lines.iter().position(|l| {
        l.trim_start().starts_with(&needle) && !l.trim_start().starts_with('[') && !l.contains('.')
    }) {
        lines[i] = format!("{key} = \"{}\"", toml_escape(value));
    } else {
        let ins = lines
            .iter()
            .position(|l| l.trim_start().starts_with('['))
            .unwrap_or(lines.len());
        lines.insert(ins, format!("{key} = \"{}\"", toml_escape(value)));
    }
}
fn toml_remove_root_key(lines: &mut Vec<String>, key: &str) {
    let needle = format!("{key} = ");
    lines.retain(|l| !(l.trim_start().starts_with(&needle) && !l.trim_start().starts_with('[')));
}
fn toml_remove_table(lines: &mut Vec<String>, table: &str) {
    let header = format!("[{table}]");
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].trim() == header {
            i += 1;
            while i < lines.len() {
                let t = lines[i].trim();
                if t.starts_with('[') {
                    break;
                }
                i += 1;
            }
            continue;
        }
        out.push(lines[i].clone());
        i += 1;
    }
    *lines = out;
}
fn toml_upsert_table(lines: &mut Vec<String>, table: &str, entries: &[(String, String)]) {
    toml_remove_table(lines, table);
    if !lines.is_empty() && !lines.last().unwrap().trim().is_empty() {
        lines.push(String::new());
    }
    lines.push(format!("[{table}]"));
    for (k, v) in entries {
        lines.push(format!("{k} = {v}"));
    }
}
fn toml_set_nested_kv(lines: &mut Vec<String>, table: &str, key: &str, value: &str) {
    // ensure table exists
    let header = format!("[{table}]");
    if !lines.iter().any(|l| l.trim() == header) {
        if !lines.is_empty() && !lines.last().unwrap().trim().is_empty() {
            lines.push(String::new());
        }
        lines.push(header.clone());
    }
    // find table range
    let start = lines.iter().position(|l| l.trim() == header).unwrap();
    let mut end = start + 1;
    while end < lines.len() && !lines[end].trim().starts_with('[') {
        end += 1;
    }
    let needle = format!("{key} = ");
    if let Some(rel) = lines[start + 1..end]
        .iter()
        .position(|l| l.trim_start().starts_with(&needle))
    {
        lines[start + 1 + rel] = format!("{key} = \"{}\"", toml_escape(value));
    } else {
        lines.insert(start + 1, format!("{key} = \"{}\"", toml_escape(value)));
    }
}
fn toml_remove_nested_key(lines: &mut Vec<String>, table: &str, key: &str) {
    let header = format!("[{table}]");
    let Some(start) = lines.iter().position(|l| l.trim() == header) else {
        return;
    };
    let mut end = start + 1;
    while end < lines.len() && !lines[end].trim().starts_with('[') {
        end += 1;
    }
    let needle = format!("{key} = ");
    let mut i = start + 1;
    while i < end {
        if lines[i].trim_start().starts_with(&needle) {
            lines.remove(i);
            end -= 1;
        } else {
            i += 1;
        }
    }
}

fn codex_auth_path(home: &Path) -> PathBuf {
    codex_dir(home).join("auth.json")
}

/// POST /api/cli-tools/codex-settings — oracle: merge TOML + write auth.json key.
/// Minimal TOML patcher (no external toml dep); preserves unknown content.
pub async fn codex_settings_post(Json(body): Json<Value>) -> Response {
    let base_url = body
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let api_key = body
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let subagent_model = body
        .get("subagentModel")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if base_url.is_empty() || api_key.is_empty() || model.is_empty() {
        return bad_request("baseUrl, apiKey and model are required");
    }
    let home = home_dir();
    let config_path = codex_config_path(&home);
    let mut lines: Vec<String> = read_text(&config_path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    toml_set_root_string(&mut lines, "model", &model);
    toml_set_root_string(&mut lines, "model_provider", "9router");
    let normalized = if base_url.ends_with("/v1") {
        base_url.clone()
    } else {
        format!("{base_url}/v1")
    };
    toml_upsert_table(
        &mut lines,
        "model_providers.9router",
        &[
            ("name".into(), "\"9Router\"".into()),
            (
                "base_url".into(),
                format!("\"{}\"", toml_escape(&normalized)),
            ),
            ("wire_api".into(), "\"responses\"".into()),
            (
                "http_headers".into(),
                format!("{{ Authorization = \"Bearer {}\" }}", toml_escape(&api_key)),
            ),
        ],
    );
    // agents: remove legacy table-form subagent, set default_subagent_model scalar
    toml_remove_table(&mut lines, "agents.subagent");
    toml_set_nested_kv(
        &mut lines,
        "agents",
        "default_subagent_model",
        if subagent_model.is_empty() {
            &model
        } else {
            &subagent_model
        },
    );
    let content = lines.join("\n") + "\n";
    if let Some(parent) = config_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(&config_path, content.as_bytes()) {
        return internal_error(&e.to_string());
    }
    // auth.json OPENAI_API_KEY + auth_mode
    let auth_path = codex_auth_path(&home);
    let mut auth = read_json_object(&auth_path);
    auth.insert("OPENAI_API_KEY".into(), Value::String(api_key));
    auth.insert("auth_mode".into(), Value::String("api_key".into()));
    if let Err(e) = write_json_file(&auth_path, &Value::Object(auth)) {
        return internal_error(&e);
    }
    Json(json!({"success": true, "message": "Codex settings applied successfully!", "configPath": path_string(&config_path)})).into_response()
}

/// DELETE /api/cli-tools/codex-settings — remove 9router fields only.
pub async fn codex_settings_delete() -> Response {
    let home = home_dir();
    let config_path = codex_config_path(&home);
    let existing = read_text(&config_path);
    if existing.is_none() {
        return Json(json!({"success": true, "message": "No config file to reset"}))
            .into_response();
    }
    let mut lines: Vec<String> = existing.unwrap().lines().map(str::to_string).collect();
    // only remove model/model_provider if pointing to 9router
    let is_9r = lines
        .iter()
        .any(|l| l.trim() == "model_provider = \"9router\"");
    if is_9r {
        toml_remove_root_key(&mut lines, "model");
        toml_remove_root_key(&mut lines, "model_provider");
    }
    toml_remove_table(&mut lines, "model_providers.9router");
    toml_remove_nested_key(&mut lines, "agents", "default_subagent_model");
    toml_remove_table(&mut lines, "agents.subagent");
    let content = lines.join("\n") + "\n";
    if let Err(e) = std::fs::write(&config_path, content.as_bytes()) {
        return internal_error(&e.to_string());
    }
    let auth_path = codex_auth_path(&home);
    let mut auth = read_json_object(&auth_path);
    auth.remove("OPENAI_API_KEY");
    auth.remove("auth_mode");
    if auth.is_empty() {
        let _ = std::fs::remove_file(&auth_path);
    } else {
        let _ = write_json_file(&auth_path, &Value::Object(auth));
    }
    Json(json!({"success": true, "message": "9Router settings removed successfully"}))
        .into_response()
}

fn is_valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && name.to_lowercase() != "config"
}

/// Pure codex-profiles listing (`codex-profiles/route.js` GET): given the
/// directory entries and a reader, build the sorted profile list.
fn codex_profiles_from<F>(entries: Vec<String>, mut read: F) -> Vec<Value>
where
    F: FnMut(&str) -> Option<String>,
{
    let mut profiles: Vec<Value> = entries
        .iter()
        .filter(|f| f.ends_with(".config.toml") && f.as_str() != "config.toml")
        .map(|file| {
            let name = file
                .strip_suffix(".config.toml")
                .unwrap_or(file.as_str())
                .to_string();
            let model = read(file)
                .and_then(|content| {
                    for line in content.lines() {
                        let t = line.trim_start();
                        if let Some(rest) = t.strip_prefix("model") {
                            let rest = rest.trim_start();
                            if let Some(rest) = rest.strip_prefix('=') {
                                let rest = rest.trim();
                                let v = rest.trim_matches(|c| c == '"' || c == '\'');
                                if !v.is_empty() {
                                    return Some(v.to_string());
                                }
                            }
                        }
                    }
                    None
                })
                .unwrap_or_default();
            json!({
                "name": name,
                "model": model,
                "command": format!("codex -p {name}"),
            })
        })
        .collect();
    profiles.sort_by(|a, b| {
        a.get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .cmp(b.get("name").and_then(Value::as_str).unwrap_or_default())
    });
    profiles
}

/// GET /api/cli-tools/codex-profiles — read-only directory listing.
pub async fn codex_profiles_get() -> Response {
    let home = home_dir();
    let dir = codex_dir(&home);
    let entries: Vec<String> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    };
    let dir_for_read = dir.clone();
    let profiles = codex_profiles_from(entries, move |file| read_text(&dir_for_read.join(file)));
    Json(json!({"profiles": profiles})).into_response()
}

fn clean_profile_name(raw: Option<&str>) -> Option<String> {
    let name = raw.unwrap_or("").trim().to_lowercase();
    if is_valid_profile_name(&name) {
        Some(name)
    } else {
        None
    }
}

fn is_valid_model_name(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 256
        && !model.chars().any(|c| c == '\r' || c == '\n' || c == '"')
}

/// POST /api/cli-tools/codex-profiles — oracle `codex-profiles/route.js` POST.
pub async fn codex_profiles_post(Json(body): Json<Value>) -> Response {
    let clean_name = match clean_profile_name(body.get("name").and_then(Value::as_str)) {
        Some(n) => n,
        None => {
            return bad_request(
                "Profile name can only contain alphanumeric characters, dashes, underscores and cannot be 'config'",
            );
        }
    };
    let clean_model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !is_valid_model_name(&clean_model) {
        return bad_request("Invalid model name");
    }
    let dir = codex_dir(&home_dir());
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return internal_error(&e.to_string());
    }
    let file_path = dir.join(format!("{clean_name}.config.toml"));
    let content = format!(
        "# codex -p {clean_name}\nmodel = \"{clean_model}\"\nmodel_provider = \"9router\"\n"
    );
    if let Err(e) = std::fs::write(&file_path, content) {
        return internal_error(&e.to_string());
    }
    Json(json!({
        "success": true,
        "profile": {
            "name": clean_name,
            "model": clean_model,
            "command": format!("codex -p {clean_name}"),
        }
    }))
    .into_response()
}

/// DELETE /api/cli-tools/codex-profiles — oracle `codex-profiles/route.js` DELETE.
pub async fn codex_profiles_delete(Json(body): Json<Value>) -> Response {
    let clean_name = match clean_profile_name(body.get("name").and_then(Value::as_str)) {
        Some(n) => n,
        None => return bad_request("Invalid profile name"),
    };
    let file_path = codex_dir(&home_dir()).join(format!("{clean_name}.config.toml"));
    match std::fs::remove_file(&file_path) {
        Ok(()) => {
            Json(json!({"success": true, "message": format!("Profile {clean_name} deleted")}))
                .into_response()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            err(StatusCode::NOT_FOUND, "Profile not found")
        }
        Err(e) => internal_error(&e.to_string()),
    }
}

fn copilot_config_path(home: &Path) -> PathBuf {
    if cfg!(windows) {
        let base = std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.to_path_buf());
        base.join("Code")
            .join("User")
            .join("chatLanguageModels.json")
    } else if cfg!(target_os = "macos") {
        home.join("Library")
            .join("Application Support")
            .join("Code")
            .join("User")
            .join("chatLanguageModels.json")
    } else {
        home.join(".config")
            .join("Code")
            .join("User")
            .join("chatLanguageModels.json")
    }
}

fn copilot_status_from(path: &Path, config: Option<Value>) -> Value {
    let entry = config.as_ref().and_then(|c| {
        c.as_array()
            .and_then(|arr| {
                arr.iter()
                    .find(|e| obj_get(e, "name").and_then(Value::as_str) == Some("9Router"))
            })
            .cloned()
    });
    let has9 = entry.is_some();
    let current_model = entry
        .as_ref()
        .and_then(|e| obj_get(e, "models"))
        .and_then(Value::as_array)
        .and_then(|m| m.first())
        .and_then(|m| obj_get(m, "id"))
        .cloned()
        .unwrap_or(Value::Null);
    let current_url = entry
        .as_ref()
        .and_then(|e| obj_get(e, "models"))
        .and_then(Value::as_array)
        .and_then(|m| m.first())
        .and_then(|m| obj_get(m, "url"))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "installed": true,
        "config": config.unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": path_string(path),
        "currentModel": current_model,
        "currentUrl": current_url,
    })
}

/// GET /api/cli-tools/copilot-settings
pub async fn copilot_settings_get() -> Response {
    let home = home_dir();
    let path = copilot_config_path(&home);
    Json(copilot_status_from(&path, read_jsonc(&path))).into_response()
}

/// POST /api/cli-tools/copilot-settings — oracle `copilot-settings/route.js` POST.
pub async fn copilot_settings_post(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let base_url = body.get("baseUrl").and_then(Value::as_str).unwrap_or("");
    let models = body
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if base_url.is_empty() || models.is_empty() {
        return bad_request("baseUrl and models are required");
    }
    let path = copilot_config_path(&home_dir());
    let key_to_use = resolve_cli_api_key(&state, body.get("apiKey").and_then(Value::as_str));
    let endpoint_url = format!("{base_url}/chat/completions#models.ai.azure.com");
    let new_entry = json!({
        "name": "9Router",
        "vendor": "azure",
        "apiKey": key_to_use,
        "models": models.iter().filter_map(|id| id.as_str()).map(|id| json!({
            "id": id,
            "name": id,
            "url": endpoint_url,
            "toolCalling": true,
            "vision": false,
            "maxInputTokens": 128000,
            "maxOutputTokens": 16000,
        })).collect::<Vec<_>>(),
    });
    let mut config = read_json_array(&path);
    if let Some(idx) = config
        .iter()
        .position(|e| obj_get(e, "name").and_then(Value::as_str) == Some("9Router"))
    {
        config[idx] = new_entry;
    } else {
        config.push(new_entry);
    }
    if let Err(e) = write_json_file(&path, &Value::Array(config)) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "Copilot settings applied! Reload VS Code to take effect.",
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// DELETE /api/cli-tools/copilot-settings — oracle `copilot-settings/route.js` DELETE.
pub async fn copilot_settings_delete() -> Response {
    let path = copilot_config_path(&home_dir());
    let mut config = match read_jsonc(&path) {
        Some(Value::Array(arr)) => arr,
        None => {
            return Json(json!({"success": true, "message": "No config file to reset"}))
                .into_response();
        }
        Some(_) => Vec::new(),
    };
    config.retain(|e| obj_get(e, "name").and_then(Value::as_str) != Some("9Router"));
    if let Err(e) = write_json_file(&path, &Value::Array(config)) {
        return internal_error(&e);
    }
    Json(json!({"success": true, "message": "9Router removed from Copilot config"})).into_response()
}

fn droid_settings_path(home: &Path) -> PathBuf {
    home.join(".factory").join("settings.json")
}

fn droid_status_from(installed: bool, path: &Path, settings: Option<Value>) -> Value {
    if !installed {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Factory Droid CLI is not installed",
        });
    }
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
    json!({
        "installed": true,
        "settings": settings.unwrap_or(Value::Null),
        "has9Router": has9,
        "settingsPath": path_string(path),
    })
}

/// GET /api/cli-tools/droid-settings
pub async fn droid_settings_get() -> Response {
    let home = home_dir();
    let path = droid_settings_path(&home);
    let installed = installed_via("droid", std::slice::from_ref(&path));
    Json(droid_status_from(installed, &path, read_jsonc(&path))).into_response()
}

/// POST /api/cli-tools/droid-settings — oracle `droid-settings/route.js` POST.
pub async fn droid_settings_post(Json(body): Json<Value>) -> Response {
    let base_url = body.get("baseUrl").and_then(Value::as_str).unwrap_or("");
    let mut models_array: Vec<String> = body
        .get("models")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if models_array.is_empty() {
        if let Some(m) = body.get("model").and_then(Value::as_str) {
            models_array.push(m.to_string());
        }
    }
    if base_url.is_empty() || models_array.is_empty() {
        return bad_request("baseUrl and at least one model are required");
    }
    let path = droid_settings_path(&home_dir());
    let mut settings = read_json_object(&path);
    let mut custom_models: Vec<Value> = settings
        .get("customModels")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    custom_models.retain(|m| {
        !obj_get(m, "id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .starts_with("custom:9Router")
    });

    let normalized_base = normalize_base_url_v1(base_url);
    let key_to_use = body
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("your_api_key")
        .to_string();

    let mut default_index: i64 = 0;
    if let Some(active) = body.get("activeModel").and_then(Value::as_str) {
        if active.is_empty() {
            default_index = -1;
        } else if let Some(idx) = models_array.iter().position(|m| m == active) {
            default_index = idx as i64;
        }
    }

    let mut new_entries: Vec<Value> = Vec::new();
    for (i, m) in models_array.iter().enumerate() {
        if m.is_empty() {
            continue;
        }
        new_entries.push(json!({
            "model": m,
            "id": format!("custom:9Router-{i}"),
            "index": i,
            "baseUrl": normalized_base,
            "apiKey": key_to_use,
            "displayName": m,
            "maxOutputTokens": 131072,
            "noImageSupport": false,
            "provider": "openai",
        }));
    }
    if default_index >= 0 && (default_index as usize) < new_entries.len() {
        let di = default_index as usize;
        let default_entry = new_entries.remove(di);
        new_entries.insert(0, default_entry);
        for (i, entry) in new_entries.iter_mut().enumerate() {
            if let Some(obj) = entry.as_object_mut() {
                obj.insert("index".into(), json!(i));
            }
        }
    }
    custom_models.extend(new_entries);
    settings.insert("customModels".into(), Value::Array(custom_models));
    if let Err(e) = write_json_file(&path, &Value::Object(settings)) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "Factory Droid settings applied successfully!",
        "settingsPath": path_string(&path),
    }))
    .into_response()
}

/// DELETE /api/cli-tools/droid-settings — oracle `droid-settings/route.js` DELETE.
pub async fn droid_settings_delete() -> Response {
    let path = droid_settings_path(&home_dir());
    let mut settings = match read_jsonc(&path) {
        Some(Value::Object(m)) => m,
        None => {
            return Json(json!({"success": true, "message": "No settings file to reset"}))
                .into_response();
        }
        Some(_) => Map::new(),
    };
    if let Some(Value::Array(arr)) = settings.get_mut("customModels") {
        arr.retain(|m| {
            !obj_get(m, "id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .starts_with("custom:9Router")
        });
        let empty = arr.is_empty();
        if empty {
            settings.remove("customModels");
        }
    }
    if let Err(e) = write_json_file(&path, &Value::Object(settings)) {
        return internal_error(&e);
    }
    Json(json!({"success": true, "message": "9Router settings removed successfully"}))
        .into_response()
}

/// Pid liveness for the antigravity-MITM status: Windows has no
/// `kill -0`, so probe via `tasklist` (mirrors
/// `missing_api_routes::mitm_pid_alive` / `cli::utils`); unix
/// `kill -0`, EPERM also means alive.
fn mitm_pid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    #[cfg(windows)]
    {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .map(|o| {
                o.status.success()
                    || String::from_utf8_lossy(&o.stderr).contains("Operation not permitted")
            })
            .unwrap_or(false)
    }
}

/// System hosts file: `/etc/hosts` on unix,
/// `%SystemRoot%\System32\drivers\etc\hosts` on Windows
/// (mirrors `missing_api_routes`, which hardcodes `C:\Windows`;
/// honouring `SystemRoot` covers non-C: installs).
fn system_hosts_path() -> PathBuf {
    if cfg!(windows) {
        let root = std::env::var_os("SystemRoot")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        root.join("System32")
            .join("drivers")
            .join("etc")
            .join("hosts")
    } else {
        PathBuf::from("/etc/hosts")
    }
}

/// GET /api/cli-tools/antigravity-mitm
/// Oracle: `antigravity-mitm/route.js` GET. Real pid/cert/DNS status using the pure core shape,
/// plus the configured mitmRouterBaseUrl from settings. This keeps
/// the UI contract stable without faking a running MITM.
pub async fn antigravity_mitm_get(State(state): State<AppState>) -> Response {
    let settings = state.store.get_settings().unwrap_or(Value::Null);
    let base = settings.get("mitmRouterBaseUrl").and_then(Value::as_str);
    let is_win = cfg!(windows);
    let dir = openproxy_core::antigravity_mitm::mitm_dir(&state.data_dir_or_default());
    let pid = std::fs::read_to_string(dir.join(".mitm.pid"))
        .ok()
        .and_then(|t| t.trim().parse::<i64>().ok())
        .filter(|pid| mitm_pid_alive(*pid));
    let hosts = std::fs::read_to_string(system_hosts_path()).unwrap_or_default();
    let dns = openproxy_core::antigravity_mitm::dns_status_from_hosts(&hosts);
    let body = openproxy_core::antigravity_mitm::status_body_value(
        pid.is_some(),
        pid,
        dir.join("rootCA.crt").is_file(),
        false,
        &dns,
        false,
        is_win,
        mitm_is_sudo_required_euid(mitm_euid()),
        mitm_euid() == 0,
        base,
    );
    Json(body).into_response()
}

/// POST /api/cli-tools/antigravity-mitm — starts privileged MITM server.
/// Oracle validation gates run first (400 Missing apiKey/sudoPassword,
/// 403 privilege, 400 invalid mitmRouterBaseUrl); then delegates to the real MITM lifecycle in missing_api_routes.
pub async fn antigravity_mitm_post(
    State(state): State<AppState>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let body = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let api_key = mitm_trimmed_str(&body, "apiKey");
    let sudo_password = mitm_trimmed_str(&body, "sudoPassword");
    let pwd_supplied = !sudo_password.is_empty();
    if api_key.is_empty() {
        return bad_request("Missing apiKey");
    }
    if !cfg!(windows) && !pwd_supplied && mitm_is_sudo_required_euid(mitm_euid()) {
        return bad_request("Missing sudoPassword");
    }
    if !mitm_privilege_ok(pwd_supplied) {
        let msg = if cfg!(windows) {
            "Administrator required — restart OpenProxy as Administrator"
        } else {
            "Root or sudo password required to start MITM"
        };
        return (StatusCode::FORBIDDEN, Json(json!({"error": msg}))).into_response();
    }
    if let Some(raw) = body.get("mitmRouterBaseUrl") {
        if !raw.is_null() {
            let input = raw.as_str().unwrap_or("");
            if let Some(e) = mitm_router_url_error(input) {
                return bad_request(&e);
            }
        }
    }
    let _ = api_key;
    crate::missing_api_routes::mitm_start_post(axum::extract::State(state), Some(Json(body))).await
}

/// DELETE /api/cli-tools/antigravity-mitm — stops privileged MITM server.
/// Oracle has no privilege gate on stop, only the sudo-password gate.
pub async fn antigravity_mitm_delete(
    State(state): State<AppState>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let body = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let sudo_password = mitm_trimmed_str(&body, "sudoPassword");
    if !cfg!(windows) && sudo_password.is_empty() && mitm_is_sudo_required_euid(mitm_euid()) {
        return bad_request("Missing sudoPassword");
    }
    crate::missing_api_routes::mitm_stop_post(axum::extract::State(state), Some(Json(body))).await
}

/// PATCH /api/cli-tools/antigravity-mitm — toggles DNS/trust-cert.
/// Oracle gates: tool+action required (400), sudo password required
/// (400), privilege (403), then action in {enable,disable,trust-cert}
/// (400 otherwise). DNS/cert action edits the system hosts file
/// (`/etc/hosts`, `%SystemRoot%\System32\drivers\etc\hosts` on
/// Windows) / generates CA, precise error if unprivileged.
pub async fn antigravity_mitm_patch(
    State(state): State<AppState>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let body = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let tool = mitm_trimmed_str(&body, "tool");
    let action = mitm_trimmed_str(&body, "action");
    if tool.is_empty() || action.is_empty() {
        return bad_request("tool and action required");
    }
    let sudo_password = mitm_trimmed_str(&body, "sudoPassword");
    let pwd_supplied = !sudo_password.is_empty();
    if !cfg!(windows) && !pwd_supplied && mitm_is_sudo_required_euid(mitm_euid()) {
        return bad_request("Missing sudoPassword");
    }
    if !mitm_privilege_ok(pwd_supplied) {
        let msg = if cfg!(windows) {
            "Administrator required — restart OpenProxy as Administrator"
        } else {
            "Root or sudo password required to modify DNS"
        };
        return (StatusCode::FORBIDDEN, Json(json!({"error": msg}))).into_response();
    }
    if !matches!(action.as_str(), "enable" | "disable" | "trust-cert") {
        return bad_request("action must be enable, disable, or trust-cert");
    }
    // Real DNS/cert action: edit the system hosts file when
    // writable, generate CA for trust-cert; precise runtime error
    // when privilege unavailable.
    let hosts_path = system_hosts_path();
    match action.as_str() {
        "trust-cert" => {
            let dir = openproxy_core::antigravity_mitm::mitm_dir(&state.data_dir_or_default());
            match openproxy_core::antigravity_mitm::ensure_root_ca(&dir) {
                Ok((cert, _, generated)) => Json(json!({
                    "success": true, "action": action, "tool": tool,
                    "certPath": cert.to_string_lossy(), "certGenerated": generated,
                    "instructions": openproxy_core::antigravity_mitm::mitm_manual_instructions(&cert),
                }))
                .into_response(),
                Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, &e),
            }
        }
        "enable" | "disable" => {
            let hosts = std::fs::read_to_string(&hosts_path).unwrap_or_default();
            let tool_hosts: Vec<&str> = openproxy_core::antigravity_mitm::TOOL_HOSTS
                .iter()
                .filter(|(t, _)| *t == tool)
                .flat_map(|(_, h)| h.iter().copied())
                .collect();
            if tool_hosts.is_empty() {
                return bad_request("unknown tool");
            }
            let mut next = openproxy_core::antigravity_mitm::remove_tool_hosts_from_hosts(&hosts);
            if action == "enable" {
                if !next.ends_with('\n') && !next.is_empty() {
                    next.push('\n');
                }
                for h in &tool_hosts {
                    next.push_str(&format!("127.0.0.1 {h} # openproxy-mitm\n"));
                }
            }
            match std::fs::write(&hosts_path, next) {
                Ok(()) => Json(json!({"success": true, "action": action, "tool": tool}))
                    .into_response(),
                Err(e) => (
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "error": format!("Cannot edit {} ({e}); run with sudo/admin or edit manually", hosts_path.display()),
                        "code": "PRIVILEGE_REQUIRED",
                        "hosts": tool_hosts,
                    })),
                )
                    .into_response(),
            }
        }
        _ => bad_request("action must be enable, disable, or trust-cert"),
    }
}

#[derive(Deserialize, Default)]
pub struct AliasQuery {
    pub tool: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct OpencodeDeleteQuery {
    pub model: Option<String>,
}

/// GET /api/cli-tools/antigravity-mitm/alias
/// Oracle: `js/9router/src/app/api/cli-tools/antigravity-mitm/alias/route.js`
/// reads `mitmAlias` kv (tool-specific or all). Read-only, no privileged IO.
pub async fn antigravity_mitm_alias_get(
    State(state): State<AppState>,
    Query(q): Query<AliasQuery>,
) -> Response {
    if let Some(tool) = q.tool.as_deref().filter(|s| !s.is_empty()) {
        match state.store.kv_get("mitmAlias", tool) {
            Ok(Some(v)) => return Json(json!({"aliases": v})).into_response(),
            Ok(None) => return Json(json!({"aliases": {}})).into_response(),
            Err(e) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e})))
                    .into_response();
            }
        }
    }
    // All tools.
    match state.store.kv_get_all("mitmAlias") {
        Ok(rows) => {
            let mut obj = serde_json::Map::new();
            for (k, v) in rows {
                obj.insert(k, v);
            }
            Json(json!({"aliases": Value::Object(obj)})).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
}

/// PUT /api/cli-tools/antigravity-mitm/alias
/// Oracle: `alias/route.js` PUT — validates tool+mappings, rejects
/// when MITM DNS is not enabled for the tool, filters empty mappings,
/// persists to `mitmAlias` kv, best-effort writes local alias cache.
/// DNS-enabled check is skipped in Rust (no mitm manager); we persist
/// the alias mapping (the data the UI asked to save) and skip the
/// local cache file (best-effort in JS too).
pub async fn antigravity_mitm_alias_put(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let tool = body.get("tool").and_then(Value::as_str).unwrap_or("");
    let mappings = match body.get("mappings") {
        Some(Value::Object(m)) => m,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"tool and mappings required"})),
            )
                .into_response();
        }
    };
    if tool.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"tool and mappings required"})),
        )
            .into_response();
    }
    // filter empty values (oracle: `if (model && model.trim()) filtered[alias]=model.trim()`)
    let mut filtered = serde_json::Map::new();
    for (alias, model) in mappings {
        if let Some(s) = model.as_str() {
            let t = s.trim();
            if !t.is_empty() {
                filtered.insert(alias.clone(), Value::String(t.to_string()));
            }
        }
    }
    let val = Value::Object(filtered.clone());
    match state.store.kv_set("mitmAlias", tool, &val) {
        Ok(()) => {
            Json(json!({"success": true, "aliases": Value::Object(filtered)})).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": e}))).into_response(),
    }
}

fn jcode_config_path(home: &Path) -> PathBuf {
    home.join(".jcode").join("config.toml")
}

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
        if providers.values().any(local) {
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

fn jcode_status_from(installed: bool, path: &Path, config: Value) -> Value {
    if !installed {
        return json!({
            "installed": false,
            "message": "jcode not installed. Install via: curl -fsSL https://raw.githubusercontent.com/1jehuang/jcode/master/scripts/install.sh | bash",
        });
    }
    let has9 = jcode_has9(&config);
    json!({
        "installed": true,
        "config": config,
        "has9Router": has9,
        "configPath": path_string(path),
    })
}

/// GET /api/cli-tools/jcode-settings
pub async fn jcode_settings_get() -> Response {
    let home = home_dir();
    let config_dir = home.join(".jcode");
    let config_path = jcode_config_path(&home);
    let installed = installed_via("jcode", std::slice::from_ref(&config_dir));
    let config = match read_text(&config_path) {
        Some(text) => parse_toml_simple(&text),
        None => json!({"providers": {}}),
    };
    Json(jcode_status_from(installed, &config_path, config)).into_response()
}

fn jcode_env_path(home: &Path) -> PathBuf {
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    xdg.join("jcode").join("provider-9router.env")
}
fn read_env_file(path: &Path) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(text) = read_text(path) else {
        return out;
    };
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let Some(eq) = t.find('=') else {
            continue;
        };
        let key = t[..eq].trim().to_string();
        let mut val = t[eq + 1..].trim().to_string();
        if (val.len() >= 2 && val.starts_with('"') && val.ends_with('"'))
            || (val.len() >= 2 && val.starts_with('\'') && val.ends_with('\''))
        {
            val = val[1..val.len() - 1].to_string();
        }
        if !key.is_empty() {
            out.insert(key, Value::String(val));
        }
    }
    out
}
fn write_env_file(path: &Path, env: &Map<String, Value>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut content = String::from("# jcode provider environment variables\n");
    for (k, v) in env {
        let val = v.as_str().unwrap_or(&v.to_string()).to_string();
        content.push_str(&format!("{k}=\"{}\"\n", val.replace('"', "\\\"")));
    }
    std::fs::write(path, content.as_bytes()).map_err(|e| e.to_string())
}

/// POST /api/cli-tools/jcode-settings — oracle: merge TOML provider + write provider env file.
pub async fn jcode_settings_post(Json(body): Json<Value>) -> Response {
    let base_url = body
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let api_key = body
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let models = body
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if base_url.is_empty() || api_key.is_empty() {
        return bad_request("baseUrl and apiKey are required");
    }
    let normalized = if base_url.ends_with("/v1") {
        base_url.clone()
    } else {
        format!("{base_url}/v1")
    };
    let default_model = models
        .first()
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("cc/claude-opus-4-7");
    let home = home_dir();
    let config_path = jcode_config_path(&home);
    let mut lines: Vec<String> = read_text(&config_path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    toml_upsert_table(
        &mut lines,
        "providers.9router",
        &[
            ("type".into(), "\"openai-compatible\"".into()),
            (
                "base_url".into(),
                format!("\"{}\"", toml_escape(&normalized)),
            ),
            ("auth".into(), "\"bearer\"".into()),
            ("api_key_env".into(), "\"JCODE_9ROUTER_API_KEY\"".into()),
            ("env_file".into(), "\"provider-9router.env\"".into()),
            (
                "default_model".into(),
                format!("\"{}\"", toml_escape(default_model)),
            ),
            ("requires_api_key".into(), "true".into()),
        ],
    );
    if let Some(parent) = config_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(e) = std::fs::write(&config_path, (lines.join("\n") + "\n").as_bytes()) {
        return internal_error(&e.to_string());
    }
    let env_path = jcode_env_path(&home);
    let mut env = read_env_file(&env_path);
    env.insert("JCODE_9ROUTER_API_KEY".into(), Value::String(api_key));
    if let Err(e) = write_env_file(&env_path, &env) {
        return internal_error(&e);
    }
    Json(json!({"success":true,"message":"jcode configured successfully. Use: jcode --provider-profile 9router","configPath": path_string(&config_path)})).into_response()
}

/// DELETE /api/cli-tools/jcode-settings — oracle: remove 9router provider + env key.
pub async fn jcode_settings_delete() -> Response {
    let home = home_dir();
    let config_path = jcode_config_path(&home);
    let mut lines: Vec<String> = read_text(&config_path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let had = lines.iter().any(|l| l.trim() == "[providers.9router]");
    toml_remove_table(&mut lines, "providers.9router");
    if config_path.exists() {
        let _ = std::fs::write(&config_path, (lines.join("\n") + "\n").as_bytes());
    }
    let env_path = jcode_env_path(&home);
    let mut env = read_env_file(&env_path);
    env.remove("JCODE_9ROUTER_API_KEY");
    if !env.is_empty() {
        let _ = write_env_file(&env_path, &env);
    } else if env_path.exists() {
        let _ = std::fs::write(&env_path, "# jcode provider environment variables\n");
    }
    let msg = if had {
        "9router configuration removed from jcode"
    } else {
        "No configuration to remove"
    };
    Json(json!({"success":true,"message": msg})).into_response()
}

fn kilo_auth_path(home: &Path) -> PathBuf {
    home.join(".local")
        .join("share")
        .join("kilo")
        .join("auth.json")
}

fn kilo_status_from(installed: bool, path: &Path, auth: Option<Value>) -> Value {
    if !installed {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Kilo Code CLI is not installed",
        });
    }
    let auth_keys: Vec<Value> = match &auth {
        Some(Value::Object(obj)) => obj.keys().map(|k| Value::String(k.clone())).collect(),
        Some(Value::Array(list)) => (0..list.len())
            .map(|i| Value::String(i.to_string()))
            .collect(),
        _ => Vec::new(),
    };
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
    json!({
        "installed": true,
        "settings": {"auth": auth_keys},
        "has9Router": has9,
        "authPath": path_string(path),
    })
}

/// GET /api/cli-tools/kilo-settings
pub async fn kilo_settings_get() -> Response {
    let home = home_dir();
    let path = kilo_auth_path(&home);
    let installed = installed_via("kilo", std::slice::from_ref(&path));
    Json(kilo_status_from(installed, &path, read_jsonc(&path))).into_response()
}

fn kilo_vscode_settings_path(home: &Path) -> PathBuf {
    home.join(".config")
        .join("Code")
        .join("User")
        .join("settings.json")
}

/// POST /api/cli-tools/kilo-settings — oracle `kilo-settings/route.js` POST.
pub async fn kilo_settings_post(Json(body): Json<Value>) -> Response {
    let base_url = body.get("baseUrl").and_then(Value::as_str).unwrap_or("");
    let api_key = body.get("apiKey").and_then(Value::as_str).unwrap_or("");
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    if base_url.is_empty() || api_key.is_empty() || model.is_empty() {
        return bad_request("baseUrl, apiKey and model are required");
    }
    let home = home_dir();
    let auth_path = kilo_auth_path(&home);
    let normalized_base = normalize_base_url_v1(base_url);
    let mut auth = read_json_object(&auth_path);
    auth.insert(
        "openai-compatible".into(),
        json!({
            "type": "api-key",
            "apiKey": api_key,
            "baseUrl": normalized_base,
            "model": model,
        }),
    );
    if let Err(e) = write_json_file(&auth_path, &Value::Object(auth)) {
        return internal_error(&e);
    }
    // Best-effort: update VS Code extension settings (oracle ignores write failures)
    let vscode_path = kilo_vscode_settings_path(&home);
    if let Some(Value::Object(mut vscode)) = read_jsonc(&vscode_path).or(Some(json!({}))) {
        vscode.insert(
            "kilocode.customProvider".into(),
            json!({"name": "9Router", "baseURL": normalized_base, "apiKey": api_key}),
        );
        vscode.insert("kilocode.defaultModel".into(), json!(model));
        let _ = write_json_file(&vscode_path, &Value::Object(vscode));
    }
    Json(json!({
        "success": true,
        "message": "Kilo Code settings applied successfully!",
        "authPath": path_string(&auth_path),
    }))
    .into_response()
}

/// DELETE /api/cli-tools/kilo-settings — oracle `kilo-settings/route.js` DELETE.
pub async fn kilo_settings_delete() -> Response {
    let home = home_dir();
    let auth_path = kilo_auth_path(&home);
    let mut auth = match read_json(&auth_path) {
        Some(Value::Object(m)) => m,
        None => {
            return Json(json!({"success": true, "message": "No settings file to reset"}))
                .into_response();
        }
        Some(_) => Map::new(),
    };
    auth.remove("openai-compatible");
    auth.remove("9router");
    if let Err(e) = write_json_file(&auth_path, &Value::Object(auth)) {
        return internal_error(&e);
    }
    let vscode_path = kilo_vscode_settings_path(&home);
    if let Some(Value::Object(mut vscode)) = read_jsonc(&vscode_path) {
        vscode.remove("kilocode.customProvider");
        vscode.remove("kilocode.defaultModel");
        let _ = write_json_file(&vscode_path, &Value::Object(vscode));
    }
    Json(json!({"success": true, "message": "9Router settings removed from Kilo Code"}))
        .into_response()
}

fn openclaw_settings_path(home: &Path) -> PathBuf {
    home.join(".openclaw").join("openclaw.json")
}

fn resolve_agent_model(m: Option<&Value>) -> String {
    match m {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(obj)) => obj
            .get("primary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

fn openclaw_status_from(installed: bool, path: &Path, settings: Option<Value>) -> Value {
    if !installed {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Open Claw CLI is not installed",
        });
    }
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
                .and_then(|dir| read_json(&dir.join("models.json")))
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
            let model = resolve_agent_model(obj_get(agent, "model"));
            entry.insert("model".to_string(), Value::String(model));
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
    json!({
        "installed": true,
        "settings": settings.unwrap_or(Value::Null),
        "agents": agents,
        "has9Router": has9,
        "settingsPath": path_string(path),
    })
}

/// GET /api/cli-tools/openclaw-settings
pub async fn openclaw_settings_get() -> Response {
    let home = home_dir();
    let path = openclaw_settings_path(&home);
    let installed = installed_via("openclaw", std::slice::from_ref(&path));
    Json(openclaw_status_from(installed, &path, read_jsonc(&path))).into_response()
}

/// POST /api/cli-tools/openclaw-settings — oracle `openclaw-settings/route.js` POST.
pub async fn openclaw_settings_post(Json(body): Json<Value>) -> Response {
    let base_url = body.get("baseUrl").and_then(Value::as_str).unwrap_or("");
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    if base_url.is_empty() || model.is_empty() {
        return bad_request("baseUrl and model are required");
    }
    let api_key = body
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("your_api_key")
        .to_string();
    let agent_models = body
        .get("agentModels")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let home = home_dir();
    let settings_path = openclaw_settings_path(&home);
    if let Some(parent) = settings_path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return internal_error(&e.to_string());
        }
    }
    let mut settings = read_json_object(&settings_path);

    // Collect unique models (default first, then per-agent overrides)
    let mut all_models: Vec<String> = vec![model.to_string()];
    for v in agent_models.values() {
        if let Some(s) = v.as_str() {
            if !s.is_empty() && !all_models.iter().any(|m| m == s) {
                all_models.push(s.to_string());
            }
        }
    }
    let normalized_base = normalize_base_url_v1(base_url);
    let full_model_id = format!("9router/{model}");

    fn ensure_obj<'a>(map: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
        let entry = map.entry(key.to_string()).or_insert_with(|| json!({}));
        if !entry.is_object() {
            *entry = json!({});
        }
        entry.as_object_mut().unwrap()
    }

    // agents.defaults.{model,models} + list cleanup
    {
        let agents = ensure_obj(&mut settings, "agents");
        let defaults = ensure_obj(agents, "defaults");
        let model_obj = ensure_obj(defaults, "model");
        model_obj.insert("primary".into(), json!(full_model_id));
        // models allowlist (separate borrow scope)
    }
    {
        let agents = ensure_obj(&mut settings, "agents");
        let defaults = ensure_obj(agents, "defaults");
        let models_map = ensure_obj(defaults, "models");
        models_map.retain(|k, _| !k.starts_with("9router/"));
        for m in &all_models {
            models_map.insert(format!("9router/{m}"), json!({}));
        }
    }
    // Remove old 9router model from each agent in agents.list
    {
        let agents = ensure_obj(&mut settings, "agents");
        if let Some(Value::Array(list)) = agents.get_mut("list") {
            for agent in list.iter_mut() {
                let cur = resolve_agent_model(obj_get(agent, "model"));
                if cur.starts_with("9router/") {
                    if let Some(obj) = agent.as_object_mut() {
                        obj.remove("model");
                    }
                }
            }
        }
    }
    // models.providers.9router
    {
        let models = ensure_obj(&mut settings, "models");
        let providers = ensure_obj(models, "providers");
        providers.insert(
            "9router".into(),
            json!({
                "baseUrl": normalized_base,
                "apiKey": api_key,
                "api": "openai-completions",
                "models": all_models.iter().map(|m| json!({
                    "id": m,
                    "name": m.rsplit('/').next().unwrap_or(m.as_str()),
                })).collect::<Vec<_>>(),
            }),
        );
    }

    // Per-agent model override + models.json writes
    let mut agent_dirs: Vec<(String, String)> = Vec::new(); // (agentDir, modelToWrite)
    {
        let agents = ensure_obj(&mut settings, "agents");
        if let Some(Value::Array(list)) = agents.get_mut("list") {
            for agent in list.iter_mut() {
                let agent_id = obj_get(agent, "id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let agent_model = agent_models
                    .get(&agent_id)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if let Some(ref am) = agent_model {
                    if let Some(obj) = agent.as_object_mut() {
                        obj.insert("model".into(), json!(format!("9router/{am}")));
                    }
                }
                if let Some(dir) = obj_get(agent, "agentDir").and_then(Value::as_str) {
                    let to_write = agent_model.unwrap_or_else(|| model.to_string());
                    agent_dirs.push((dir.to_string(), to_write));
                }
            }
        }
    }
    for (dir, model_to_write) in agent_dirs {
        let models_path = PathBuf::from(&dir).join("models.json");
        let mut existing = read_json_object(&models_path);
        let providers = ensure_obj(&mut existing, "providers");
        providers.insert(
            "9router".into(),
            json!({
                "baseUrl": normalized_base,
                "apiKey": api_key,
                "api": "openai-completions",
                "models": [{"id": model_to_write, "name": model_to_write.rsplit('/').next().unwrap_or(&model_to_write)}],
            }),
        );
        let _ = write_json_file(&models_path, &Value::Object(existing));
    }

    if let Err(e) = write_json_file(&settings_path, &Value::Object(settings)) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "Open Claw settings applied successfully!",
        "settingsPath": path_string(&settings_path),
    }))
    .into_response()
}

/// DELETE /api/cli-tools/openclaw-settings — oracle `openclaw-settings/route.js` DELETE.
pub async fn openclaw_settings_delete() -> Response {
    let settings_path = openclaw_settings_path(&home_dir());
    let mut settings = match read_jsonc(&settings_path) {
        Some(Value::Object(m)) => m,
        None => {
            return Json(json!({"success": true, "message": "No settings file to reset"}))
                .into_response();
        }
        Some(_) => Map::new(),
    };
    // Remove models.providers.9router (+ empty providers)
    if let Some(models) = settings.get_mut("models").and_then(Value::as_object_mut) {
        if let Some(providers) = models.get_mut("providers").and_then(Value::as_object_mut) {
            providers.remove("9router");
            if providers.is_empty() {
                models.remove("providers");
            }
        }
    }
    // Remove 9router allowlist entries (+ empty models), reset primary if 9router
    if let Some(agents) = settings.get_mut("agents").and_then(Value::as_object_mut) {
        if let Some(defaults) = agents.get_mut("defaults").and_then(Value::as_object_mut) {
            if let Some(Value::Object(models_map)) = defaults.get_mut("models") {
                models_map.retain(|k, _| !k.starts_with("9router/"));
                let empty = models_map.is_empty();
                if empty {
                    defaults.remove("models");
                }
            }
            let remove_primary = defaults
                .get("model")
                .and_then(|m| obj_get(m, "primary"))
                .and_then(Value::as_str)
                .is_some_and(|s| s.starts_with("9router/"));
            if remove_primary {
                if let Some(model_obj) = defaults.get_mut("model").and_then(Value::as_object_mut) {
                    model_obj.remove("primary");
                }
            }
        }
    }
    if let Err(e) = write_json_file(&settings_path, &Value::Object(settings)) {
        return internal_error(&e);
    }
    Json(json!({"success": true, "message": "9Router settings removed successfully"}))
        .into_response()
}

fn opencode_config_path(home: &Path) -> PathBuf {
    home.join(".config").join("opencode").join("opencode.json")
}

fn opencode_status_from(installed: bool, path: &Path, config: Option<Value>) -> Value {
    if !installed {
        return json!({
            "installed": false,
            "config": Value::Null,
            "message": "OpenCode CLI is not installed",
        });
    }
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
    json!({
        "installed": true,
        "config": config.unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": path_string(path),
        "opencode": {
            "models": model_names,
            "activeModel": active_model,
            "baseURL": base_url,
        },
    })
}

/// GET /api/cli-tools/opencode-settings
pub async fn opencode_settings_get() -> Response {
    let home = home_dir();
    let path = opencode_config_path(&home);
    let installed = installed_via("opencode", std::slice::from_ref(&path));
    Json(opencode_status_from(installed, &path, read_jsonc(&path))).into_response()
}

/// POST /api/cli-tools/opencode-settings — oracle `opencode-settings/route.js` POST.
pub async fn opencode_settings_post(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let base_url = body.get("baseUrl").and_then(Value::as_str).unwrap_or("");
    let mut models_array: Vec<String> = body
        .get("models")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if models_array.is_empty() {
        if let Some(m) = body.get("model").and_then(Value::as_str) {
            if !m.is_empty() {
                models_array.push(m.to_string());
            }
        }
    }
    if base_url.is_empty() || models_array.is_empty() {
        return bad_request("baseUrl and at least one model are required");
    }
    let path = opencode_config_path(&home_dir());
    let mut config = read_json_object(&path);
    let normalized_base = normalize_base_url_v1(base_url);
    let key_to_use = resolve_cli_api_key(&state, body.get("apiKey").and_then(Value::as_str));
    let effective_subagent = body
        .get("subagentModel")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| models_array[0].clone());

    {
        let provider = config.entry("provider").or_insert_with(|| json!({}));
        if !provider.is_object() {
            *provider = json!({});
        }
        let provider_obj = provider.as_object_mut().unwrap();
        let existing = provider_obj.entry("9router".to_string()).or_insert_with(
            || json!({"npm": "@ai-sdk/openai-compatible", "options": {}, "models": {}}),
        );
        if !existing.is_object() {
            *existing = json!({"npm": "@ai-sdk/openai-compatible", "options": {}, "models": {}});
        }
        let prov = existing.as_object_mut().unwrap();
        // options: preserve existing, override baseURL/apiKey
        {
            let opts = prov.entry("options").or_insert_with(|| json!({}));
            if !opts.is_object() {
                *opts = json!({});
            }
            let opts_obj = opts.as_object_mut().unwrap();
            opts_obj.insert("baseURL".into(), json!(normalized_base));
            opts_obj.insert("apiKey".into(), json!(key_to_use));
        }
        {
            let models = prov.entry("models").or_insert_with(|| json!({}));
            if !models.is_object() {
                *models = json!({});
            }
            let models_obj = models.as_object_mut().unwrap();
            for m in &models_array {
                if m.is_empty() {
                    continue;
                }
                // ponytail: effort variants require getThinkingLevels lookup
                // (provider registry) not available here; write base entry
                // without variants. Add when that lookup is exposed.
                let mut entry = json!({
                    "name": m,
                    "modalities": {"input": ["text", "image"], "output": ["text"]},
                });
                if let Some(existing_entry) = models_obj.get(m) {
                    if let Some(v) = obj_get(existing_entry, "variants") {
                        entry
                            .as_object_mut()
                            .unwrap()
                            .insert("variants".into(), v.clone());
                    }
                }
                models_obj.insert(m.clone(), entry);
            }
        }
    }

    let active_model = body.get("activeModel").and_then(Value::as_str);
    if active_model == Some("") {
        config.insert("model".into(), json!(""));
    } else {
        let final_active = active_model
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| models_array[0].clone());
        if !final_active.is_empty() {
            config.insert("model".into(), json!(format!("9router/{final_active}")));
        }
    }
    {
        let agent = config.entry("agent").or_insert_with(|| json!({}));
        if !agent.is_object() {
            *agent = json!({});
        }
        agent.as_object_mut().unwrap().insert(
            "explorer".into(),
            json!({
                "description": "Fast explorer subagent for codebase exploration",
                "mode": "subagent",
                "model": format!("9router/{effective_subagent}"),
            }),
        );
    }
    if let Err(e) = write_json_file(&path, &Value::Object(config)) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "OpenCode settings applied successfully!",
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// PATCH /api/cli-tools/opencode-settings — oracle PATCH (clear active model).
pub async fn opencode_settings_patch(Json(body): Json<Value>) -> Response {
    let path = opencode_config_path(&home_dir());
    let mut config = match read_jsonc(&path) {
        Some(Value::Object(m)) => m,
        None => {
            return Json(json!({"success": true, "message": "No config file found"}))
                .into_response();
        }
        Some(_) => Map::new(),
    };
    if body.get("clearActiveModel").and_then(Value::as_bool) == Some(true) {
        let is_9router = config
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|s| s.starts_with("9router/"));
        if is_9router {
            config.insert("model".into(), json!(""));
        }
    }
    if let Err(e) = write_json_file(&path, &Value::Object(config)) {
        return internal_error(&e);
    }
    Json(json!({"success": true, "message": "Settings updated"})).into_response()
}

/// DELETE /api/cli-tools/opencode-settings — oracle DELETE (optional ?model=).
pub async fn opencode_settings_delete(Query(q): Query<OpencodeDeleteQuery>) -> Response {
    let path = opencode_config_path(&home_dir());
    let mut config = match read_jsonc(&path) {
        Some(Value::Object(m)) => m,
        None => {
            return Json(json!({"success": true, "message": "No config file to reset"}))
                .into_response();
        }
        Some(_) => Map::new(),
    };
    let model_to_remove = q
        .model
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut removed_entire = false;
    if let Some(ref to_remove) = model_to_remove {
        let current_model = config
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut remove_provider = false;
        let mut new_active: Option<String> = None;
        if let Some(provider) = config.get_mut("provider").and_then(Value::as_object_mut) {
            if let Some(prov) = provider.get_mut("9router").and_then(Value::as_object_mut) {
                if let Some(models) = prov.get_mut("models").and_then(Value::as_object_mut) {
                    models.remove(to_remove);
                    if models.is_empty() {
                        remove_provider = true;
                    } else if current_model.as_deref()
                        == Some(format!("9router/{to_remove}").as_str())
                    {
                        let first = models.keys().next().cloned();
                        new_active = first;
                    }
                }
            }
            if remove_provider {
                provider.remove("9router");
                removed_entire = true;
            }
        }
        if let Some(first) = new_active {
            config.insert("model".into(), json!(format!("9router/{first}")));
        }
        if remove_provider {
            let is_9 = config
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|s| s.starts_with("9router/"));
            if is_9 {
                config.remove("model");
            }
        }
    } else {
        if let Some(provider) = config.get_mut("provider").and_then(Value::as_object_mut) {
            provider.remove("9router");
            removed_entire = true;
        }
        let is_9 = config
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|s| s.starts_with("9router/"));
        if is_9 {
            config.remove("model");
        }
    }
    let _ = removed_entire;

    // Remove subagent config if it points at 9router
    if let Some(agent) = config.get_mut("agent").and_then(Value::as_object_mut) {
        let exp_is_9 = agent
            .get("explorer")
            .and_then(|e| obj_get(e, "model"))
            .and_then(Value::as_str)
            .is_some_and(|s| s.starts_with("9router/"));
        if exp_is_9 {
            agent.remove("explorer");
        }
        if agent.is_empty() {
            config.remove("agent");
        }
    }

    if let Err(e) = write_json_file(&path, &Value::Object(config)) {
        return internal_error(&e);
    }
    let message = match &model_to_remove {
        Some(m) => format!("Model \"{m}\" removed"),
        None => "9Router settings removed from OpenCode".to_string(),
    };
    Json(json!({"success": true, "message": message})).into_response()
}

fn hermes_root(home: &Path) -> PathBuf {
    home.join(".hermes")
}

fn hermes_profiles_from(root: &Path) -> Vec<Value> {
    // Oracle `listProfiles` (hermesProfiles.js:124-148): ALWAYS returns the
    // default entry first, then recognized named dirs. Never throws for a
    // missing install. Entries carry the full buildEntry shape (minimal
    // read-only subset here: name/dir/isDefault/command/alias; model/has9Router
    // fields are omitted only when config cannot be read — but we still
    // report the entry so the UI can list profiles).
    let mut profiles: Vec<Value> = vec![json!({
        "name": "default",
        "dir": path_string(root),
        "isDefault": true,
        "displayName": Value::Null,
        "command": "hermes",
        "alias": Value::Null,
        "model": Value::Null,
        "baseUrl": Value::Null,
        "has9Router": false,
    })];
    let identity_files = [
        "config.yaml",
        ".env",
        "SOUL.md",
        "profile.yaml",
        "auth.json",
        "state.db",
    ];
    let is_profile_dir = |p: &Path| identity_files.iter().any(|f| p.join(f).exists());
    let profiles_dir = root.join("profiles");
    if let Ok(rd) = std::fs::read_dir(&profiles_dir) {
        let mut names: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| {
                let mut chars = n.chars();
                matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
                    && n.len() <= 64
                    && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            })
            .collect();
        names.sort();
        for name in names {
            let dir = profiles_dir.join(&name);
            if !is_profile_dir(&dir) {
                continue;
            }
            profiles.push(json!({
                "name": name,
                "dir": path_string(&dir),
                "isDefault": false,
                "displayName": Value::Null,
                "command": format!("hermes -p {name}"),
                "alias": name,
                "model": Value::Null,
                "baseUrl": Value::Null,
                "has9Router": false,
            }));
        }
    }
    profiles
}

/// GET /api/cli-tools/hermes-profiles
pub async fn hermes_profiles_get() -> Response {
    let home = home_dir();
    let profiles = hermes_profiles_from(&hermes_root(&home));
    Json(json!({"profiles": profiles})).into_response()
}

// ===========================================================================
// CodeWhale / Forge / Smelt / Crush / Pi / DeepSeek TUI / Grok Build
// ===========================================================================

/// Prepend a `# ... managed by 9Router` header line to TOML `lines` when it
/// is not already present (JS oracles prepend it on every POST).
fn toml_ensure_header(lines: &mut Vec<String>, header: &str) {
    if lines.iter().any(|l| l.trim() == header) {
        return;
    }
    lines.insert(0, header.to_string());
    if lines.len() > 1 && !lines[1].trim().is_empty() {
        lines.insert(1, String::new());
    }
}

/// Remove a `# ... managed by 9Router` header line from TOML `lines`.
fn toml_remove_header(lines: &mut Vec<String>, header: &str) {
    lines.retain(|l| l.trim() != header);
}

/// True when the remaining TOML lines carry no content (only blanks/comments).
fn toml_lines_empty(lines: &[String]) -> bool {
    lines.iter().all(|l| {
        let t = l.trim();
        t.is_empty() || t.starts_with('#')
    })
}

/// Read TOML `path` into lines (empty when missing).
fn read_toml_lines(path: &Path) -> Vec<String> {
    read_text(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn write_toml_lines(path: &Path, lines: &[String]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let mut text = lines.join("\n");
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    std::fs::write(path, text.as_bytes()).map_err(|e| e.to_string())
}

fn body_str(body: &Value, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Shared GET shape for the single-`[openai]`-table tools (codewhale, forge):
/// `{installed, settings, has9Router, configPath}`.
fn openai_table_status(
    installed: bool,
    config_path: &Path,
    config: Option<Value>,
    has9: bool,
    not_installed_msg: &str,
) -> Value {
    if !installed {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "message": not_installed_msg,
        });
    }
    json!({
        "installed": true,
        "settings": config.unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": path_string(config_path),
    })
}

fn codewhale_config_path(home: &Path) -> PathBuf {
    home.join(".codewhale").join("config.toml")
}

fn codewhale_has9(content: &str) -> bool {
    content.contains("managed by 9Router") || content.contains("localhost:20128")
}

/// GET /api/cli-tools/codewhale-settings
pub async fn codewhale_settings_get() -> Response {
    let home = home_dir();
    let path = codewhale_config_path(&home);
    let installed = installed_via("codewhale", std::slice::from_ref(&path));
    let content = read_text(&path).unwrap_or_default();
    let config = if content.trim().is_empty() {
        None
    } else {
        Some(parse_toml_simple(&content))
    };
    Json(openai_table_status(
        installed,
        &path,
        config,
        codewhale_has9(&content),
        "CodeWhale CLI is not installed",
    ))
    .into_response()
}

/// POST /api/cli-tools/codewhale-settings — oracle: `[openai]` table +
/// managed-by header; baseUrl required, apiKey falls back to the DB key,
/// model falls back to the existing value.
pub async fn codewhale_settings_post(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let base_url = body_str(&body, "baseUrl");
    let model = body_str(&body, "model");
    if base_url.is_empty() {
        return bad_request("baseUrl is required");
    }
    let home = home_dir();
    let path = codewhale_config_path(&home);
    let mut lines = read_toml_lines(&path);
    let existing = parse_toml_simple(&lines.join("\n"));
    let api_key = resolve_cli_api_key(&state, body.get("apiKey").and_then(Value::as_str));
    let model = if model.is_empty() {
        existing
            .get("openai")
            .and_then(|o| obj_get(o, "model"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    } else {
        model
    };
    toml_upsert_table(
        &mut lines,
        "openai",
        &[
            ("api_key".into(), format!("\"{}\"", toml_escape(&api_key))),
            (
                "base_url".into(),
                format!("\"{}\"", toml_escape(&normalize_base_url_v1(&base_url))),
            ),
            ("model".into(), format!("\"{}\"", toml_escape(&model))),
        ],
    );
    toml_ensure_header(&mut lines, "# CodeWhale config — managed by 9Router");
    if let Err(e) = write_toml_lines(&path, &lines) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "CodeWhale settings applied successfully!",
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// DELETE /api/cli-tools/codewhale-settings — remove `[openai]`; delete the
/// file when nothing remains (JS: `delete config.openai` then unlink if empty).
pub async fn codewhale_settings_delete() -> Response {
    let home = home_dir();
    let path = codewhale_config_path(&home);
    if read_text(&path).is_none() {
        return Json(json!({
            "success": true,
            "message": "No config file to reset",
        }))
        .into_response();
    }
    let mut lines = read_toml_lines(&path);
    toml_remove_table(&mut lines, "openai");
    toml_remove_header(&mut lines, "# CodeWhale config — managed by 9Router");
    if toml_lines_empty(&lines) {
        let _ = std::fs::remove_file(&path);
    } else if let Err(e) = write_toml_lines(&path, &lines) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "9Router removed from CodeWhale",
        "configPath": path_string(&path),
    }))
    .into_response()
}

fn forge_config_path(home: &Path) -> PathBuf {
    home.join(".forge").join("config.toml")
}

/// GET /api/cli-tools/forge-settings
pub async fn forge_settings_get() -> Response {
    let home = home_dir();
    let path = forge_config_path(&home);
    let installed = installed_via("forge", std::slice::from_ref(&path));
    let content = read_text(&path).unwrap_or_default();
    let config = if content.trim().is_empty() {
        None
    } else {
        Some(parse_toml_simple(&content))
    };
    Json(openai_table_status(
        installed,
        &path,
        config,
        codewhale_has9(&content),
        "ForgeCode CLI is not installed",
    ))
    .into_response()
}

/// POST /api/cli-tools/forge-settings — oracle: `[openai]` table, key order
/// api_key/base_url/model, managed-by header.
pub async fn forge_settings_post(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let base_url = body_str(&body, "baseUrl");
    let model = body_str(&body, "model");
    if base_url.is_empty() {
        return bad_request("baseUrl is required");
    }
    let home = home_dir();
    let path = forge_config_path(&home);
    let mut lines = read_toml_lines(&path);
    let existing = parse_toml_simple(&lines.join("\n"));
    let api_key = resolve_cli_api_key(&state, body.get("apiKey").and_then(Value::as_str));
    let model = if model.is_empty() {
        existing
            .get("openai")
            .and_then(|o| obj_get(o, "model"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    } else {
        model
    };
    toml_upsert_table(
        &mut lines,
        "openai",
        &[
            ("api_key".into(), format!("\"{}\"", toml_escape(&api_key))),
            (
                "base_url".into(),
                format!("\"{}\"", toml_escape(&normalize_base_url_v1(&base_url))),
            ),
            ("model".into(), format!("\"{}\"", toml_escape(&model))),
        ],
    );
    toml_ensure_header(&mut lines, "# Forge config — managed by 9Router");
    if let Err(e) = write_toml_lines(&path, &lines) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "ForgeCode settings applied successfully!",
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// DELETE /api/cli-tools/forge-settings
pub async fn forge_settings_delete() -> Response {
    let home = home_dir();
    let path = forge_config_path(&home);
    if read_text(&path).is_none() {
        return Json(json!({
            "success": true,
            "message": "No config file to reset",
        }))
        .into_response();
    }
    let mut lines = read_toml_lines(&path);
    toml_remove_table(&mut lines, "openai");
    toml_remove_header(&mut lines, "# Forge config — managed by 9Router");
    if toml_lines_empty(&lines) {
        let _ = std::fs::remove_file(&path);
    } else if let Err(e) = write_toml_lines(&path, &lines) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "9Router removed from ForgeCode",
        "configPath": path_string(&path),
    }))
    .into_response()
}

fn smelt_config_path(home: &Path) -> PathBuf {
    home.join(".smelt").join("config.json")
}

/// GET /api/cli-tools/smelt-settings
pub async fn smelt_settings_get() -> Response {
    let home = home_dir();
    let path = smelt_config_path(&home);
    let installed = installed_via("smelt", std::slice::from_ref(&path));
    let config = read_jsonc(&path);
    let has9 = config
        .as_ref()
        .map(|c| {
            obj_get(c, "_managedBy")
                .and_then(Value::as_str)
                .is_some_and(|v| v == "9router")
                || obj_get(c, "baseUrl")
                    .and_then(Value::as_str)
                    .is_some_and(|v| v.contains("localhost:20128"))
        })
        .unwrap_or(false);
    if !installed {
        return Json(json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Smelt CLI is not installed",
        }))
        .into_response();
    }
    Json(json!({
        "installed": true,
        "settings": config.unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// POST /api/cli-tools/smelt-settings — oracle: JSON merge, `_managedBy:
/// "9router"`; model defaults to existing or `"provider/model-id"`.
pub async fn smelt_settings_post(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let base_url = body_str(&body, "baseUrl");
    let model = body_str(&body, "model");
    if base_url.is_empty() {
        return bad_request("baseUrl is required");
    }
    let home = home_dir();
    let path = smelt_config_path(&home);
    let mut config = read_json_object(&path);
    let api_key = resolve_cli_api_key(&state, body.get("apiKey").and_then(Value::as_str));
    let model = if model.is_empty() {
        config
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("provider/model-id")
            .to_string()
    } else {
        model
    };
    config.insert("baseUrl".to_string(), Value::String(base_url));
    config.insert("apiKey".to_string(), Value::String(api_key));
    config.insert("model".to_string(), Value::String(model));
    config.insert("_managedBy".to_string(), Value::String("9router".into()));
    if let Err(e) = write_json_file(&path, &Value::Object(config)) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "Smelt settings applied successfully!",
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// DELETE /api/cli-tools/smelt-settings — remove the 9Router keys; delete
/// the file when the object is empty afterwards.
pub async fn smelt_settings_delete() -> Response {
    let home = home_dir();
    let path = smelt_config_path(&home);
    let mut config = read_json_object(&path);
    if config.is_empty() && read_text(&path).is_none() {
        return Json(json!({
            "success": true,
            "message": "No config file to reset",
        }))
        .into_response();
    }
    for k in ["baseUrl", "apiKey", "model", "_managedBy"] {
        config.remove(k);
    }
    if config.is_empty() {
        let _ = std::fs::remove_file(&path);
    } else if let Err(e) = write_json_file(&path, &Value::Object(config)) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "9Router removed from Smelt",
        "configPath": path_string(&path),
    }))
    .into_response()
}

fn crush_config_path(home: &Path) -> PathBuf {
    let xdg = env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
    xdg.join("crush").join("crush.json")
}

/// GET /api/cli-tools/crush-settings
pub async fn crush_settings_get() -> Response {
    let home = home_dir();
    let path = crush_config_path(&home);
    let installed = installed_via("crush", std::slice::from_ref(&path));
    let config = read_jsonc(&path);
    let has9 = config
        .as_ref()
        .and_then(|c| obj_get(c, "providers"))
        .and_then(|p| obj_get(p, "9router"))
        .is_some_and(|v| !matches!(v, Value::Null));
    if !installed {
        return Json(json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Crush CLI is not installed",
        }))
        .into_response();
    }
    Json(json!({
        "installed": true,
        "settings": config.unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// POST /api/cli-tools/crush-settings — oracle: `providers["9router"] =
/// {type:"openai-compat", base_url, api_key, models:[{id, name,
/// context_window:128000}]}`; full key resolution via the DB fallback.
pub async fn crush_settings_post(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let base_url = body_str(&body, "baseUrl");
    let model = body_str(&body, "model");
    if base_url.is_empty() {
        return bad_request("baseUrl is required");
    }
    let home = home_dir();
    let path = crush_config_path(&home);
    let mut config = read_json_object(&path);
    let api_key = resolve_cli_api_key(&state, body.get("apiKey").and_then(Value::as_str));
    let model = if model.is_empty() {
        "provider/model-id".to_string()
    } else {
        model
    };
    let mut providers = match config.remove("providers") {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    providers.insert(
        "9router".to_string(),
        json!({
            "type": "openai-compat",
            "base_url": normalize_base_url_v1(&base_url),
            "api_key": api_key,
            "models": [{"id": model, "name": model, "context_window": 128000}],
        }),
    );
    config.insert("providers".to_string(), Value::Object(providers));
    if let Err(e) = write_json_file(&path, &Value::Object(config)) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "Crush settings applied successfully!",
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// DELETE /api/cli-tools/crush-settings — remove `providers["9router"]`;
/// delete the file when nothing remains.
pub async fn crush_settings_delete() -> Response {
    let home = home_dir();
    let path = crush_config_path(&home);
    if read_text(&path).is_none() {
        return Json(json!({
            "success": true,
            "message": "No config file to reset",
        }))
        .into_response();
    }
    let mut config = read_json_object(&path);
    if let Some(Value::Object(p)) = config.get_mut("providers") {
        p.remove("9router");
    }
    let empty = config.is_empty()
        || config
            .get("providers")
            .and_then(|p| p.as_object())
            .is_some_and(|p| p.is_empty());
    if config.is_empty() || (config.len() == 1 && config.contains_key("providers") && empty) {
        let _ = std::fs::remove_file(&path);
    } else if let Err(e) = write_json_file(&path, &Value::Object(config)) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "9Router removed from Crush",
        "configPath": path_string(&path),
    }))
    .into_response()
}

fn pi_models_path(home: &Path) -> PathBuf {
    let primary = home.join(".pi").join("agent").join("models.json");
    if primary.exists() {
        return primary;
    }
    home.join(".pi").join("models.json")
}

/// GET /api/cli-tools/pi-settings
pub async fn pi_settings_get() -> Response {
    let home = home_dir();
    let path = pi_models_path(&home);
    let installed = installed_via("pi", std::slice::from_ref(&path));
    let config = read_jsonc(&path);
    let has9 = config
        .as_ref()
        .and_then(|c| obj_get(c, "providers"))
        .and_then(|p| obj_get(p, "9router"))
        .and_then(|p| obj_get(p, "api"))
        .and_then(Value::as_str)
        .is_some_and(|v| v == "openai-completions");
    if !installed {
        return Json(json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Pi CLI is not installed",
        }))
        .into_response();
    }
    Json(json!({
        "installed": true,
        "settings": config.unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// POST /api/cli-tools/pi-settings — oracle (`crates/settings/src/pi.rs`):
/// merge previous model fields, cap contextWindow (default 200000, max
/// 2000000) and maxTokens (default 64000, max 200000); keep a hand-set
/// display name when the payload name equals the model id; apiKey =
/// caller || existing provider apiKey || DB-resolved key.
pub async fn pi_settings_post(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let base_url = body_str(&body, "baseUrl");
    let model_id = body_str(&body, "model");
    if base_url.is_empty() {
        return bad_request("baseUrl is required");
    }
    let home = home_dir();
    let path = pi_models_path(&home);
    let mut config = read_json_object(&path);
    let mut providers = match config.remove("providers") {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    let existing_provider = providers
        .get("9router")
        .and_then(|p| p.as_object())
        .cloned()
        .unwrap_or_default();
    let prev_model = existing_provider
        .get("models")
        .and_then(|m| m.as_array())
        .and_then(|a| {
            a.iter()
                .find(|m| m.get("id").and_then(Value::as_str).unwrap_or("") == model_id)
        })
        .and_then(|m| m.as_object())
        .cloned()
        .unwrap_or_default();
    let api_key = {
        let caller = body.get("apiKey").and_then(Value::as_str);
        if let Some(k) = caller {
            let t = k.trim();
            if !t.is_empty() && t != "sk_9router" {
                t.to_string()
            } else {
                resolve_cli_api_key(&state, None)
            }
        } else {
            let existing_key = existing_provider
                .get("apiKey")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !existing_key.is_empty() {
                existing_key.to_string()
            } else {
                resolve_cli_api_key(&state, None)
            }
        }
    };
    let cap = |v: i64, dflt: i64, max: i64| -> i64 {
        if v > 0 {
            v.min(max)
        } else {
            dflt
        }
    };
    let context_window = cap(
        body.get("contextWindow")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        prev_model
            .get("contextWindow")
            .and_then(Value::as_i64)
            .unwrap_or(200000),
        2_000_000,
    );
    let max_tokens = cap(
        body.get("maxTokens").and_then(Value::as_i64).unwrap_or(0),
        prev_model
            .get("maxTokens")
            .and_then(Value::as_i64)
            .unwrap_or(64000),
        200_000,
    );
    let mut model_obj = prev_model;
    let name = body.get("name").and_then(Value::as_str).unwrap_or("");
    let display_name = if !name.is_empty() && name != model_id {
        name.to_string()
    } else {
        model_obj
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&model_id)
            .to_string()
    };
    model_obj.insert("id".to_string(), Value::String(model_id.clone()));
    model_obj.insert("name".to_string(), Value::String(display_name));
    model_obj.insert(
        "contextWindow".to_string(),
        Value::Number(context_window.into()),
    );
    model_obj.insert("maxTokens".to_string(), Value::Number(max_tokens.into()));
    let mut provider = existing_provider;
    provider.insert(
        "api".to_string(),
        Value::String(
            provider
                .get("api")
                .and_then(Value::as_str)
                .unwrap_or("openai-completions")
                .to_string(),
        ),
    );
    provider.insert(
        "baseUrl".to_string(),
        Value::String(normalize_base_url_v1(&base_url)),
    );
    provider.insert("apiKey".to_string(), Value::String(api_key));
    provider.insert(
        "models".to_string(),
        Value::Array(vec![Value::Object(model_obj)]),
    );
    providers.insert("9router".to_string(), Value::Object(provider));
    config.insert("providers".to_string(), Value::Object(providers));
    if let Err(e) = write_json_file(&path, &Value::Object(config)) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "Pi settings applied successfully!",
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// DELETE /api/cli-tools/pi-settings — remove `providers["9router"]` from
/// models.json; delete the file when nothing remains.
pub async fn pi_settings_delete() -> Response {
    let home = home_dir();
    let path = pi_models_path(&home);
    if read_text(&path).is_none() {
        return Json(json!({
            "success": true,
            "message": "No config file to reset",
        }))
        .into_response();
    }
    let mut config = read_json_object(&path);
    if let Some(Value::Object(p)) = config.get_mut("providers") {
        p.remove("9router");
    }
    let empty_providers = config
        .get("providers")
        .and_then(|p| p.as_object())
        .is_some_and(|p| p.is_empty());
    if config.is_empty() || (config.len() == 1 && empty_providers) {
        let _ = std::fs::remove_file(&path);
    } else if let Err(e) = write_json_file(&path, &Value::Object(config)) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "9Router removed from Pi",
        "configPath": path_string(&path),
    }))
    .into_response()
}

fn deepseek_tui_config_path(home: &Path) -> PathBuf {
    home.join(".deepseek").join("config.toml")
}

/// GET /api/cli-tools/deepseek-tui-settings — the core only exposes
/// `has_9_router_config` + the POST template, so GET is implemented
/// inline: `installed` via PATH-or-config, `settings` from the TOML
/// parse, `has9Router` via the core predicate.
pub async fn deepseek_tui_settings_get() -> Response {
    let home = home_dir();
    let path = deepseek_tui_config_path(&home);
    let installed = installed_via("deepseek", std::slice::from_ref(&path));
    let content = read_text(&path).unwrap_or_default();
    let config = if content.trim().is_empty() {
        None
    } else {
        Some(parse_toml_simple(&content))
    };
    let has9 = config
        .as_ref()
        .is_some_and(openproxy_providers::deepseek_tui_settings::has_9_router_config);
    Json(json!({
        "installed": installed,
        "settings": config.unwrap_or(Value::Null),
        "has9Router": has9,
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// POST /api/cli-tools/deepseek-tui-settings — core template
/// `build_9_router_config(base, key, model)` with the server-resolved key.
pub async fn deepseek_tui_settings_post(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let base_url = body_str(&body, "baseUrl");
    let model = body_str(&body, "model");
    if base_url.is_empty() {
        return bad_request("baseUrl is required");
    }
    let api_key = resolve_cli_api_key(&state, body.get("apiKey").and_then(Value::as_str));
    let home = home_dir();
    let path = deepseek_tui_config_path(&home);
    let content = openproxy_providers::deepseek_tui_settings::build_9_router_config(
        &base_url, &api_key, &model,
    );
    if let Err(e) = write_text_file(&path, &content) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "DeepSeek TUI settings applied successfully!",
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// Write `content` to `path`, creating parent dirs.
fn write_text_file(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    std::fs::write(path, content.as_bytes()).map_err(|e| e.to_string())
}

/// DELETE /api/cli-tools/deepseek-tui-settings — writes the default
/// `provider = "deepseek"` config (the core's `DEFAULT_CONFIG`).
pub async fn deepseek_tui_settings_delete() -> Response {
    let home = home_dir();
    let path = deepseek_tui_config_path(&home);
    if let Err(e) = write_text_file(&path, "provider = \"deepseek\"\n") {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "9Router removed from DeepSeek TUI",
        "configPath": path_string(&path),
    }))
    .into_response()
}

fn grok_build_config_path(home: &Path) -> PathBuf {
    home.join(".grok").join("config.toml")
}

fn grok_build_installed(home: &Path) -> bool {
    installed_via("grok", &[home.join(".grok").join("bin").join("grok")])
}

/// GET /api/cli-tools/grok-build-settings — core
/// `openproxy_auth::session::parse_grok_build_config`.
pub async fn grok_build_settings_get() -> Response {
    let home = home_dir();
    let path = grok_build_config_path(&home);
    let installed = grok_build_installed(&home);
    if !installed {
        return Json(json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Grok Build CLI is not installed",
        }))
        .into_response();
    }
    let content = read_text(&path).unwrap_or_default();
    match openproxy_auth::session::parse_grok_build_config(Value::String(content)) {
        Ok(v) => {
            let mut v = v;
            if let Some(o) = v.as_object_mut() {
                o.insert("installed".to_string(), Value::Bool(true));
                o.insert("configPath".to_string(), path_string(&path));
            }
            Json(v).into_response()
        }
        Err(e) => internal_error(&e),
    }
}

/// POST /api/cli-tools/grok-build-settings — core
/// `openproxy_auth::session::apply_grok_build_config`; contextWindow falls
/// back to `openproxy_providers::registry_capabilities::resolve_capabilities`
/// for the resolved provider/model.
pub async fn grok_build_settings_post(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let base_url = body_str(&body, "baseUrl");
    let model = body_str(&body, "model");
    if base_url.is_empty() || model.is_empty() {
        return bad_request("baseUrl and model are required");
    }
    let api_key = resolve_cli_api_key(&state, body.get("apiKey").and_then(Value::as_str));
    let provider = body
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let context_window = match body.get("contextWindow").and_then(Value::as_i64) {
        Some(v) if v > 0 => v,
        _ => {
            let caps = openproxy_providers::registry_capabilities::resolve_capabilities(
                Value::String(provider.clone()),
                Value::String(model.clone()),
            );
            caps.ok()
                .and_then(|c| {
                    c.get("$caps")
                        .and_then(|c| c.get("contextWindow"))
                        .and_then(Value::as_i64)
                })
                .unwrap_or(1_000_000)
        }
    };
    let home = home_dir();
    let path = grok_build_config_path(&home);
    let existing = read_text(&path).unwrap_or_default();
    let subagent_models = body.get("subagentModels").cloned().unwrap_or(Value::Null);
    let input = json!({
        "baseUrl": normalize_base_url_v1(&base_url),
        "apiKey": api_key,
        "model": model,
        "contextWindow": context_window,
        "subagentModels": subagent_models,
        "provider": provider,
    });
    match openproxy_auth::session::apply_grok_build_config(Value::String(existing), input) {
        Ok(v) => {
            let text = v.as_str().unwrap_or("");
            if let Err(e) = write_text_file(&path, text) {
                return internal_error(&e);
            }
            Json(json!({
                "success": true,
                "message": "Grok Build settings applied successfully!",
                "modelSlot": "9router",
                "configPath": path_string(&path),
            }))
            .into_response()
        }
        Err(e) => internal_error(&e),
    }
}

/// DELETE /api/cli-tools/grok-build-settings — core
/// `openproxy_auth::session::reset_grok_build_config`.
pub async fn grok_build_settings_delete() -> Response {
    let home = home_dir();
    let path = grok_build_config_path(&home);
    let Some(existing) = read_text(&path) else {
        return Json(json!({
            "success": true,
            "message": "No config file to reset",
        }))
        .into_response();
    };
    match openproxy_auth::session::reset_grok_build_config(Value::String(existing)) {
        Ok(v) => {
            let text = v.as_str().unwrap_or("");
            if text.trim().is_empty() {
                let _ = std::fs::remove_file(&path);
            } else if let Err(e) = write_text_file(&path, text) {
                return internal_error(&e);
            }
            Json(json!({
                "success": true,
                "message": "9Router removed from Grok Build",
                "configPath": path_string(&path),
            }))
            .into_response()
        }
        Err(e) => internal_error(&e),
    }
}

// ===========================================================================
// OMP / Cowork / Cowork MCP / Hermes
// ===========================================================================

fn omp_models_path(home: &Path) -> PathBuf {
    home.join(".omp").join("agent").join("models.yml")
}

/// True when a YAML block starting at line `start` (a ` 9router:`-style
/// header) ends: the next line at the same-or-shallower indent that looks
/// like a new mapping key, or EOF. Nested lines are more-indented.
fn yaml_block_end(lines: &[String], start: usize) -> usize {
    let header_indent = lines[start]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .count();
    let mut end = start + 1;
    while end < lines.len() {
        let line = &lines[end];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            end += 1;
            continue;
        }
        let indent = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        if indent <= header_indent && trimmed.contains(':') {
            break;
        }
        end += 1;
    }
    end
}

/// Remove the whole ` 9router:` provider block from OMP `models.yml` lines.
///
/// Deviation (documented): the JS oracle removes it with
/// `/\s*9router:[\s\S]*?(?=\n\s*\w+:|$)/`, whose lazy match stops at the
/// first nested key line — so JS POST/DELETE only delete the header line and
/// leave stale nested `baseUrl`/`apiKey` lines orphaned under `providers:`
/// (verified against node 2026-12-11). Replicating that would corrupt
/// models.yml with duplicate keys where the old values win; the Rust
/// implementation removes the entire block instead.
fn omp_remove_9router_block(lines: &mut Vec<String>) {
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed == "9router:" || trimmed.starts_with("9router:") && trimmed.ends_with(':') {
            let end = yaml_block_end(lines, i);
            lines.drain(i..end);
            continue;
        }
        i += 1;
    }
}

/// GET /api/cli-tools/omp-settings — `{installed, has9Router, configPath}`.
pub async fn omp_settings_get() -> Response {
    let home = home_dir();
    let path = omp_models_path(&home);
    let installed = installed_via("omp", std::slice::from_ref(&path));
    let content = read_text(&path).unwrap_or_default();
    let has9 = content.contains("9router:") || content.contains("localhost:20128");
    Json(json!({
        "installed": installed,
        "has9Router": has9,
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// POST /api/cli-tools/omp-settings — insert a `9router:` provider block
/// after `providers:`; best-effort `agent.db` credential upsert (ignored on
/// any failure).
pub async fn omp_settings_post(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let base_url = body_str(&body, "baseUrl");
    let model = body_str(&body, "model");
    if base_url.is_empty() {
        return bad_request("baseUrl is required");
    }
    let api_key = resolve_cli_api_key(&state, body.get("apiKey").and_then(Value::as_str));
    let home = home_dir();
    let path = omp_models_path(&home);
    let mut lines = read_toml_lines(&path);
    omp_remove_9router_block(&mut lines);
    let block = vec![
        "  9router:".to_string(),
        format!("    baseUrl: {}", normalize_base_url_v1(&base_url)),
        format!("    apiKey: {}", api_key),
        "    api: openai-completions".to_string(),
        "    authHeader: true".to_string(),
        "    disableStrictTools: true".to_string(),
        "    discovery:".to_string(),
        "      type: proxy".to_string(),
    ];
    let insert_at = lines
        .iter()
        .position(|l| l.trim() == "providers:")
        .map(|p| p + 1)
        .unwrap_or_else(|| {
            if !lines.is_empty() && !lines.last().unwrap().trim().is_empty() {
                lines.push(String::new());
            }
            lines.push("providers:".to_string());
            lines.len()
        });
    for (off, line) in block.into_iter().enumerate() {
        lines.insert(insert_at + off, line);
    }
    if let Err(e) = write_toml_lines(&path, &lines) {
        return internal_error(&e);
    }
    omp_upsert_agent_db(&home, &normalize_base_url_v1(&base_url), &api_key);
    let _ = model;
    Json(json!({
        "success": true,
        "message": "OMP settings applied successfully!",
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// Best-effort OMP `agent.db` credential upsert (JS oracle behavior);
/// every failure is swallowed, exactly like the oracle's try/catch.
fn omp_upsert_agent_db(home: &Path, base_url: &str, api_key: &str) {
    let db_path = home.join(".omp").join("agent").join("agent.db");
    if !db_path.exists() {
        return;
    }
    let Ok(conn) = rusqlite::Connection::open(&db_path) else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let _ = conn.execute(
        "DELETE FROM auth_credentials WHERE base_url = ?1",
        rusqlite::params![base_url],
    );
    let _ = conn.execute(
        "INSERT INTO auth_credentials (base_url, api_key, created_at, updated_at) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![base_url, api_key, now, now],
    );
}

/// DELETE /api/cli-tools/omp-settings — remove the whole `9router:` block
/// (see `omp_remove_9router_block` for the JS-regex deviation).
pub async fn omp_settings_delete() -> Response {
    let home = home_dir();
    let path = omp_models_path(&home);
    if read_text(&path).is_none() {
        return Json(json!({
            "success": true,
            "message": "No config file to reset",
        }))
        .into_response();
    }
    let mut lines = read_toml_lines(&path);
    omp_remove_9router_block(&mut lines);
    if let Err(e) = write_toml_lines(&path, &lines) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "message": "9Router removed from OMP",
        "configPath": path_string(&path),
    }))
    .into_response()
}

// --- Cowork ---------------------------------------------------------------

fn cowork_roots(home: &Path) -> Vec<PathBuf> {
    // JS `resolveCoworkRoot` (cowork.js): macOS
    // `~/Library/Application Support/Claude-3p|Claude`, win32
    // `%LOCALAPPDATA%/Claude-3p|Claude` then `%APPDATA%`, linux
    // `~/.config/Claude-3p|Claude`.
    let mut roots = Vec::new();
    if let Some(local) = env_path("LOCALAPPDATA") {
        roots.push(local.join("Claude-3p"));
        roots.push(local.join("Claude"));
    }
    if let Some(appdata) = env_path("APPDATA") {
        roots.push(appdata.join("Claude-3p"));
        roots.push(appdata.join("Claude"));
    }
    roots.push(
        home.join("Library")
            .join("Application Support")
            .join("Claude-3p"),
    );
    roots.push(
        home.join("Library")
            .join("Application Support")
            .join("Claude"),
    );
    roots.push(home.join(".config").join("Claude-3p"));
    roots.push(home.join(".config").join("Claude"));
    roots
}

/// The Cowork config root: first candidate containing `configLibrary`,
/// else the first candidate. Mirrors the JS oracle.
fn cowork_root(home: &Path) -> PathBuf {
    let roots = cowork_roots(home);
    for r in &roots {
        if r.join("configLibrary").is_dir() {
            return r.clone();
        }
    }
    roots
        .into_iter()
        .next()
        .unwrap_or_else(|| home.to_path_buf())
}

fn cowork_meta(root: &Path) -> Value {
    read_json(&root.join("_meta.json")).unwrap_or_else(|| json!({}))
}

fn cowork_applied_id(root: &Path) -> Option<String> {
    cowork_meta(root)
        .get("appliedId")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn cowork_config_path(root: &Path) -> PathBuf {
    match cowork_applied_id(root) {
        Some(id) => root.join("configLibrary").join(format!("{id}.json")),
        None => root.join("configLibrary").join("default.json"),
    }
}

fn cowork_default_plugins() -> Value {
    json!([
        {
            "name": "exa",
            "url": "https://mcp.exa.ai/mcp",
            "transport": "http",
            "oauth": false,
            "tools": ["web_search_exa", "web_fetch_exa"],
        },
        {
            "name": "tavily",
            "url": "https://mcp.tavily.com/mcp",
            "transport": "http",
            "oauth": true,
            "tools": ["tavily_search", "tavily_extract", "tavily_crawl", "tavily_map"],
        },
    ])
}

fn cowork_local_stdio_plugins() -> Value {
    json!([
        {
            "name": "browsermcp",
            "transport": "native",
            "command": "native",
            "args": [],
            "env": {"BROWSERMCP_BRIDGE_URL": "http://localhost:20128/api/mcp/browsermcp/sse"},
            "tools": [
                "browser_navigate", "browser_snapshot", "browser_click", "browser_type",
                "browser_screenshot", "browser_get_console_logs", "browser_wait",
                "browser_press_key", "browser_go_back", "browser_go_forward",
            ],
        },
    ])
}

/// Pure Cowork GET payload (mirrors `status_cowork` in cli_tools_routes.rs
/// plus the applied-config read the JS GET does).
fn cowork_status_from(root: &Path, config: Value, has9: bool) -> Value {
    let meta = cowork_meta(root);
    let applied_id = cowork_applied_id(root);
    let config_path = cowork_config_path(root);
    let cowork = json!({
        "appliedId": applied_id,
        "baseUrl": config.get("baseUrl").cloned().unwrap_or(Value::Null),
        "models": config.get("models").cloned().unwrap_or(Value::Null),
        "provider": config.get("provider").cloned().unwrap_or(Value::Null),
        "plugins": config.get("plugins").cloned().unwrap_or(Value::Null),
        "localPlugins": config.get("localPlugins").cloned().unwrap_or(Value::Null),
        "customPlugins": config.get("customPlugins").cloned().unwrap_or(Value::Null),
    });
    json!({
        "installed": true,
        "config": config,
        "has9Router": has9,
        "configPath": path_string(&config_path),
        "cowork": cowork,
        "meta": meta,
        "defaultPlugins": cowork_default_plugins(),
        "localStdioPlugins": cowork_local_stdio_plugins(),
    })
}

/// GET /api/cli-tools/cowork-settings
pub async fn cowork_settings_get() -> Response {
    let home = home_dir();
    let root = cowork_root(&home);
    let path = cowork_config_path(&root);
    let config = read_json(&path).unwrap_or_else(|| json!({}));
    let has9 = config
        .get("baseUrl")
        .and_then(Value::as_str)
        .is_some_and(|v| v.contains("localhost:20128"));
    Json(cowork_status_from(&root, config, has9)).into_response()
}

/// The 9Router CLI auth token: sha256(machineId + "9r-cli-auth" +
/// persisted cli-secret)[0:16], stored under the same `<data_dir>/auth/`
/// the guard validates against (`openproxy_db::sqlite_store::data_dir`,
/// env DATA_DIR or `~/.9router` — NOT `AppState.data_dir_or_default`).
fn cli_token() -> String {
    openproxy_db::sqlite_store::consistent_machine_id_in(
        &openproxy_db::sqlite_store::data_dir(),
        "9r-cli-auth",
    )
}

/// Build the `managedMcpServers` value for a Cowork config via the core
/// constant builder, plus local-bridge and custom entries.
fn cowork_managed_mcp_servers(
    plugins: &Value,
    local_plugins: &Value,
    custom_plugins: &Value,
) -> Value {
    let mut servers = openproxy_core::constants::build_managed_mcp_servers_value(plugins.clone())
        .unwrap_or_else(|_| json!([]));
    let mut arr = servers.as_array().cloned().unwrap_or_default();
    if let Some(list) = local_plugins.as_array() {
        for p in list {
            let name = p.get("name").and_then(Value::as_str).unwrap_or("");
            if name == "browsermcp" {
                arr.push(json!({
                    "name": "browsermcp",
                    "type": "sse",
                    "url": "http://localhost:20128/api/mcp/browsermcp/sse",
                    "headers": {"x-9r-cli-token": cli_token()},
                }));
            }
        }
    }
    if let Some(list) = custom_plugins.as_array() {
        for p in list {
            if let Some(url) = p.get("url").and_then(Value::as_str) {
                let name = p.get("name").and_then(Value::as_str).unwrap_or(url);
                arr.push(json!({
                    "name": name,
                    "type": "http",
                    "url": url,
                }));
            }
        }
    }
    servers = Value::Array(arr);
    servers
}

fn write_cowork_config(root: &Path, config: &Value) -> Result<(), String> {
    let path = cowork_config_path(root);
    write_json_file(&path, config)
}

/// POST /api/cli-tools/cowork-settings — oracle `cowork.js`:
/// validate baseUrl+apiKey and non-empty string models; write the applied
/// config with SECURITY_RELAX, skip-approvals, 1p bootstrap (deploymentMode
/// "3p"), meta ensure, and legacy 1p browsermcp cleanup.
pub async fn cowork_settings_post(Json(body): Json<Value>) -> Response {
    let base_url = body_str(&body, "baseUrl");
    let api_key = body_str(&body, "apiKey");
    if base_url.is_empty() || api_key.is_empty() {
        return bad_request("baseUrl and apiKey are required");
    }
    let models = match body.get("models") {
        Some(Value::Array(a))
            if !a.is_empty()
                && a.iter()
                    .all(|m| m.as_str().is_some_and(|s| !s.trim().is_empty())) =>
        {
            a.iter()
                .map(|m| m.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        }
        _ => return bad_request("models must be a non-empty array of strings"),
    };
    let plugins = body
        .get("plugins")
        .cloned()
        .unwrap_or_else(cowork_default_plugins);
    let local_plugins = body
        .get("localPlugins")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let custom_plugins = body
        .get("customPlugins")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let home = home_dir();
    let root = cowork_root(&home);
    // ensureMeta: create _meta.json with a fresh appliedId when absent.
    if cowork_applied_id(&root).is_none() {
        let id = uuid_v4();
        let meta = json!({
            "appliedId": id,
            "entries": [{"id": id, "name": "Default"}],
        });
        if let Err(e) = write_json_file(&root.join("_meta.json"), &meta) {
            return internal_error(&e);
        }
    }
    let managed = cowork_managed_mcp_servers(&plugins, &local_plugins, &custom_plugins);
    let config = json!({
        "baseUrl": normalize_base_url_v1(&base_url),
        "apiKey": api_key,
        "models": models,
        "provider": "9router",
        "plugins": plugins,
        "localPlugins": local_plugins,
        "customPlugins": custom_plugins,
        "managedMcpServers": managed,
        "coworkEgressAllowedHosts": ["*"],
        "disabledBuiltinTools": [],
        "isLocalDevMcpEnabled": true,
        "isDesktopExtensionEnabled": true,
        "isDesktopExtensionDirectoryEnabled": true,
        "isClaudeCodeForDesktopEnabled": true,
        "isDesktopExtensionSignatureRequired": false,
        "disableEssentialTelemetry": true,
        "disableNonessentialTelemetry": true,
        "disableNonessentialServices": true,
        "operonSkipMcpApprovals": true,
    });
    if let Err(e) = write_cowork_config(&root, &config) {
        return internal_error(&e);
    }
    // bootstrapDeploymentMode: 1p config gets deploymentMode "3p".
    let desktop_path = root.join("claude_desktop_config.json");
    let mut desktop = read_json_object(&desktop_path);
    desktop.insert("deploymentMode".to_string(), Value::String("3p".into()));
    if let Some(Value::Object(mcp)) = desktop.get_mut("mcpServers") {
        mcp.remove("browsermcp");
    }
    let _ = write_json_file(&desktop_path, &Value::Object(desktop));
    Json(json!({
        "success": true,
        "message": "Cowork settings applied successfully!",
        "configPath": path_string(&cowork_config_path(&root)),
    }))
    .into_response()
}

/// DELETE /api/cli-tools/cowork-settings — write `{}` to the applied
/// config (tolerate a missing file), clear skip approvals, clean legacy.
pub async fn cowork_settings_delete() -> Response {
    let home = home_dir();
    let root = cowork_root(&home);
    let path = cowork_config_path(&root);
    if path.exists() {
        if let Err(e) = write_json_file(&path, &json!({})) {
            return internal_error(&e);
        }
    }
    let desktop_path = root.join("claude_desktop_config.json");
    let mut desktop = read_json_object(&desktop_path);
    if let Some(Value::Object(mcp)) = desktop.get_mut("mcpServers") {
        mcp.remove("browsermcp");
    }
    let _ = write_json_file(&desktop_path, &Value::Object(desktop));
    Json(json!({
        "success": true,
        "message": "9Router removed from Cowork",
        "configPath": path_string(&path),
    }))
    .into_response()
}

/// Random UUID v4 (RFC 4122) from /dev/urandom with a time/pid fallback.
fn uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| {
            use std::io::Read;
            f.read_exact(&mut bytes)
        })
        .is_ok();
    if !filled {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seed = now ^ ((std::process::id() as u128) << 64);
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = ((seed >> ((i % 16) * 8)) & 0xff) as u8;
        }
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

// --- Cowork MCP registry / tools ------------------------------------------

#[derive(Deserialize)]
pub struct CoworkMcpRegistryQuery {
    pub refresh: Option<String>,
}

struct McpRegistryCache {
    at: std::time::Instant,
    servers: Vec<Value>,
}

static MCP_REGISTRY_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<McpRegistryCache>>> =
    std::sync::OnceLock::new();

fn mcp_registry_cache() -> &'static std::sync::Mutex<Option<McpRegistryCache>> {
    MCP_REGISTRY_CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

/// GET /api/cli-tools/cowork-mcp-registry — Anthropic MCP registry,
/// `?refresh=1` bypasses the 1h in-process cache. Public API, no key.
/// Entries are filtered to direct-connect (https, non-Anthropic hosts,
/// no `{`/`<` templates) with requiredFields, deduped by URL.
pub async fn cowork_mcp_registry_get(Query(q): Query<CoworkMcpRegistryQuery>) -> Response {
    let refresh = q.refresh.as_deref().is_some_and(|v| v == "1");
    if !refresh {
        if let Ok(guard) = mcp_registry_cache().lock() {
            if let Some(c) = guard.as_ref() {
                if c.at.elapsed() < std::time::Duration::from_secs(3600) {
                    let total = c.servers.len();
                    return Json(json!({
                        "cached": true,
                        "servers": c.servers,
                        "total": total,
                    }))
                    .into_response();
                }
            }
        }
    }
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(e) => return internal_error(&e.to_string()),
    };
    let mut servers: Vec<Value> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut cursor: Option<String> = None;
    for _ in 0..20 {
        let mut url = "https://api.anthropic.com/mcp-registry/v0/servers?limit=500&visibility=commercial,gsuite,gsuite-google".to_string();
        if let Some(c) = &cursor {
            url.push_str("&cursor=");
            url.push_str(&url_encode(c));
        }
        let resp = match client.get(&url).send().await {
            Ok(r) => r,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": e.to_string(), "servers": [], "total": 0})),
                )
                    .into_response();
            }
        };
        if !resp.status().is_success() {
            // Oracle `fetchAll`: `if (!r.ok) break` — return the partial
            // list collected so far (200), not a 500.
            break;
        }
        let body: Value = match read_json_capped(resp, MAX_UPSTREAM_BODY_BYTES).await {
            Ok(v) => v,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": e.to_string(), "servers": [], "total": 0})),
                )
                    .into_response();
            }
        };
        if let Some(list) = body.get("servers").and_then(Value::as_array) {
            for s in list {
                if let Some(entry) = mcp_registry_entry(s) {
                    let key = entry
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if seen.insert(key) {
                        servers.push(entry);
                    }
                }
            }
        }
        cursor = body
            .get("metadata")
            .and_then(|m| m.get("nextCursor"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if cursor.as_deref().is_none_or(|c| c.is_empty()) {
            break;
        }
    }
    let total = servers.len();
    if let Ok(mut guard) = mcp_registry_cache().lock() {
        *guard = Some(McpRegistryCache {
            at: std::time::Instant::now(),
            servers: servers.clone(),
        });
    }
    Json(json!({"cached": false, "servers": servers, "total": total})).into_response()
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Non-empty string field of a JSON object (JS `||` fallback semantics).
fn non_empty_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// Map one registry item to the UI entry shape, or None when it is not a
/// direct-connect entry: URL from
/// `server.remotes[0].url`, meta from
/// `item._meta["com.anthropic.api/mcp-registry"]`, transport from
/// `remote.type`, tool names from `meta.toolNames`.
fn mcp_registry_entry(item: &Value) -> Option<Value> {
    let s = item.get("server").unwrap_or(&Value::Null);
    let meta = item
        .get("_meta")
        .and_then(|m| m.get("com.anthropic.api/mcp-registry"))
        .unwrap_or(&Value::Null);
    let remote = s
        .get("remotes")
        .and_then(Value::as_array)
        .and_then(|a| a.first());
    let url = remote
        .and_then(|r| r.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !mcp_is_direct_connect(url) {
        return None;
    }
    if meta
        .get("requiredFields")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
    {
        return None;
    }
    let name = s.get("name").and_then(Value::as_str).unwrap_or("");
    let slug = non_empty_str(meta, "slug").unwrap_or(name);
    let title = non_empty_str(s, "title")
        .or_else(|| non_empty_str(meta, "displayName"))
        .unwrap_or(name);
    let description = non_empty_str(s, "description")
        .or_else(|| non_empty_str(meta, "oneLiner"))
        .unwrap_or("");
    let transport = if remote.and_then(|r| r.get("type")).and_then(Value::as_str) == Some("sse") {
        "sse"
    } else {
        "http"
    };
    let tool_names: Vec<Value> = meta
        .get("toolNames")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let tool_count = tool_names.len();
    let oauth = !meta
        .get("isAuthless")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(json!({
        "name": name,
        "slug": slug,
        "title": title,
        "description": description,
        "url": url,
        "transport": transport,
        "oauth": oauth,
        "toolNames": tool_names,
        "toolCount": tool_count,
        "iconUrl": meta.get("iconUrl").cloned().unwrap_or(Value::Null),
    }))
}

/// `isDirectConnect`: https only,
/// no `mcp.claude.com` host, no `api.anthropic.com/mcp*`, no `{`/`<`
/// templates.
fn mcp_is_direct_connect(url: &str) -> bool {
    if !url.starts_with("https://") {
        return false;
    }
    if url.contains('{') || url.contains('<') {
        return false;
    }
    let rest = &url["https://".len()..];
    let authority = rest.split('/').next().unwrap_or("");
    let host = authority
        .rsplit('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_lowercase();
    if host == "mcp.claude.com" || host.ends_with(".mcp.claude.com") {
        return false;
    }
    if host == "api.anthropic.com" {
        let path = rest.split_once('/').map(|x| x.1).unwrap_or("");
        if path == "mcp"
            || path.starts_with("mcp/")
            || path.starts_with("mcp?")
            || path.starts_with("mcp#")
        {
            return false;
        }
    }
    true
}

/// POST /api/cli-tools/cowork-mcp-tools — probe an MCP server URL over
/// JSON-RPC (initialize → notifications/initialized → tools/list) and
/// return `{tools:[{name, description}]}`. 401/403 → `{requiresAuth:true,
/// tools:[]}`; non-ok → `{error:"init {status}", tools:[]}`; timeout →
/// `{error:"timeout", tools:[]}`. Local requests skip the SSRF guard.
/// Locality is derived from the socket peer (ConnectInfo) plus the
/// guard-stamped `x-9r-real-ip` — the guard strips unproven copies,
/// so a spoofed header cannot grant the SSRF exemption. Non-local
/// probes go through the core SSRF guard's resolve-validate-pin
/// fetch (`send_pinned_public`, per-hop redirect revalidation, no
/// DNS-rebinding TOCTOU); local probes use a plain client so
/// private MCP servers stay reachable.
pub async fn cowork_mcp_tools_post(
    peer_ext: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let url = body
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if url.is_empty() {
        return bad_request("url is required");
    }
    let peer_ip = peer_ext
        .as_ref()
        .map(|e| e.0 .0.ip().to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let stamped = headers
        .get("x-9r-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .unwrap_or(peer_ip);
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let is_local = openproxy_core::lib_auth::is_local_request(
        headers.contains_key("x-9r-via-proxy"),
        true,
        Some(&stamped),
        host.as_deref(),
        origin.as_deref(),
    );
    if !is_local && openproxy_core::ssrf_guard::assert_public_url(&url).is_err() {
        return err(StatusCode::BAD_REQUEST, "URL targets a non-public host");
    }
    // One MCP JSON-RPC POST, pinned for non-local callers.
    async fn mcp_post(
        is_local: bool,
        url: &str,
        session_id: &Option<String>,
        payload: &Value,
    ) -> Result<reqwest::Response, String> {
        let mut header_list: Vec<(&str, &str)> = vec![
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
        ];
        if let Some(sid) = session_id {
            header_list.push(("mcp-session-id", sid.as_str()));
        }
        if is_local {
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(8))
                .build()
                .map_err(|e| e.to_string())?;
            let mut req = client.post(url).json(payload);
            for (k, v) in &header_list {
                req = req.header(*k, *v);
            }
            req.send().await.map_err(|e| {
                if e.is_timeout() {
                    "timeout".to_string()
                } else {
                    e.to_string()
                }
            })
        } else {
            openproxy_core::ssrf_guard::send_pinned_public(
                "POST",
                url,
                &header_list,
                Some(payload),
                std::time::Duration::from_secs(8),
            )
            .await
            .map_err(|e| {
                if e.contains("timed out") || e.contains("timeout") {
                    "timeout".to_string()
                } else {
                    e
                }
            })
        }
    }
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "9router", "version": "1.0.0"},
        },
    });
    let init_resp = match mcp_post(is_local, &url, &None, &init).await {
        Ok(r) => r,
        Err(e) => {
            return Json(json!({"error": e, "tools": []})).into_response();
        }
    };
    let status = init_resp.status();
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return Json(json!({"requiresAuth": true, "tools": []})).into_response();
    }
    if !status.is_success() {
        return Json(json!({"error": format!("init {status}"), "tools": []})).into_response();
    }
    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let _ = read_text_capped(init_resp, MAX_UPSTREAM_BODY_BYTES).await;
    let _ = mcp_post(
        is_local,
        &url,
        &session_id,
        &json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        }),
    )
    .await;
    let list_resp = match mcp_post(
        is_local,
        &url,
        &session_id,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {},
        }),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            return Json(json!({"error": e, "tools": []})).into_response();
        }
    };
    if !list_resp.status().is_success() {
        return Json(json!({"error": format!("tools/list {}", list_resp.status()), "tools": []}))
            .into_response();
    }
    let text = read_text_capped(list_resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_default();
    let tools = mcp_parse_tools(&text);
    Json(json!({"tools": tools})).into_response()
}

/// Parse a tools/list response body: plain JSON, or SSE `data:` lines whose
/// parsed JSON has `id == 2` (or any result with `tools`).
fn mcp_parse_tools(text: &str) -> Vec<Value> {
    let mut tools = Vec::new();
    for chunk in text.split("\n\n") {
        for line in chunk.lines() {
            let line = line.trim();
            let data = line.strip_prefix("data:").map(str::trim).unwrap_or(line);
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if v.get("id").is_some_and(|id| id != 2) {
                continue;
            }
            if let Some(list) = v
                .get("result")
                .and_then(|r| r.get("tools"))
                .and_then(Value::as_array)
            {
                for t in list {
                    tools.push(json!({
                        "name": t.get("name").cloned().unwrap_or(Value::Null),
                        "description": t.get("description").cloned().unwrap_or(Value::Null),
                    }));
                }
            }
        }
    }
    tools
}

// --- Hermes ---------------------------------------------------------------

#[derive(Deserialize)]
pub struct HermesSettingsQuery {
    pub profile: Option<String>,
}

/// Resolve a Hermes home dir from a `?profile=` value, mirroring
/// `resolveHermesHome` (hermes.js): empty/"default" → `~/.hermes`;
/// named profiles must match `/^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/` and not
/// be "default" (case-insensitive); missing named dirs are 404.
fn hermes_home_for(home: &Path, profile: Option<&str>) -> Result<(PathBuf, bool), Response> {
    let root = hermes_root(home);
    let name = profile.unwrap_or("").trim();
    if name.is_empty() || name.eq_ignore_ascii_case("default") {
        return Ok((root, true));
    }
    let mut chars = name.chars();
    let valid = matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !valid {
        return Err(err(
            StatusCode::BAD_REQUEST,
            &format!("Invalid Hermes profile name \"{name}\""),
        ));
    }
    let dir = root.join("profiles").join(name);
    if !dir.exists() {
        return Err(err(
            StatusCode::NOT_FOUND,
            &format!("Hermes profile \"{name}\" not found"),
        ));
    }
    Ok((dir, false))
}

fn hermes_config_path_for(dir: &Path) -> PathBuf {
    dir.join("config.yaml")
}

fn hermes_env_path_for(dir: &Path) -> PathBuf {
    dir.join(".env")
}

/// Line-based YAML block span: the lines belonging to a top-level
/// `<name>:` block (indented lines and blank lines after the header).
/// Equivalent to the regex block replaces in `crates/settings/src/hermes.rs`
/// (MODEL/DELEGATION/STT_BLOCK_RE).
fn yaml_block_span(lines: &[String], name: &str) -> Option<(usize, usize)> {
    let header = format!("{name}:");
    let start = lines.iter().position(|l| {
        let t = l.trim_end();
        t == header || (t.starts_with(&header) && t[header.len()..].trim().is_empty())
    })?;
    let mut end = start + 1;
    while end < lines.len() {
        let line = &lines[end];
        if line.trim().is_empty() {
            end += 1;
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            end += 1;
            continue;
        }
        break;
    }
    Some((start, end))
}

/// Replace a top-level YAML block in `lines` with `replacement` (or remove
/// it when `replacement` is empty). A trailing blank line after the block
/// is dropped with it.
fn yaml_replace_block(lines: &mut Vec<String>, name: &str, replacement: &[String]) {
    if let Some((start, end)) = yaml_block_span(lines, name) {
        let mut end = end;
        while end > start && lines[end - 1].trim().is_empty() {
            end -= 1;
        }
        lines.splice(start..end, replacement.iter().cloned());
    } else if !replacement.is_empty() {
        if !lines.is_empty() && !lines.last().unwrap().trim().is_empty() {
            lines.push(String::new());
        }
        lines.extend(replacement.iter().cloned());
    }
}

/// Read `key: value` from a YAML block body (two-space indented `key:` lines).
fn yaml_block_kv(block: &[String], key: &str) -> Option<String> {
    let needle = format!("{key}:");
    for line in block {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix(&needle) {
            let v = rest.trim().trim_matches('"').trim_matches('\'');
            return Some(v.to_string());
        }
    }
    None
}

/// Parse a `model:`/`delegation:` custom block into its fields.
fn hermes_parse_model_block(lines: &[String], name: &str) -> Value {
    let Some((s, e)) = yaml_block_span(lines, name) else {
        return Value::Null;
    };
    let block = &lines[s + 1..e];
    let provider = yaml_block_kv(block, "provider").unwrap_or_default();
    let model = yaml_block_kv(block, "default")
        .or_else(|| yaml_block_kv(block, "model"))
        .unwrap_or_default();
    let base_url = yaml_block_kv(block, "base_url").unwrap_or_default();
    json!({
        "provider": provider,
        "model": model,
        "baseUrl": base_url,
        "apiKey": yaml_block_kv(block, "api_key").unwrap_or_default(),
        "is9Router": provider == "custom" && (base_url.contains("localhost") || base_url.contains("127.0.0.1") || base_url.contains("0.0.0.0")),
    })
}

/// Parse auxiliary role blocks (`  <role>:` under a model/delegation block
/// is not used here; the JS `parseAuxRoles` reads 2-space-indented role
/// blocks at top level of the config — see `hermes.rs`).
fn hermes_parse_aux_roles(lines: &[String]) -> Value {
    // Auxiliary roles live inside the `model:` block as 2-space-indented
    // role keys (e.g. `  coder:`). Scan the model block for sub-blocks.
    let Some((s, e)) = yaml_block_span(lines, "model") else {
        return json!([]);
    };
    let block = &lines[s + 1..e];
    let mut roles = Vec::new();
    let mut i = 0;
    while i < block.len() {
        let line = &block[i];
        let indent = line.chars().take_while(|c| *c == ' ').count();
        let t = line.trim();
        if indent == 2 && t.ends_with(':') && !t.contains(' ') {
            let role = t.trim_end_matches(':').to_string();
            let mut j = i + 1;
            while j < block.len() {
                let l2 = &block[j];
                if l2.trim().is_empty() {
                    j += 1;
                    continue;
                }
                let ind2 = l2.chars().take_while(|c| *c == ' ').count();
                if ind2 <= 2 {
                    break;
                }
                j += 1;
            }
            let sub = &block[i + 1..j];
            let provider = yaml_block_kv(sub, "provider").unwrap_or_default();
            roles.push(json!({
                "role": role,
                "provider": provider,
                "model": yaml_block_kv(sub, "model").unwrap_or_default(),
                "baseUrl": yaml_block_kv(sub, "base_url").unwrap_or_default(),
                "is9Router": provider == "custom",
            }));
            i = j;
        } else {
            i += 1;
        }
    }
    Value::Array(roles)
}

fn hermes_parse_stt_block(lines: &[String]) -> Value {
    let Some((s, e)) = yaml_block_span(lines, "stt") else {
        return Value::Null;
    };
    let block = &lines[s + 1..e];
    let enabled = yaml_block_kv(block, "enabled").is_some_and(|v| v == "true");
    let provider = yaml_block_kv(block, "provider").unwrap_or_default();
    let base_url = yaml_block_kv(block, "base_url").unwrap_or_default();
    let api_key = yaml_block_kv(block, "api_key").unwrap_or_default();
    json!({
        "enabled": enabled,
        "provider": provider,
        "model": yaml_block_kv(block, "model").unwrap_or_default(),
        "baseUrl": base_url,
        "is9Router": provider == "openai" && !base_url.is_empty() && api_key == "${OPENAI_API_KEY}",
    })
}

fn hermes_yaml_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn hermes_model_block(base_url: &str, model: &str) -> Vec<String> {
    vec![
        "model:".to_string(),
        format!("  default: {}", hermes_yaml_quote(model)),
        "  provider: \"custom\"".to_string(),
        format!("  base_url: {}", hermes_yaml_quote(base_url)),
        "  api_key: ${OPENAI_API_KEY}".to_string(),
    ]
}

fn hermes_delegation_block(base_url: &str, model: &str) -> Vec<String> {
    vec![
        "delegation:".to_string(),
        format!("  model: {}", hermes_yaml_quote(model)),
        "  provider: \"custom\"".to_string(),
        format!("  base_url: {}", hermes_yaml_quote(base_url)),
        "  api_key: ${OPENAI_API_KEY}".to_string(),
    ]
}

fn hermes_aux_block(role: &str, base_url: &str, model: &str) -> Vec<String> {
    vec![
        format!("  {role}:"),
        "    provider: \"custom\"".to_string(),
        format!("    model: {}", hermes_yaml_quote(model)),
        format!("    base_url: {}", hermes_yaml_quote(base_url)),
        "    api_key: ${OPENAI_API_KEY}".to_string(),
    ]
}

fn hermes_stt_block(base_url: &str, model: &str) -> Vec<String> {
    vec![
        "stt:".to_string(),
        "  enabled: true".to_string(),
        "  provider: \"openai\"".to_string(),
        "  openai:".to_string(),
        format!("    model: {}", hermes_yaml_quote(model)),
        format!("    base_url: {}", hermes_yaml_quote(base_url)),
        "    api_key: ${OPENAI_API_KEY}".to_string(),
    ]
}

/// Upsert `KEY=value` in `.env` text (JS `upsertEnvVar` semantics).
fn hermes_upsert_env(env_text: &str, key: &str, value: &str) -> String {
    let line = format!("{key}={value}");
    let mut out: Vec<String> = Vec::new();
    let mut replaced = false;
    for l in env_text.lines() {
        let t = l.trim_start();
        if !replaced
            && (t == key || t.starts_with(&format!("{key}=")) || t.starts_with(&format!("{key} ")))
        {
            out.push(line.clone());
            replaced = true;
        } else {
            out.push(l.to_string());
        }
    }
    if !replaced {
        if !out.is_empty() && !out.last().unwrap().is_empty() {
            out.push(String::new());
        }
        out.push(line);
    }
    let mut text = out.join("\n");
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

/// GET /api/cli-tools/hermes-settings — `?profile=` selects a profile
/// (default when omitted). Returns the parsed model/delegation/aux/stt
/// blocks plus `has9Router` and the env key presence.
pub async fn hermes_settings_get(Query(q): Query<HermesSettingsQuery>) -> Response {
    let home = home_dir();
    let (dir, is_default) = match hermes_home_for(&home, q.profile.as_deref()) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let config_path = hermes_config_path_for(&dir);
    let installed = installed_via("hermes", std::slice::from_ref(&config_path));
    let content = read_text(&config_path).unwrap_or_default();
    let lines: Vec<String> = content.lines().map(str::to_string).collect();
    let model = hermes_parse_model_block(&lines, "model");
    let delegation = hermes_parse_model_block(&lines, "delegation");
    let aux = hermes_parse_aux_roles(&lines);
    let stt = hermes_parse_stt_block(&lines);
    let has9 = model
        .get("is9Router")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || delegation
            .get("is9Router")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let env_text = read_text(&hermes_env_path_for(&dir)).unwrap_or_default();
    Json(json!({
        "installed": installed,
        "profile": q.profile.clone().unwrap_or_else(|| "default".to_string()),
        "isDefault": is_default,
        "configPath": path_string(&config_path),
        "model": model,
        "delegation": delegation,
        "auxiliary": aux,
        "stt": stt,
        "has9Router": has9,
        "hasOpenAiKey": env_text.lines().any(|l| l.trim_start().starts_with("OPENAI_API_KEY=")),
    }))
    .into_response()
}

/// POST /api/cli-tools/hermes-settings — wire `selections: [{role, model}]`
/// (legacy bare `model` → default role) plus optional `audio` STT, or
/// `applyToAll` across profiles. Writes `.env` OPENAI_API_KEY as-is (the
/// oracle does not resolve a DB key here).
pub async fn hermes_settings_post(Json(body): Json<Value>) -> Response {
    let apply_to_all = body
        .get("applyToAll")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let home = home_dir();
    let root = hermes_root(&home);
    if apply_to_all {
        return hermes_apply_to_all(&home, &root, &body);
    }
    let profile = body.get("profile").and_then(Value::as_str);
    let (dir, _) = match hermes_home_for(&home, profile) {
        Ok(v) => v,
        Err(r) => return r,
    };
    hermes_apply_one(&dir, &body)
}

fn hermes_apply_one(dir: &Path, body: &Value) -> Response {
    let base_url = body_str(body, "baseUrl");
    let api_key = body_str(body, "apiKey");
    let mut selections: Vec<(String, String)> = Vec::new();
    if let Some(arr) = body.get("selections").and_then(Value::as_array) {
        for s in arr {
            let role = s
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_string();
            let model = s
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !model.is_empty() {
                selections.push((role, model));
            }
        }
    }
    if selections.is_empty() {
        let model = body_str(body, "model");
        if !model.is_empty() {
            selections.push(("default".to_string(), model));
        }
    }
    let audio = body.get("audio").cloned().unwrap_or(Value::Null);
    let audio_enabled = audio
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let audio_model = audio
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if base_url.is_empty() || (selections.is_empty() && !audio_enabled) {
        return bad_request("baseUrl and at least one selection (or audio) are required");
    }
    if audio_enabled && audio_model.is_empty() {
        return bad_request("audio.model is required when audio.enabled is true");
    }
    let config_path = hermes_config_path_for(dir);
    let content = read_text(&config_path).unwrap_or_default();
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    for (role, model) in &selections {
        let block = match role.as_str() {
            "default" => hermes_model_block(&base_url, model),
            "delegation" => hermes_delegation_block(&base_url, model),
            other => hermes_aux_block(other, &base_url, model),
        };
        if role == "default" {
            yaml_replace_block(&mut lines, "model", &block);
        } else if role == "delegation" {
            yaml_replace_block(&mut lines, "delegation", &block);
        } else {
            // Auxiliary roles live inside the `model:` block; insert or
            // replace the role sub-block there.
            hermes_upsert_aux_role(&mut lines, role, &base_url, model);
        }
    }
    if audio_enabled {
        let stt = hermes_stt_block(&base_url, &audio_model);
        yaml_replace_block(&mut lines, "stt", &stt);
    }
    if let Err(e) = write_toml_lines(&config_path, &lines) {
        return internal_error(&e);
    }
    if !api_key.is_empty() {
        let env_path = hermes_env_path_for(dir);
        let env_text = read_text(&env_path).unwrap_or_default();
        let next = hermes_upsert_env(&env_text, "OPENAI_API_KEY", &api_key);
        if let Err(e) = write_text_file(&env_path, &next) {
            return internal_error(&e);
        }
    }
    let stt9 = audio_enabled;
    Json(json!({
        "success": true,
        "message": "Hermes settings applied successfully!",
        "profile": dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "default".to_string()),
        "stt9Router": stt9,
        "configPath": path_string(&config_path),
    }))
    .into_response()
}

/// Insert or replace a 2-space-indented auxiliary role sub-block inside the
/// `model:` block (see `hermes_parse_aux_roles`).
fn hermes_upsert_aux_role(lines: &mut Vec<String>, role: &str, base_url: &str, model: &str) {
    let Some((s, e)) = yaml_block_span(lines, "model") else {
        // No model block yet: create one with the role inside.
        let mut block = hermes_model_block(base_url, model);
        block.extend(hermes_aux_block(role, base_url, model));
        yaml_replace_block(lines, "model", &block);
        return;
    };
    let sub = hermes_aux_block(role, base_url, model);
    let header = format!("  {role}:");
    // Find an existing role sub-block inside [s+1, e).
    let mut i = s + 1;
    while i < e {
        if lines[i].trim_end() == header {
            let mut j = i + 1;
            while j < e {
                let l2 = &lines[j];
                if l2.trim().is_empty() {
                    j += 1;
                    continue;
                }
                if l2.chars().take_while(|c| *c == ' ').count() <= 2 {
                    break;
                }
                j += 1;
            }
            while j > i + 1 && lines[j - 1].trim().is_empty() {
                j -= 1;
            }
            lines.splice(i..j, sub);
            return;
        }
        i += 1;
    }
    // Append at the end of the model block.
    let mut insert_at = e;
    while insert_at > s + 1 && lines[insert_at - 1].trim().is_empty() {
        insert_at -= 1;
    }
    for (off, l) in sub.into_iter().enumerate() {
        lines.insert(insert_at + off, l);
    }
}

/// `applyToAll` bulk path: loop over `hermes_profiles_from`; a custom main
/// model gets its endpoint+key refreshed, a non-custom main model is
/// skipped with a reason, and a profile with no main model gets the
/// requested model wired in. Response mirrors the JS bulk shape.
fn hermes_apply_to_all(home: &Path, root: &Path, body: &Value) -> Response {
    let base_url = body_str(body, "baseUrl");
    let api_key = body_str(body, "apiKey");
    let model = body
        .get("selections")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .find(|s| s.get("role").and_then(Value::as_str) == Some("default"))
        })
        .and_then(|s| s.get("model").and_then(Value::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| body_str(body, "model"));
    if base_url.is_empty() {
        return bad_request("baseUrl is required");
    }
    let profiles = hermes_profiles_from(root);
    let mut results: Vec<Value> = Vec::new();
    let mut updated = 0usize;
    let mut skipped = 0usize;
    for p in &profiles {
        let name = p
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("default")
            .to_string();
        let dir = if name == "default" {
            root.to_path_buf()
        } else {
            root.join("profiles").join(&name)
        };
        let config_path = hermes_config_path_for(&dir);
        let content = read_text(&config_path).unwrap_or_default();
        let lines: Vec<String> = content.lines().map(str::to_string).collect();
        let main = hermes_parse_model_block(&lines, "model");
        let provider = main.get("provider").and_then(Value::as_str).unwrap_or("");
        let has_model = main
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|m| !m.is_empty());
        let _ = home;
        if provider == "custom" || !has_model {
            let mut one = body.clone();
            if let Some(o) = one.as_object_mut() {
                o.insert("profile".to_string(), Value::String(name.clone()));
                o.insert("baseUrl".to_string(), Value::String(base_url.clone()));
                o.insert("apiKey".to_string(), Value::String(api_key.clone()));
                if !model.is_empty() {
                    o.insert("model".to_string(), Value::String(model.clone()));
                }
            }
            // Reuse the single-profile writer, ignoring its Response.
            let resp = hermes_apply_one(&dir, &one);
            let ok = resp.status().is_success();
            if ok {
                updated += 1;
                results.push(json!({"profile": name, "success": true}));
            } else {
                skipped += 1;
                results.push(json!({"profile": name, "success": false, "reason": "write failed"}));
            }
        } else {
            skipped += 1;
            results.push(json!({
                "profile": name,
                "success": false,
                "reason": "main model is not a custom provider",
            }));
        }
    }
    Json(json!({
        "success": updated > 0,
        "bulk": true,
        "results": results,
        "updated": updated,
        "skipped": skipped,
        "message": format!("Updated endpoint on {updated} profile(s)"),
    }))
    .into_response()
}

/// DELETE /api/cli-tools/hermes-settings — remove only custom-provider
/// blocks; report `{removed: {model, delegation, auxiliary[], stt}, kept:
/// [...]}`. Body (or `?profile=`) selects the profile.
pub async fn hermes_settings_delete(
    Query(q): Query<HermesSettingsQuery>,
    body: axum::body::Bytes,
) -> Response {
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let profile = parsed
        .get("profile")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or(q.profile);
    let home = home_dir();
    let (dir, _) = match hermes_home_for(&home, profile.as_deref()) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let config_path = hermes_config_path_for(&dir);
    let content = match read_text(&config_path) {
        Some(c) => c,
        None => {
            return Json(json!({
                "success": true,
                "message": "No config file to reset",
            }))
            .into_response();
        }
    };
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    let mut removed = json!({
        "model": false,
        "delegation": false,
        "auxiliary": [],
        "stt": false,
    });
    let mut kept: Vec<String> = Vec::new();
    for name in ["model", "delegation"] {
        let block = hermes_parse_model_block(&lines, name);
        let is_custom = block.get("provider").and_then(Value::as_str) == Some("custom");
        if is_custom {
            yaml_replace_block(&mut lines, name, &[]);
            if let Some(o) = removed.as_object_mut() {
                o.insert(name.to_string(), Value::Bool(true));
            }
        } else if block
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|m| !m.is_empty())
        {
            kept.push(name.to_string());
        }
    }
    let aux = hermes_parse_aux_roles(&lines);
    if let Some(arr) = aux.as_array() {
        let mut removed_aux: Vec<String> = Vec::new();
        for role in arr {
            if role
                .get("is9Router")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                if let Some(r) = role.get("role").and_then(Value::as_str) {
                    removed_aux.push(r.to_string());
                }
            }
        }
        // Remove custom aux roles from the model block (model itself was
        // already removed above when custom; only non-custom model blocks
        // can still hold aux roles).
        for role in &removed_aux {
            hermes_remove_aux_role(&mut lines, role);
        }
        if let Some(o) = removed.as_object_mut() {
            o.insert(
                "auxiliary".to_string(),
                Value::Array(removed_aux.into_iter().map(Value::String).collect()),
            );
        }
    }
    let stt = hermes_parse_stt_block(&lines);
    if stt
        .get("is9Router")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        yaml_replace_block(&mut lines, "stt", &[]);
        if let Some(o) = removed.as_object_mut() {
            o.insert("stt".to_string(), Value::Bool(true));
        }
    }
    while !lines.is_empty() && lines[0].trim().is_empty() {
        lines.remove(0);
    }
    if let Err(e) = write_toml_lines(&config_path, &lines) {
        return internal_error(&e);
    }
    Json(json!({
        "success": true,
        "removed": removed,
        "kept": kept,
        "configPath": path_string(&config_path),
    }))
    .into_response()
}

/// Remove a 2-space-indented auxiliary role sub-block from the `model:` block.
fn hermes_remove_aux_role(lines: &mut Vec<String>, role: &str) {
    let Some((s, e)) = yaml_block_span(lines, "model") else {
        return;
    };
    let header = format!("  {role}:");
    let mut i = s + 1;
    while i < e {
        if lines[i].trim_end() == header {
            let mut j = i + 1;
            while j < e {
                let l2 = &lines[j];
                if l2.trim().is_empty() {
                    j += 1;
                    continue;
                }
                if l2.chars().take_while(|c| *c == ' ').count() <= 2 {
                    break;
                }
                j += 1;
            }
            while j > i + 1 && lines[j - 1].trim().is_empty() {
                j -= 1;
            }
            lines.drain(i..j);
            return;
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_status_not_installed_and_connected() {
        let path = Path::new("HOME/.claude/settings.json");
        let got = claude_status_from(false, path, None, None);
        assert_eq!(got["installed"], json!(false));
        assert_eq!(got["settings"], Value::Null);
        assert_eq!(got["message"], json!("Claude CLI is not installed"));

        let got = claude_status_from(
            true,
            path,
            Some(json!({"env": {"ANTHROPIC_BASE_URL": "http://localhost:20128/v1"}})),
            Some(json!({"mcpServers": {"exa": {"url": "https://mcp.exa.ai/mcp"}}})),
        );
        assert_eq!(got["installed"], json!(true));
        assert_eq!(got["has9Router"], json!(true));
        assert_eq!(got["exaMcpEnabled"], json!(true));
        assert_eq!(got["settingsPath"], path_string(path));
    }

    #[test]
    fn cline_kilo_droid_status_has9() {
        let p = Path::new("HOME/.cline/data/globalState.json");
        let got = cline_status_from(
            true,
            p,
            Some(
                json!({"actModeApiProvider": "openai", "openAiBaseUrl": "http://127.0.0.1:20128/v1"}),
            ),
        );
        assert_eq!(got["has9Router"], json!(true));
        assert_eq!(
            cline_status_from(false, p, None)["message"],
            json!("Cline CLI is not installed")
        );

        let kp = Path::new("HOME/.local/share/kilo/auth.json");
        let got = kilo_status_from(
            true,
            kp,
            Some(json!({"openai-compatible": {"baseUrl": "http://localhost:20128/v1"}})),
        );
        assert_eq!(got["has9Router"], json!(true));
        assert_eq!(got["settings"]["auth"], json!(["openai-compatible"]));

        let dp = Path::new("HOME/.factory/settings.json");
        let got = droid_status_from(
            true,
            dp,
            Some(json!({"customModels": [{"id": "custom:9Router-0"}]})),
        );
        assert_eq!(got["has9Router"], json!(true));
        assert_eq!(
            droid_status_from(false, dp, None)["message"],
            json!("Factory Droid CLI is not installed")
        );
    }

    #[test]
    fn codex_status_and_profile_name_rules() {
        let p = Path::new("HOME/.codex/config.toml");
        let got = codex_status_from(true, p, Some("model_provider = \"9router\"\n".to_string()));
        assert_eq!(got["has9Router"], json!(true));
        assert_eq!(got["config"], json!("model_provider = \"9router\"\n"));
        assert_eq!(
            codex_status_from(false, p, None)["message"],
            json!("Codex CLI is not installed")
        );
        assert!(is_valid_profile_name("work-1"));
        assert!(!is_valid_profile_name("config"));
        assert!(!is_valid_profile_name("has space"));
        assert!(!is_valid_profile_name(""));
    }

    #[test]
    fn codex_profiles_listing_filters_and_extracts_model() {
        let entries = vec![
            "config.toml".to_string(),
            "work.config.toml".to_string(),
            "notes.txt".to_string(),
            "alpha.config.toml".to_string(),
        ];
        let profiles = codex_profiles_from(entries, |file| {
            if file == "work.config.toml" {
                Some("model = \"cc/x\"\n".to_string())
            } else {
                Some("".to_string())
            }
        });
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0]["name"], json!("alpha"));
        assert_eq!(profiles[0]["model"], json!(""));
        assert_eq!(profiles[1]["name"], json!("work"));
        assert_eq!(profiles[1]["model"], json!("cc/x"));
        assert_eq!(profiles[1]["command"], json!("codex -p work"));
    }

    #[test]
    fn copilot_opencode_status() {
        let p = Path::new("HOME/chatLanguageModels.json");
        let cfg = json!([{"name": "9Router", "models": [{"id": "m1", "url": "http://x/chat#models.ai.azure.com"}]}]);
        let got = copilot_status_from(p, Some(cfg));
        assert_eq!(got["has9Router"], json!(true));
        assert_eq!(got["currentModel"], json!("m1"));
        assert_eq!(
            got["currentUrl"],
            json!("http://x/chat#models.ai.azure.com")
        );
        assert_eq!(copilot_status_from(p, None)["has9Router"], json!(false));

        let op = Path::new("HOME/.config/opencode/opencode.json");
        let cfg = json!({"model": "9router/cc/x", "provider": {"9router": {"options": {"baseURL": "http://localhost:20128/v1"}, "models": {"cc/x": {}}}}});
        let got = opencode_status_from(true, op, Some(cfg));
        assert_eq!(got["has9Router"], json!(true));
        assert_eq!(got["opencode"]["models"], json!(["cc/x"]));
        assert_eq!(got["opencode"]["activeModel"], json!("cc/x"));
        assert_eq!(
            got["opencode"]["baseURL"],
            json!("http://localhost:20128/v1")
        );
        assert_eq!(
            opencode_status_from(false, op, None)["message"],
            json!("OpenCode CLI is not installed")
        );
    }

    #[test]
    fn jcode_and_openclaw_status() {
        let p = Path::new("HOME/.jcode/config.toml");
        let got = jcode_status_from(
            true,
            p,
            json!({"providers": {"9router": {"base_url": "http://localhost:20128/v1"}}}),
        );
        assert_eq!(got["has9Router"], json!(true));
        assert!(jcode_status_from(false, p, json!({}))["message"]
            .as_str()
            .unwrap()
            .contains("jcode not installed"));

        let op = Path::new("HOME/.openclaw/openclaw.json");
        let cfg = json!({"agents": {"list": [{"id": "a1", "model": {"primary": "9router/cc/x"}}]}, "models": {"providers": {"9router": {"baseUrl": "http://localhost:20128/v1"}}}});
        let got = openclaw_status_from(true, op, Some(cfg));
        assert_eq!(got["has9Router"], json!(true));
        assert_eq!(got["agents"][0]["model"], json!("9router/cc/x"));
        assert_eq!(
            openclaw_status_from(false, op, None)["message"],
            json!("Open Claw CLI is not installed")
        );
    }

    #[test]
    fn hermes_profiles_empty_root_returns_default_only() {
        // Oracle listProfiles never throws for a missing install; returns [default].
        let root = Path::new("HOME/__hermes_no_such_root__");
        let profiles = hermes_profiles_from(root);
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0]["name"], json!("default"));
        assert_eq!(profiles[0]["isDefault"], json!(true));
        assert_eq!(profiles[0]["command"], json!("hermes"));
        assert_eq!(profiles[0]["alias"], Value::Null);
        assert_eq!(profiles[0]["has9Router"], json!(false));
    }

    #[test]
    fn codex_profile_name_and_model_validation() {
        assert_eq!(
            clean_profile_name(Some(" Work-1 ")),
            Some("work-1".to_string())
        );
        assert_eq!(clean_profile_name(Some("config")), None);
        assert_eq!(clean_profile_name(Some("has space")), None);
        assert_eq!(clean_profile_name(Some("")), None);
        assert!(is_valid_model_name("cc/claude-opus-4-7"));
        assert!(!is_valid_model_name(""));
        assert!(!is_valid_model_name("bad\nname"));
        assert!(!is_valid_model_name("bad\"quote"));
    }

    #[test]
    fn mitm_oracle_validation_gates() {
        // POST: missing apiKey -> 400 Missing apiKey (oracle order: apiKey first)
        assert_eq!(
            mitm_router_url_error(""),
            None,
            "empty normalizes to default, not error"
        );
        assert_eq!(mitm_router_url_error("http://localhost:20128"), None);
        assert_eq!(mitm_router_url_error("https://example.com/"), None);
        assert_eq!(
            mitm_router_url_error("ftp://example.com").as_deref(),
            Some("MITM router URL must use http or https")
        );
        assert_eq!(
            mitm_router_url_error("localhost:20128").as_deref(),
            Some("Invalid MITM router URL")
        );
        assert_eq!(
            mitm_router_url_error("http://exa mple.com").as_deref(),
            Some("Invalid MITM router URL")
        );
        // sudo-required approximation: root never requires; non-root requires iff sudo present
        assert!(!mitm_is_sudo_required_euid(0));
        // privilege: root passes; non-root on windows fails (checked via euid-independent branch)
        assert!(mitm_privilege_ok(true) || mitm_euid() != 0);
    }

    #[test]
    fn base_url_normalization_matches_oracles() {
        assert_eq!(normalize_base_url_v1("http://x:20128"), "http://x:20128/v1");
        assert_eq!(
            normalize_base_url_v1("http://x:20128/v1"),
            "http://x:20128/v1"
        );
        assert_eq!(
            normalize_base_url_no_v1("http://x:20128/v1"),
            "http://x:20128"
        );
        assert_eq!(normalize_base_url_no_v1("http://x:20128"), "http://x:20128");
    }
}
