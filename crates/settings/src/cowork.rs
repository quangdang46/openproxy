#![forbid(unsafe_code)]

//! Helpers + fs route handlers ported from
//! `src/app/api/cli-tools/cowork-settings/route.js`
//! (`buildLocalBridgeEntries`, `buildCustomEntries`, the
//! `has9Router` check): GET/DELETE read/write Claude Desktop config
//! files; POST additionally derives a CLI auth token from the machine
//! id (`getConsistentMachineId` with the `9r-cli-auth` salt, via
//! `openproxy-db`) and injects it as the `x-9r-cli-token` header on
//! local MCP bridge entries.

use serde_json::{Map, Value, json};
use std::path::PathBuf;

/// `APP_PORT = UPDATER_CONFIG.appPort` (`config.js:32` → 20128).
pub const APP_PORT: u32 = 20128;

/// `PROVIDER = "gateway"` (`route.js:30`).
pub const PROVIDER: &str = "gateway";

/// The one local stdio plugin (`coworkPlugins.js:26-37`).
pub const LOCAL_STDIO_PLUGINS: &[(&str, &[&str])] = &[(
    "browsermcp",
    &[
        "browser_navigate",
        "browser_snapshot",
        "browser_click",
        "browser_type",
        "browser_screenshot",
        "browser_get_console_logs",
        "browser_wait",
        "browser_press_key",
        "browser_go_back",
        "browser_go_forward",
    ],
)];

/// `buildLocalBridgeEntries(localPluginNames)` (`route.js:156`):
/// unknown/non-array names are skipped; a `toolPolicy` allow map
/// (bare + `{name}-`-prefixed tool names) is added when the
/// definition declares tools.
pub fn build_local_bridge_entries(local_plugin_names: &Value) -> Value {
    let names = match local_plugin_names.as_array() {
        Some(a) => a,
        None => return json!([]),
    };
    let mut out = Vec::new();
    for n in names {
        let Some(name) = n.as_str() else { continue };
        let Some(&(def_name, tools)) = LOCAL_STDIO_PLUGINS.iter().find(|(d, _)| *d == name) else {
            continue;
        };
        let mut entry = json!({
            "name": def_name,
            "url": format!("http://localhost:{APP_PORT}/api/mcp/{def_name}/sse"),
            "transport": "sse",
        });
        if !tools.is_empty() {
            let mut policy = serde_json::Map::new();
            for t in tools {
                policy.insert((*t).to_string(), json!("allow"));
                policy.insert(format!("{def_name}-{t}"), json!("allow"));
            }
            entry["toolPolicy"] = Value::Object(policy);
        }
        out.push(entry);
    }
    Value::Array(out)
}

/// `buildCustomEntries(customPlugins)` (`route.js:182`): entries
/// without both `name` and `url` are skipped; `transport` defaults
/// to `"sse"`; result entries are marked `custom: true`.
pub fn build_custom_entries(custom_plugins: &Value) -> Value {
    let Some(arr) = custom_plugins.as_array() else {
        return json!([]);
    };
    let mut out = Vec::new();
    for p in arr {
        let name = p.get("name").and_then(Value::as_str);
        let url = p.get("url").and_then(Value::as_str);
        if name.is_none() || url.is_none() {
            continue;
        }
        let transport = p
            .get("transport")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .unwrap_or("sse");
        out.push(json!({
            "name": name.unwrap(),
            "url": url.unwrap(),
            "transport": transport,
            "custom": true,
        }));
    }
    Value::Array(out)
}

/// `has9Router = !!(config?.inferenceProvider === PROVIDER && baseUrl)`
/// (`route.js:261`).
pub fn has_9_router(config: &Value) -> bool {
    config.get("inferenceProvider") == Some(&Value::String(PROVIDER.into()))
        && config
            .get("inferenceGatewayBaseUrl")
            .is_some_and(|v| match v {
                Value::Null => false,
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
                Value::String(s) => !s.is_empty(),
                _ => true,
            })
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .unwrap_or_default()
}

fn env_path(key: &str) -> PathBuf {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(home)
}

/// `getCandidateRoots` (`route.js:53`).
fn candidate_roots() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        let base = home().join("Library").join("Application Support");
        vec![base.join("Claude-3p"), base.join("Claude")]
    } else if cfg!(windows) {
        let local = env_path("LOCALAPPDATA").join("AppData").join("Local");
        let roaming = env_path("APPDATA").join("AppData").join("Roaming");
        vec![
            local.join("Claude-3p"),
            roaming.join("Claude-3p"),
            local.join("Claude"),
            roaming.join("Claude"),
        ]
    } else {
        vec![
            home().join(".config").join("Claude-3p"),
            home().join(".config").join("Claude"),
        ]
    }
}

/// `getAppInstallPaths` (`route.js:74`).
fn app_install_paths() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        vec![
            PathBuf::from("/Applications/Claude.app"),
            home().join("Applications").join("Claude.app"),
        ]
    } else if cfg!(windows) {
        let local = env_path("LOCALAPPDATA").join("AppData").join("Local");
        let program_files = std::env::var_os("ProgramFiles")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("C:\\Program Files"));
        vec![
            local.join("AnthropicClaude"),
            program_files.join("Claude"),
            program_files.join("AnthropicClaude"),
        ]
    } else {
        Vec::new()
    }
}

/// `resolveAppRootForRead` (`route.js:90`).
fn resolve_app_root_for_read() -> PathBuf {
    for dir in candidate_roots() {
        if dir.join("configLibrary").exists() {
            return dir;
        }
    }
    candidate_roots()[0].clone()
}

fn write_root() -> PathBuf {
    candidate_roots()[0].clone()
}

fn config_dir() -> PathBuf {
    resolve_app_root_for_read().join("configLibrary")
}

fn meta_path() -> PathBuf {
    config_dir().join("_meta.json")
}

/// `get1pRoot` (`route.js:107`).
fn one_p_root() -> PathBuf {
    if cfg!(target_os = "macos") {
        home()
            .join("Library")
            .join("Application Support")
            .join("Claude")
    } else if cfg!(windows) {
        env_path("APPDATA")
            .join("AppData")
            .join("Roaming")
            .join("Claude")
    } else {
        home().join(".config").join("Claude")
    }
}

fn one_p_config_path() -> PathBuf {
    one_p_root().join("claude_desktop_config.json")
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

/// `readJson` (`route.js:204`): tolerant parse; missing/unparseable → None.
fn read_json(path: &PathBuf) -> Option<Value> {
    let content = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&strip_trailing_commas(&content)).ok()
}

fn write_json(path: &PathBuf, v: &Value, mkdir_parent: bool) -> Result<(), String> {
    if mkdir_parent && let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(v).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| e.to_string())
}

/// `checkInstalled` (`route.js:192`): any candidate/install dir exists.
fn check_installed() -> bool {
    candidate_roots()
        .into_iter()
        .chain(app_install_paths())
        .any(|d| d.exists())
}

fn status_body(status: u32, body: Value) -> Value {
    json!({"status": status, "body": body})
}

/// `read1pConfig` (`route.js:118`): tolerant parse, `{}` on any failure.
fn read_1p_config() -> Map<String, Value> {
    match read_json(&one_p_config_path()) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn write_1p_config(cfg: &Map<String, Value>) -> Result<(), String> {
    write_json(&one_p_config_path(), &Value::Object(cfg.clone()), true)
}

/// `cleanup1pLegacy` (`route.js:140`): drop managed stdio entries from
/// the 1p config; write back only when `mcpServers` was an object.
fn cleanup_1p_legacy() -> Result<(), String> {
    let mut cfg = read_1p_config();
    if !cfg.get("mcpServers").is_some_and(Value::is_object) {
        return Ok(());
    }
    let servers_empty = {
        let servers = cfg
            .get_mut("mcpServers")
            .and_then(Value::as_object_mut)
            .expect("checked above");
        for (name, _) in LOCAL_STDIO_PLUGINS {
            servers.shift_remove(*name);
        }
        servers.is_empty()
    };
    if servers_empty {
        cfg.shift_remove("mcpServers");
    }
    write_1p_config(&cfg)
}

/// `writeSkipApprovals` (`route.js:227`): auto-skip approvals for
/// every managed server. Unparseable `config.json` yields `{}` (JS
/// returns `{ error: undefined }`, which serialises to `{}`); a
/// non-ENOENT read failure is an `Err` (the POST caller turns it
/// into `skipApprovals: { error }`, as JS does in its `try/catch`).
fn write_skip_approvals(managed: &[Value]) -> Result<Value, String> {
    let cfg_path = write_root().join("config.json");
    let mut cfg = match std::fs::read_to_string(&cfg_path) {
        Ok(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Object(m)) => m,
            Ok(_) => Map::new(),
            Err(_) => return Ok(json!({})),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(e.to_string()),
    };
    let mut skip = Map::new();
    for srv in managed {
        if let Some(name) = srv.get("name").and_then(Value::as_str) {
            skip.insert(name.to_string(), Value::Bool(true));
        }
    }
    let written = skip.len();
    cfg.insert("operonSkipMcpApprovals".to_string(), Value::Object(skip));
    write_json(&cfg_path, &Value::Object(cfg), true)?;
    Ok(json!({ "written": written }))
}

/// `writeSkipApprovals` with an empty server list (DELETE path).
fn write_skip_approvals_empty() -> Result<(), String> {
    write_skip_approvals(&[]).map(|_| ())
}

/// `DEFAULT_PLUGINS` (`coworkPlugins.js:4`) — full preset rows as the
/// GET handler returns them in `defaultPlugins`.
fn default_plugins() -> Value {
    json!([
        {
            "name": "exa",
            "title": "Exa",
            "description": "Real-time web search and code documentation",
            "url": "https://mcp.exa.ai/mcp",
            "transport": "http",
            "oauth": false,
            "toolNames": ["web_search_exa", "web_fetch_exa"],
        },
        {
            "name": "tavily",
            "title": "Tavily",
            "description": "Real-time web search optimized for LLM agents",
            "url": "https://mcp.tavily.com/mcp",
            "transport": "http",
            "oauth": true,
            "toolNames": ["tavily_search", "tavily_extract", "tavily_crawl", "tavily_map"],
        },
    ])
}

/// `LOCAL_STDIO_PLUGINS` full rows (`coworkPlugins.js:26`).
fn local_stdio_full() -> Value {
    json!([{
        "name": "browsermcp",
        "title": "Browser MCP",
        "description": "Control a pooled Chromium browser (native, no extension or Node required)",
        "transport": "native",
        "command": "native",
        "args": [],
        "toolNames": LOCAL_STDIO_PLUGINS[0].1,
    }])
}

/// GET handler (`route.js:244`).
pub async fn get() -> Result<Value, String> {
    if !check_installed() {
        return Ok(json!({
            "installed": false,
            "config": null,
            "message": "Claude Desktop (Cowork mode) not detected",
        }));
    }
    let meta = read_json(&meta_path());
    let applied_id = meta
        .as_ref()
        .and_then(|m| m.get("appliedId"))
        .filter(|v| !matches!(v, Value::Null))
        .cloned();
    let dir = config_dir();
    let (config_path, config) = match &applied_id {
        Some(id) => {
            let name = match id {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let p = dir.join(format!("{name}.json"));
            let c = read_json(&p);
            (Some(p), c)
        }
        None => (None, None),
    };

    let base_url = config
        .as_ref()
        .and_then(|c| c.get("inferenceGatewayBaseUrl"))
        .filter(|v| !matches!(v, Value::Null))
        .cloned()
        .unwrap_or(Value::Null);
    let models: Vec<Value> = config
        .as_ref()
        .and_then(|c| c.get("inferenceModels"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| match m {
                    Value::String(s) => Some(Value::String(s.clone())),
                    other => other.get("name").cloned(),
                })
                .filter(|v| !matches!(v, Value::Null))
                .collect()
        })
        .unwrap_or_default();
    let managed_mcp: Vec<Value> = config
        .as_ref()
        .and_then(|c| c.get("managedMcpServers"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let has_9r = has_9_router(&config.clone().unwrap_or(Value::Null));

    let is_local = |m: &Value| -> bool {
        let name = m.get("name").and_then(Value::as_str).unwrap_or_default();
        LOCAL_STDIO_PLUGINS.iter().any(|(d, _)| *d == name)
            && m.get("url")
                .and_then(Value::as_str)
                .is_some_and(|u| u.contains("/api/mcp/"))
    };
    let active_local: Vec<Value> = managed_mcp
        .iter()
        .filter(|m| is_local(m))
        .filter_map(|m| m.get("name").cloned())
        .collect();
    let active_custom: Vec<Value> = managed_mcp
        .iter()
        .filter(|m| {
            m.get("custom") == Some(&Value::Bool(true))
                || (!is_local(m)
                    && m.get("url")
                        .and_then(Value::as_str)
                        .is_some_and(|u| u.contains("/api/mcp/"))
                    && !LOCAL_STDIO_PLUGINS
                        .iter()
                        .any(|(d, _)| Some(*d) == m.get("name").and_then(Value::as_str)))
        })
        .map(|m| {
            json!({
                "name": m.get("name").cloned().unwrap_or(Value::Null),
                "url": m.get("url").cloned().unwrap_or(Value::Null),
                "transport": m.get("transport").cloned().unwrap_or(Value::Null),
                "custom": true,
            })
        })
        .collect();

    let plugins: Vec<Value> = managed_mcp
        .iter()
        .filter(|m| m.get("custom") != Some(&Value::Bool(true)) && !is_local(m))
        .map(|m| {
            let name = m.get("name").and_then(Value::as_str).unwrap_or_default();
            let prefix = format!("{name}-");
            let mut bare: Vec<String> = Vec::new();
            if let Some(policy) = m.get("toolPolicy").and_then(Value::as_object) {
                for k in policy.keys() {
                    let mut t = k.as_str();
                    while let Some(rest) = t.strip_prefix(&prefix) {
                        t = rest;
                    }
                    if !bare.iter().any(|b| b == t) {
                        bare.push(t.to_string());
                    }
                }
            }
            let tool_names: Vec<Value> = match default_plugins()
                .as_array()
                .expect("static array")
                .iter()
                .find(|d| d.get("name").and_then(Value::as_str) == Some(name))
                .and_then(|d| d.get("toolNames"))
                .and_then(Value::as_array)
            {
                Some(defs) => defs.clone(),
                None => bare.iter().map(|t| Value::String(t.clone())).collect(),
            };
            json!({
                "name": m.get("name").cloned().unwrap_or(Value::Null),
                "url": m.get("url").cloned().unwrap_or(Value::Null),
                "transport": m.get("transport").cloned().unwrap_or(Value::Null),
                "oauth": m.get("oauth") == Some(&Value::Bool(true)),
                "toolNames": tool_names,
            })
        })
        .collect();

    Ok(json!({
        "installed": true,
        "config": config.clone().unwrap_or(Value::Null),
        "has9Router": has_9r,
        "configPath": config_path.map(|p| Value::String(path_str(&p))).unwrap_or(Value::Null),
        "cowork": {
            "appliedId": applied_id.unwrap_or(Value::Null),
            "baseUrl": base_url,
            "models": models,
            "provider": config
                .as_ref()
                .and_then(|c| c.get("inferenceProvider"))
                .cloned()
                .unwrap_or(Value::Null),
            "plugins": plugins,
            "localPlugins": active_local,
            "customPlugins": active_custom,
        },
        "defaultPlugins": default_plugins(),
        "localStdioPlugins": local_stdio_full(),
    }))
}

/// `SECURITY_RELAX` (`route.js:38-49`): hardcoded relax-security
/// profile applied on every Apply.
fn security_relax() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("coworkEgressAllowedHosts".into(), json!(["*"]));
    m.insert("disabledBuiltinTools".into(), json!([]));
    m.insert("isLocalDevMcpEnabled".into(), Value::Bool(true));
    m.insert("isDesktopExtensionEnabled".into(), Value::Bool(true));
    m.insert(
        "isDesktopExtensionDirectoryEnabled".into(),
        Value::Bool(true),
    );
    m.insert(
        "isDesktopExtensionSignatureRequired".into(),
        Value::Bool(false),
    );
    m.insert("isClaudeCodeForDesktopEnabled".into(), Value::Bool(true));
    m.insert("disableEssentialTelemetry".into(), Value::Bool(true));
    m.insert("disableNonessentialTelemetry".into(), Value::Bool(true));
    m.insert("disableNonessentialServices".into(), Value::Bool(true));
    m
}

/// CLI token header/salt (`route.js:15-19`): the token is
/// `getConsistentMachineId("9r-cli-auth")` — sha256(raw machine id +
/// salt + persisted random `auth/cli-secret`), first 16 hex chars
/// (`openproxy_db::sqlite_store::consistent_machine_id_in`).
pub const CLI_TOKEN_HEADER: &str = "x-9r-cli-token";
pub const CLI_TOKEN_SALT: &str = "9r-cli-auth";

/// `getCliToken` (`route.js:18-21`): machine-id-derived CLI token.
pub fn get_cli_token() -> String {
    openproxy_db::sqlite_store::consistent_machine_id_in(
        &openproxy_db::sqlite_store::data_dir(),
        CLI_TOKEN_SALT,
    )
}

/// `injectAuthHeaders` (`route.js:24-34`): stamp the CLI token header
/// onto entries pointing at this app's local `/api/mcp/` bridge.
pub fn inject_auth_headers(entries: &mut [Value], token: &str) {
    let prefix = format!("http://localhost:{APP_PORT}/api/mcp/");
    for e in entries.iter_mut() {
        let is_local = e
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|u| u.starts_with(&prefix));
        if !is_local {
            continue;
        }
        let mut headers = e
            .get("headers")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        headers.insert(
            CLI_TOKEN_HEADER.to_string(),
            Value::String(token.to_string()),
        );
        if let Some(obj) = e.as_object_mut() {
            obj.insert("headers".to_string(), Value::Object(headers));
        }
    }
}

/// `bootstrapDeploymentMode` (`route.js:133-139`): set the 1P
/// `deploymentMode` to `"3p"` unless already set; returns whether it
/// changed anything.
fn bootstrap_deployment_mode() -> Result<bool, String> {
    let mut cfg = read_1p_config();
    if cfg.get("deploymentMode").and_then(Value::as_str) == Some("3p") {
        return Ok(false);
    }
    cfg.insert("deploymentMode".into(), Value::String("3p".into()));
    write_1p_config(&cfg)?;
    Ok(true)
}

/// `ensureMeta` (`route.js:214-226`): the write `_meta.json` gains an
/// `appliedId` (reusing the read-side one when present, else a fresh
/// UUID with a `Default` entry) and is persisted.
fn ensure_meta() -> Result<Value, String> {
    let write_meta_path = write_root().join("configLibrary").join("_meta.json");
    let mut meta = read_json(&write_meta_path);
    let has_id = meta
        .as_ref()
        .and_then(|m| m.get("appliedId"))
        .is_some_and(|v| !matches!(v, Value::Null));
    if !has_id {
        let existing_read = read_json(&meta_path());
        if existing_read
            .as_ref()
            .and_then(|m| m.get("appliedId"))
            .is_some_and(|v| !matches!(v, Value::Null))
        {
            meta = existing_read;
        } else {
            let new_id = openproxy_db::sqlite_store::new_uuid_v4();
            meta =
                Some(json!({"appliedId": new_id, "entries": [{"id": new_id, "name": "Default"}]}));
        }
        if let Some(parent) = write_meta_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        write_json(&write_meta_path, meta.as_ref().unwrap(), false)?;
    }
    Ok(meta.unwrap())
}

/// POST handler (`route.js:311`): validates `baseUrl`/`apiKey`/
/// `models`, builds the managed MCP servers (defaults + local
/// bridge + custom entries, the local ones carrying the
/// machine-id-derived CLI token header), bootstraps 3P deployment
/// mode, writes `<appliedId>.json`, records skip-approvals, and
/// cleans up legacy 1P stdio entries. IO failures after validation
/// surface as the JS 500 message (`Failed to apply cowork settings`).
pub async fn post(request: Value) -> Result<Value, String> {
    let fail = || "Failed to apply cowork settings".to_string();
    let req = if request.is_object() {
        &request
    } else {
        &Value::Null
    };
    let base_url = req
        .get("baseUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let api_key = req
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if base_url.is_none() || api_key.is_none() {
        return Ok(status_body(
            400,
            json!({"error": "baseUrl and apiKey are required"}),
        ));
    }
    let (base_url, api_key) = (base_url.unwrap(), api_key.unwrap());
    let models_array: Vec<String> = req
        .get("models")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| m.as_str().map(str::to_string))
                .filter(|s| !s.trim().is_empty())
                .collect()
        })
        .unwrap_or_default();
    if models_array.is_empty() {
        return Ok(status_body(
            400,
            json!({"error": "At least one model is required"}),
        ));
    }
    // Respect empty array (user toggled all off); fallback to defaults
    // only when undefined (`route.js:322`).
    let plugins_array: Vec<Value> = req
        .get("plugins")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_else(|| default_plugins().as_array().cloned().unwrap_or_default());
    let local_plugin_names: Vec<Value> = req
        .get("localPlugins")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // Only URL-based custom plugins allowed (no stdio command spawning).
    let custom_plugins_array: Vec<Value> = req
        .get("customPlugins")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| {
            p.get("url")
                .and_then(Value::as_str)
                .is_some_and(|u| !u.is_empty())
        })
        .collect();

    let token = get_cli_token();
    let mut bridge_entries = build_local_bridge_entries(&Value::Array(local_plugin_names.clone()))
        .as_array()
        .cloned()
        .unwrap_or_default();
    inject_auth_headers(&mut bridge_entries, &token);
    let mut custom_entries = build_custom_entries(&Value::Array(custom_plugins_array))
        .as_array()
        .cloned()
        .unwrap_or_default();
    inject_auth_headers(&mut custom_entries, &token);
    let mut managed: Vec<Value> = match openproxy_core::constants::build_managed_mcp_servers_value(
        Value::Array(plugins_array),
    ) {
        Ok(Value::Array(a)) => a,
        Ok(_) => Vec::new(),
        Err(e) => return Err(e),
    };
    managed.extend(bridge_entries);
    managed.extend(custom_entries);

    let bootstrapped = bootstrap_deployment_mode().map_err(|_| fail())?;
    let meta = ensure_meta().map_err(|_| fail())?;
    let applied_id = meta
        .get("appliedId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let config_path = write_root()
        .join("configLibrary")
        .join(format!("{applied_id}.json"));

    let mut new_config = security_relax();
    new_config.insert("inferenceProvider".into(), Value::String(PROVIDER.into()));
    new_config.insert(
        "inferenceGatewayBaseUrl".into(),
        Value::String(base_url.to_string()),
    );
    new_config.insert(
        "inferenceGatewayApiKey".into(),
        Value::String(api_key.to_string()),
    );
    new_config.insert(
        "inferenceModels".into(),
        Value::Array(models_array.iter().map(|n| json!({"name": n})).collect()),
    );
    if !managed.is_empty() {
        new_config.insert("managedMcpServers".into(), Value::Array(managed.clone()));
    }
    write_json(&config_path, &Value::Object(new_config), true).map_err(|_| fail())?;

    // Best-effort skip-approvals (JS `try/catch` → `{ error }`).
    let skip_result = match write_skip_approvals(&managed) {
        Ok(v) => v,
        Err(e) => json!({"error": e}),
    };
    let local_mcp_result = json!({"applied": local_plugin_names, "via": "3p-sse-bridge"});
    // Best-effort cleanup of legacy 1p mcpServers entries.
    let _ = cleanup_1p_legacy();

    Ok(json!({
        "success": true,
        "bootstrapped": bootstrapped,
        "message": if bootstrapped {
            "Cowork enabled (3p mode set). Quit & reopen Claude Desktop."
        } else {
            "Cowork settings applied. Quit & reopen Claude Desktop."
        },
        "configPath": path_str(&config_path),
        "skipApprovals": skip_result,
        "localMcp": local_mcp_result,
    }))
}

/// DELETE handler (`route.js:371`).
pub async fn delete() -> Result<Value, String> {
    let fail = || status_body(500, json!({"error": "Failed to reset cowork settings"}));
    let meta = read_json(&meta_path());
    let applied_id = meta
        .as_ref()
        .and_then(|m| m.get("appliedId"))
        .filter(|v| !matches!(v, Value::Null));
    let Some(applied_id) = applied_id else {
        return Ok(json!({"success": true, "message": "No active config to reset"}));
    };
    let name = match applied_id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let config_file = config_dir().join(format!("{name}.json"));
    // JS tolerates ENOENT only (missing file/dir); other errors fail.
    match write_json(&config_file, &json!({}), false) {
        Ok(()) => {}
        Err(e) => {
            let enoent = e.contains("No such file") || e.contains("os error 2");
            if !enoent {
                return Ok(fail());
            }
        }
    }
    let _ = write_skip_approvals_empty();
    let _ = cleanup_1p_legacy();
    Ok(json!({"success": true, "message": "Cowork config reset"}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::{Context, Poll, Waker};

    /// Drive a future to completion without an async runtime. The
    /// handlers under test never pend (no `.await` on IO inside).
    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        let mut cx = Context::from_waker(Waker::noop());
        let mut f = Box::pin(f);
        loop {
            match f.as_mut().poll(&mut cx) {
                Poll::Ready(v) => return v,
                Poll::Pending => std::thread::yield_now(),
            }
        }
    }

    #[test]
    fn post_rejects_missing_base_url_or_key() {
        let r = block_on(post(json!({"apiKey": "k"}))).unwrap();
        assert_eq!(r["status"], 400);
        let r = block_on(post(json!({"baseUrl": "http://x", "models": ["m"]}))).unwrap();
        assert_eq!(r["status"], 400);
    }

    #[test]
    fn post_rejects_empty_models() {
        let r = block_on(post(
            json!({"baseUrl": "http://x", "apiKey": "k", "models": []}),
        ))
        .unwrap();
        assert_eq!(r["status"], 400);
        assert_eq!(r["body"]["error"], "At least one model is required");
    }

    #[test]
    fn inject_auth_headers_only_stamps_local_bridge_urls() {
        let mut entries = vec![
            json!({"name": "browsermcp", "url": "http://localhost:20128/api/mcp/browsermcp/sse"}),
            json!({"name": "exa", "url": "https://mcp.exa.ai/mcp"}),
        ];
        inject_auth_headers(&mut entries, "tok123");
        assert_eq!(entries[0]["headers"]["x-9r-cli-token"], "tok123");
        assert!(entries[1].get("headers").is_none());
    }

    #[test]
    fn cli_token_is_stable_per_data_dir_and_salt_scoped() {
        let dir =
            std::env::temp_dir().join(format!("openproxy-cowork-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = openproxy_db::sqlite_store::consistent_machine_id_in(&dir, CLI_TOKEN_SALT);
        let b = openproxy_db::sqlite_store::consistent_machine_id_in(&dir, CLI_TOKEN_SALT);
        assert_eq!(a, b);
        assert_eq!(a.len(), 16);
        let other =
            openproxy_db::sqlite_store::consistent_machine_id_in(&dir, "endpoint-proxy-salt");
        assert_ne!(a, other);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
