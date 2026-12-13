//! Pure cores ported from `cli/src/cli/commands/show.js`
//! (`parseArgs`, `inspect` record normalisation, `printRecord`
//! text shaping); per-tool config reads (`tool.show()`) stay JS.
//! `mask_key` here mirrors `connect.js:90`
//! (`cli-utils` ports the shared display helper; the CLI's
//! `…`-joined variant is pinned by `show.js` tests).

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

/// `maskKey` (`connect.js:90-93`): falsy or <12 chars → `"****"`,
/// else `first6…last4` (U+2026 between).
pub fn mask_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if key.is_empty() || chars.len() < 12 {
        return "****".to_string();
    }
    let first: String = chars[..6].iter().collect();
    let last: String = chars[chars.len() - 4..].iter().collect();
    format!("{first}\u{2026}{last}")
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// Parsed CLI options (`show.js:29-43`).
#[derive(Debug, Clone, PartialEq)]
pub struct ShowOpts {
    pub tools: Vec<String>,
    pub json: bool,
    pub help: bool,
}

/// `parseArgs` (`show.js:29-43`): `--tools <list>` splits on commas,
/// `--json`/`-h`/`--help` flags, bare args are tool names, any
/// other `-x` throws `Unknown option: {x}`, trailing `--tools`
/// throws `Missing value for --tools`.
pub fn parse_args(argv: &[String]) -> Result<ShowOpts, String> {
    let mut opts = ShowOpts {
        tools: Vec::new(),
        json: false,
        help: false,
    };
    let mut i = 0;
    while i < argv.len() {
        let a = &argv[i];
        if a == "--tools" {
            i += 1;
            let v = argv
                .get(i)
                .ok_or_else(|| "Missing value for --tools".to_string())?;
            for piece in v.split(',') {
                opts.tools.push(piece.to_string());
            }
        } else if a == "--json" {
            opts.json = true;
        } else if a == "-h" || a == "--help" {
            opts.help = true;
        } else if !a.starts_with('-') {
            opts.tools.push(a.clone());
        } else {
            return Err(format!("Unknown option: {a}"));
        }
        i += 1;
    }
    Ok(opts)
}

/// `inspect` record normalisation (`show.js:46-60`) over an
/// already-read `show()` result: `configured` from baseUrl/apiKey/
/// models, key masked, `active` only when boolean. `show_result`
/// is `Err(message)` when the tool read threw.
pub fn inspect_record(
    id: &str,
    name: &str,
    files: &[String],
    show_result: &Result<Value, String>,
) -> Value {
    let mut record = Map::new();
    record.insert("id".into(), json!(id));
    record.insert("name".into(), json!(name));
    record.insert("files".into(), json!(files));
    match show_result {
        Err(e) => {
            record.insert("error".into(), json!(e));
        }
        Ok(s) => {
            let models = s
                .get("models")
                .filter(|m| m.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            let configured = truthy(s.get("baseUrl"))
                || truthy(s.get("apiKey"))
                || models.as_object().is_some_and(|o| !o.is_empty());
            record.insert("configured".into(), Value::Bool(configured));
            record.insert(
                "baseUrl".into(),
                s.get("baseUrl")
                    .cloned()
                    .filter(|v| truthy(Some(v)))
                    .unwrap_or(Value::Null),
            );
            record.insert(
                "apiKey".into(),
                match s.get("apiKey") {
                    Some(v) if truthy(Some(v)) => json!(mask_key(&stringify(v))),
                    _ => Value::Null,
                },
            );
            record.insert("models".into(), models);
            if let Some(Value::Bool(b)) = s.get("active") {
                record.insert("active".into(), Value::Bool(*b));
            }
        }
    }
    Value::Object(record)
}

fn stringify(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// `printRecord` text (`show.js:62-83`): returns the exact lines
/// the JS prints (without trailing newlines).
pub fn print_record(r: &Value) -> Vec<String> {
    let name = r.get("name").and_then(Value::as_str).unwrap_or("");
    if let Some(e) = r.get("error").and_then(Value::as_str) {
        return vec![format!("\u{274c} {name}: {e}")];
    }
    let files: Vec<String> = r
        .get("files")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if r.get("configured") != Some(&Value::Bool(true)) {
        return vec![format!(
            "\u{2022} {name}: not configured for OpenProxy ({})",
            files.first().cloned().unwrap_or_default()
        )];
    }
    let mut lines = Vec::new();
    let inactive = if r.get("active") == Some(&Value::Bool(false)) {
        "  \u{1b}[33m(OpenProxy present but not the active provider)\u{1b}[0m"
    } else {
        ""
    };
    lines.push(format!("\u{2705} {name}{inactive}"));
    lines.push(format!("   File:     {}", files.join(", ")));
    lines.push(format!("   Base URL: {}", str_field(r, "baseUrl")));
    lines.push(format!("   API key:  {}", str_field(r, "apiKey")));
    let models = r.get("models").and_then(Value::as_object);
    match models {
        Some(m) if !m.is_empty() => {
            let width = m.keys().map(|k| k.chars().count()).max().unwrap_or(0);
            lines.push("   Models:".to_string());
            for (k, v) in m {
                lines.push(format!(
                    "     {:<width$}  {}",
                    k,
                    stringify(v),
                    width = width
                ));
            }
        }
        _ => lines
            .push("   Models:   (none set \u{2014} the tool's own default applies)".to_string()),
    }
    lines
}

fn str_field(r: &Value, key: &str) -> String {
    match r.get(key) {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => "(none)".to_string(),
    }
}

/// Exit code (`show.js:98`): 1 when any record errored.
pub fn has_error(records: &[Value]) -> bool {
    records
        .iter()
        .any(|r| r.get("error").is_some_and(truthy_wrap))
}

fn truthy_wrap(v: &Value) -> bool {
    truthy(Some(v))
}

/// HELP text (`show.js:14-27`), tool list interpolated.
pub fn help_text() -> String {
    format!(
        "\nUsage: openproxy show [tool…] [options]\n\nShow the OpenProxy settings each CLI tool on THIS machine is currently using.\nRead-only: reads local config files, contacts no server.\n\n  openproxy show                 # every supported tool\n  openproxy show claude          # one tool\n  openproxy show claude codex    # several (or: --tools claude,codex)\n\nTools: {}, all\n\nOptions:\n  --tools <list>   Comma-separated tools (same as positional names)\n  --json           Machine-readable output (API key still masked)\n  -h, --help       Show this help\n",
        crate::connect::TOOL_IDS.join(", ")
    )
}

fn is_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `readJson` (`connectTools.js:24-32`): missing -> None, parse
/// failure -> `Cannot parse {file}: {msg}`.
fn read_json_file(path: &std::path::Path) -> Result<Option<Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let stripped = crate::connect::strip_trailing_commas(&text);
            serde_json::from_str(&stripped)
                .map(Some)
                .map_err(|e| format!("Cannot parse {}: {e}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Cannot parse {}: {e}", path.display())),
    }
}

/// Tool config paths under `home` (`connectTools.js` `paths()`).
pub fn tool_paths(id: &str, home: &std::path::Path) -> Vec<String> {
    let j = |parts: &[&str]| {
        let mut p = home.to_path_buf();
        for part in parts {
            p.push(part);
        }
        p.display().to_string()
    };
    match id {
        "claude" => vec![j(&[".claude", "settings.json"])],
        "codex" => vec![j(&[".codex", "config.toml"])],
        "opencode" => vec![j(&[".config", "opencode", "opencode.json"])],
        "droid" => vec![j(&[".factory", "settings.json"])],
        "crush" => {
            let base = std::env::var_os("XDG_CONFIG_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| home.join(".config"));
            vec![base.join("crush").join("crush.json").display().to_string()]
        }
        "kilo" => vec![j(&[".local", "share", "kilo", "auth.json"])],
        "cline" => vec![
            j(&[".cline", "data", "globalState.json"]),
            j(&[".cline", "data", "secrets.json"]),
        ],
        "pi" => {
            let agent = home.join(".pi").join("agent").join("models.json");
            let root = home.join(".pi").join("models.json");
            if !agent.exists() && root.exists() {
                vec![root.display().to_string()]
            } else {
                vec![agent.display().to_string()]
            }
        }
        "omp" => vec![j(&[".omp", "agent", "models.yml"])],
        _ => vec![],
    }
}

fn models_obj(pairs: Vec<(&str, Option<String>)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        if let Some(v) = v {
            m.insert(k.to_string(), json!(v));
        }
    }
    Value::Object(m)
}

/// Per-tool `show()` (`connectTools.js`) over real files under
/// `home`. Codex TOML / OMP YAML are read with a minimal
/// section/key scan for exactly the keys `show()` reads (full
/// TOML/YAML parsers are not CLI-crate deps; documented).
pub fn show_tool(id: &str, home: &std::path::Path) -> Result<Value, String> {
    let paths = tool_paths(id, home);
    let first = paths
        .first()
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    match id {
        "claude" => {
            let cfg = read_json_file(&first)?.unwrap_or_else(|| json!({}));
            let env = cfg.get("env").cloned().unwrap_or_else(|| json!({}));
            let mut pairs = vec![("main", is_str(env.get("ANTHROPIC_MODEL")))];
            for m in crate::connect::CLAUDE_MODELS {
                pairs.push((m.flag, is_str(env.get(m.env_key))));
            }
            Ok(json!({
                "baseUrl": env.get("ANTHROPIC_BASE_URL").cloned().unwrap_or(Value::Null),
                "apiKey": env.get("ANTHROPIC_AUTH_TOKEN").cloned().unwrap_or(Value::Null),
                "models": models_obj(pairs),
            }))
        }
        "codex" => {
            let text = match std::fs::read_to_string(&first) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({})),
                Err(e) => return Err(format!("Cannot parse {}: {e}", first.display())),
            };
            let get = |section: &str, key: &str| toml_get(&text, section, key);
            let auth = get("model_providers.9router.http_headers", "Authorization")
                .and_then(|a| a.strip_prefix("Bearer ").map(str::to_string).or(Some(a)));
            Ok(json!({
                "baseUrl": get("model_providers.9router", "base_url"),
                "apiKey": auth,
                "models": models_obj(vec![
                    ("main", get("", "model")),
                    ("subagent", get("agents", "default_subagent_model")),
                ]),
                "active": get("", "model_provider").as_deref() == Some("9router"),
            }))
        }
        "opencode" => {
            let cfg = read_json_file(&first)?.unwrap_or_else(|| json!({}));
            let p = cfg
                .pointer("/provider/9router")
                .cloned()
                .unwrap_or(Value::Null);
            let listed: Vec<String> = p
                .get("models")
                .and_then(Value::as_object)
                .map(|o| o.keys().cloned().collect())
                .unwrap_or_default();
            let main_model = is_str(cfg.get("model"));
            Ok(json!({
                "baseUrl": p.pointer("/options/baseURL").cloned().unwrap_or(Value::Null),
                "apiKey": p.pointer("/options/apiKey").cloned().unwrap_or(Value::Null),
                "models": models_obj(vec![
                    ("main", main_model.clone()),
                    ("explorer", is_str(cfg.pointer("/agent/explorer/model"))),
                    ("available", (!listed.is_empty()).then(|| listed.join(", "))),
                ]),
                "active": main_model.is_some_and(|m| m.starts_with("9router/")),
            }))
        }
        "droid" => {
            let cfg = read_json_file(&first)?.unwrap_or_else(|| json!({}));
            let ours: Vec<Value> = cfg
                .get("customModels")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter(|m| {
                            m.get("id")
                                .and_then(Value::as_str)
                                .is_some_and(|i| i.starts_with("custom:9Router"))
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let first_m = ours.first().cloned().unwrap_or(Value::Null);
            Ok(json!({
                "baseUrl": first_m.get("baseUrl").cloned().unwrap_or(Value::Null),
                "apiKey": first_m.get("apiKey").cloned().unwrap_or(Value::Null),
                "models": if ours.is_empty() { json!({}) } else {
                    models_obj(vec![
                        ("main", is_str(first_m.get("model"))),
                        ("available", (ours.len() > 1).then(|| {
                            ours.iter()
                                .filter_map(|m| m.get("model").and_then(Value::as_str))
                                .collect::<Vec<_>>()
                                .join(", ")
                        })),
                    ])
                },
            }))
        }
        "crush" => {
            let cfg = read_json_file(&first)?.unwrap_or_else(|| json!({}));
            let p = cfg
                .pointer("/providers/9router")
                .cloned()
                .unwrap_or(Value::Null);
            let ids: Vec<String> = p
                .get("models")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|m| is_str(m.get("id"))).collect())
                .unwrap_or_default();
            Ok(json!({
                "baseUrl": p.get("base_url").cloned().unwrap_or(Value::Null),
                "apiKey": p.get("api_key").cloned().unwrap_or(Value::Null),
                "models": models_obj(vec![("main", ids.into_iter().next())]),
            }))
        }
        "kilo" => {
            let cfg = read_json_file(&first)?.unwrap_or_else(|| json!({}));
            let a = cfg.get("openai-compatible").cloned().unwrap_or(Value::Null);
            Ok(json!({
                "baseUrl": a.get("baseUrl").cloned().unwrap_or(Value::Null),
                "apiKey": a.get("apiKey").cloned().unwrap_or(Value::Null),
                "models": models_obj(vec![("main", is_str(a.get("model")))]),
            }))
        }
        "cline" => {
            let st = read_json_file(&first)?.unwrap_or_else(|| json!({}));
            let secrets = paths
                .get(1)
                .map(|p| read_json_file(std::path::Path::new(p)))
                .transpose()?
                .flatten()
                .unwrap_or_else(|| json!({}));
            Ok(json!({
                "baseUrl": st.get("openAiBaseUrl").cloned().unwrap_or(Value::Null),
                "apiKey": secrets.get("openAiApiKey").cloned().unwrap_or(Value::Null),
                "models": models_obj(vec![
                    ("act", is_str(st.get("openAiModelId"))),
                    ("plan", is_str(st.get("planModeOpenAiModelId"))),
                ]),
                "active": st.get("actModeApiProvider").and_then(Value::as_str) == Some("openai"),
            }))
        }
        "pi" => {
            let cfg = read_json_file(&first)?.unwrap_or_else(|| json!({}));
            let p = cfg
                .pointer("/providers/9router")
                .cloned()
                .unwrap_or(Value::Null);
            let ids: Vec<String> = p
                .get("models")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|m| match m {
                            Value::String(s) if !s.is_empty() => Some(s.clone()),
                            _ => is_str(m.get("id")),
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({
                "baseUrl": p.get("baseUrl").cloned().unwrap_or(Value::Null),
                "apiKey": p.get("apiKey").cloned().unwrap_or(Value::Null),
                "models": models_obj(vec![
                    ("main", ids.first().cloned()),
                    ("available", (ids.len() > 1).then(|| ids.join(", "))),
                ]),
            }))
        }
        "omp" => {
            let text = match std::fs::read_to_string(&first) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(json!({"models": {}}));
                }
                Err(e) => return Err(e.to_string()),
            };
            // Minimal YAML scan under providers: > 9router:
            let (base_url, api_key, discovery) = yaml_9router(&text);
            Ok(json!({
                "baseUrl": base_url,
                "apiKey": api_key,
                "models": if discovery.as_deref() == Some("proxy") {
                    json!({"main": "(all server models, via discovery)"})
                } else {
                    json!({})
                },
            }))
        }
        _ => Err(format!("Unknown tool \"{id}\"")),
    }
}

/// Minimal TOML `section.key = "value"` scan (string values only).
fn toml_get(text: &str, section: &str, key: &str) -> Option<String> {
    let mut cur = String::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            cur = t.trim_matches(|c| c == '[' || c == ']').trim().to_string();
            continue;
        }
        if cur == section
            && let Some((k, v)) = t.split_once('=')
            && k.trim() == key
        {
            let v = v.trim().trim_matches('"').trim_matches('\'');
            return (!v.is_empty()).then(|| v.to_string());
        }
    }
    None
}

/// Minimal YAML scan: `providers:` → `9router:` → baseUrl/apiKey/
/// discovery.type (indentation based).
fn yaml_9router(text: &str) -> (Option<String>, Option<String>, Option<String>) {
    let (mut base, mut key, mut disc) = (None, None, None);
    let (mut in_providers, mut in_9r, mut in_disc) = (false, false, false);
    for line in text.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let t = line.trim();
        if indent == 0 {
            in_providers = t == "providers:";
            in_9r = false;
            in_disc = false;
            continue;
        }
        if in_providers && indent <= 2 {
            in_9r = t == "9router:";
            in_disc = false;
            continue;
        }
        if !in_9r {
            continue;
        }
        if t == "discovery:" {
            in_disc = true;
            continue;
        }
        if let Some((k, v)) = t.split_once(':') {
            let v = v.trim().trim_matches('"').trim_matches('\'').to_string();
            match (in_disc, k.trim()) {
                (true, "type") => disc = Some(v),
                (false, "baseUrl") => base = Some(v),
                (false, "apiKey") => key = Some(v),
                _ => {}
            }
            if indent <= 4 && k.trim() != "discovery" {
                in_disc = false;
            }
        }
    }
    (base, key, disc)
}

/// `run(argv)` (`show.js:85-99`) with explicit home seam. Returns
/// the exit code as a JSON number; output appended to `stdout`.
pub fn run_with_home(
    argv: &[String],
    home: &std::path::Path,
    stdout: &mut String,
) -> Result<Value, String> {
    let opts = parse_args(argv)?;
    if opts.help {
        stdout.push_str(&help_text());
        stdout.push('\n');
        return Ok(json!(0));
    }
    let tools = if opts.tools.is_empty() {
        crate::connect::tool_infos()
    } else {
        crate::connect::resolve_tools(&json!(opts.tools))?
    };
    let mut records: Vec<Value> = Vec::new();
    for t in &tools {
        let files = tool_paths(t.id, home);
        let result = show_tool(t.id, home);
        records.push(inspect_record(t.id, t.name, &files, &result));
    }
    if opts.json {
        stdout
            .push_str(&serde_json::to_string_pretty(&records).unwrap_or_else(|_| "[]".to_string()));
        stdout.push('\n');
    } else {
        for (i, r) in records.iter().enumerate() {
            if i > 0 {
                stdout.push('\n');
            }
            for line in print_record(r) {
                stdout.push_str(&line);
                stdout.push('\n');
            }
        }
    }
    Ok(json!(if has_error(&records) { 1 } else { 0 }))
}

/// `run` — real home (`$HOME`).
pub fn run(argv: Value, stdout: &mut String) -> Result<Value, String> {
    let args: Vec<String> = match &argv {
        Value::Array(a) => a
            .iter()
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect(),
        _ => Vec::new(),
    };
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    run_with_home(&args, &home, stdout)
}
