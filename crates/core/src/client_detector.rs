#![forbid(unsafe_code)]

//! Client/tool detection — `detectClientTool`, `isNativePassthrough`.
//!
//! Real-Rust port of 9router `open-sse/utils/clientDetector.js`, migrated
//! JS wrapper at `js/9router/open-sse/utils/clientDetector.js` (which
//!
//! `detect_client_tool` applies UA / `x-app` / `openai-intent` /
//! `x-initiator` / `originator` / `body.userAgent` heuristics and returns
//! the CLI tool id (or `None`). `is_native_passthrough` looks the tool id
//! up in the `NATIVE_PAIRS` table with JS property-key coercion.
//!
//! The API boundary is plain `serde_json::Value` — headers and body are
//! already-parsed request data. `Option<&Value>` models the JS `undefined`
//! that triggers default parameters / falsy short-circuits; `Some(&Value::Null)`
//! is JS `null` (which throws where the original dereferences it).
//!
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Wire-marker objects unrepresentable.** `$undefined` args map to
//!   `None`; `$utf16`/`$num`/`$bigint`/`$date`/`$map`/`$set`/`$bytes`
//!   markers are seen as ordinary objects (the corpus contains only
//!   `$undefined`, which replays identically).
//! - **Error strings.** JS `TypeError`s surface as `Err(String)` carrying
//!   the bare V8 `error.message` (no `"TypeError: "` prefix — the prefix
//!   Messages for the truthy-non-string `.toLowerCase` and
//!   `provider.startsWith` failures reproduce the port's best-effort V8
//!   text; the corpus records only the two null-dereference errors.
//! - **JS objects with custom `toString`/prototype members.** Plain JSON
//!   objects stringify as `"[object Object]"` and have no prototype
//!   members — matching `NATIVE_PAIRS` proto-hit behavior for the
//!   `__proto__`/`constructor`/… key set.
//! - **`Headers` instances / getter properties.** Real call sites pass
//!   plain objects; accessor side effects are unrepresentable.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/open-sse/utils/clientDetector.js` keep working during the
//! JS→Rust transition. They are slated for deletion — see the feature
//! comment in `Cargo.toml`.

// The real API above is `unsafe`-free at the library level. The
// the scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClientTool {
    /// `body.userAgent === "antigravity"` or UA heuristics.
    Antigravity,
    /// `claude-cli` / `claude-code` UA or `x-app: cli`.
    Claude,
    /// `codex-tui`/`codex-cli`/`codex_cli_rs`/`codex desktop` UA or
    /// `originator` starting `codex_`.
    Codex,
    /// `deepseek-tui` UA.
    DeepseekTui,
    /// `gemini-cli` UA.
    GeminiCli,
    /// GitHub Copilot Chat UA, `openai-intent: conversation-panel`, or
    /// `x-initiator: user`.
    GithubCopilot,
}

impl ClientTool {
    /// The tool id string the JS original returns.
    pub fn as_str(self) -> &'static str {
        match self {
            ClientTool::Antigravity => "antigravity",
            ClientTool::Claude => "claude",
            ClientTool::Codex => "codex",
            ClientTool::DeepseekTui => "deepseek-tui",
            ClientTool::GeminiCli => "gemini-cli",
            ClientTool::GithubCopilot => "github-copilot",
        }
    }
}

/// JS truthiness for plain JSON values: `null`/`false`/`0`/`""` falsy;
/// arrays and objects always truthy (even empty).
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `obj[key]` member read on a plain JSON object; `None` for
/// non-objects and missing keys (JS `undefined`).
fn prop<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    obj.as_object()?.get(key)
}

/// `(v || "").toLowerCase()` for a header slot. Falsy → `""`; a string →
/// lowercased; a truthy non-string → the JS `TypeError` message (bare,
/// without the `"TypeError: "` prefix).
fn lower_header(v: Option<&Value>, expr: &str) -> Result<String, String> {
    let Some(val) = v.filter(|x| js_truthy(x)) else {
        return Ok(String::new());
    };
    match val {
        Value::String(s) => Ok(s.to_lowercase()),
        _ => Err(format!("({expr} || \"\").toLowerCase is not a function")),
    }
}

/// JS `String(v)` for the `clientTool` property-key coercion
/// (ToPropertyKey → ToString for JSON-representable values).
fn to_key_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    to_key_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// `detectClientTool(headers, body)` → `Result<Option<ClientTool>, String>`.
///
/// Port of `detectClientTool` (`open-sse/utils/clientDetector.js`).
/// `None` arguments model JS `undefined` (the `= {}` default applies);
/// `Some(&Value::Null)` models `null`, which throws the same
/// null-dereference `TypeError`s as the original — in source order:
/// `headers` first (`'user-agent'` read), `body` later (`'userAgent'`
/// read, after all header reads).
pub fn detect_client_tool(
    headers: Option<&Value>,
    body: Option<&Value>,
) -> Result<Option<ClientTool>, String> {
    let empty = Value::Object(serde_json::Map::new());
    let headers = headers.unwrap_or(&empty);
    let body = body.unwrap_or(&empty);

    // headers["user-agent"] — the first read; null headers throw here.
    if headers.is_null() {
        return Err("Cannot read properties of null (reading 'user-agent')".to_string());
    }

    let ua = lower_header(prop(headers, "user-agent"), "headers[\"user-agent\"]")?;
    let x_app = lower_header(prop(headers, "x-app"), "headers[\"x-app\"]")?;
    let openai_intent = lower_header(prop(headers, "openai-intent"), "headers[\"openai-intent\"]")?;
    // headers["x-initiator"] || headers["X-Initiator"] — falsy first falls
    // through to the capitalized key.
    let initiator_raw = match prop(headers, "x-initiator") {
        Some(v) if js_truthy(v) => Some(v),
        _ => prop(headers, "X-Initiator"),
    };
    let initiator = lower_header(
        initiator_raw,
        "headers[\"x-initiator\"] || headers[\"X-Initiator\"]",
    )?;
    let originator = lower_header(prop(headers, "originator"), "headers[\"originator\"]")?;

    // body.userAgent — read after all header reads; null body throws here.
    if body.is_null() {
        return Err("Cannot read properties of null (reading 'userAgent')".to_string());
    }
    if prop(body, "userAgent") == Some(&Value::String("antigravity".to_string())) {
        return Ok(Some(ClientTool::Antigravity));
    }

    if ua.contains("githubcopilotchat")
        || openai_intent == "conversation-panel"
        || initiator == "user"
    {
        return Ok(Some(ClientTool::GithubCopilot));
    }
    if ua.contains("claude-cli") || ua.contains("claude-code") || x_app == "cli" {
        return Ok(Some(ClientTool::Claude));
    }
    if ua.contains("gemini-cli") {
        return Ok(Some(ClientTool::GeminiCli));
    }
    if ua.contains("codex-tui")
        || ua.contains("codex-cli")
        || ua.contains("codex_cli_rs")
        || ua.contains("codex desktop")
        || originator.starts_with("codex_")
    {
        return Ok(Some(ClientTool::Codex));
    }
    if ua.contains("deepseek-tui") {
        return Ok(Some(ClientTool::DeepseekTui));
    }
    Ok(None)
}

/// `isNativePassthrough(clientTool, provider)` → `Result<bool, String>`.
///
/// Port of `isNativePassthrough` (`open-sse/utils/clientDetector.js`):
/// falsy `clientTool` → `false`; otherwise the JS property-key coercion is
/// looked up in `NATIVE_PAIRS` (`claude`→`[claude, anthropic]`,
/// `gemini-cli`, `antigravity`, `codex`); `provider` is normalized
/// (`anthropic-compatible*` → `anthropic`) and checked with `startsWith`
/// semantics. `None` arguments model JS `undefined`.
pub fn is_native_passthrough(
    client_tool: Option<&Value>,
    provider: Option<&Value>,
) -> Result<bool, String> {
    let Some(client_tool) = client_tool.filter(|v| js_truthy(v)) else {
        return Ok(false);
    };
    let key = to_key_string(client_tool);
    let native: Option<&'static [&'static str]> = match key.as_str() {
        "claude" => Some(&["claude", "anthropic"]),
        "gemini-cli" => Some(&["gemini-cli"]),
        "antigravity" => Some(&["antigravity"]),
        "codex" => Some(&["codex"]),
        _ => None,
    };
    let Some(list) = native else {
        // Proto-member hits: plain-JSON objects have no prototype members,
        // but these key strings hit `Object.prototype` in JS and produce a
        // truthy non-array → `.includes` TypeError. Reproduced for parity.
        const PROTO_HITS: &[&str] = &[
            "__proto__",
            "constructor",
            "hasOwnProperty",
            "isPrototypeOf",
            "propertyIsEnumerable",
            "toLocaleString",
            "toString",
            "valueOf",
            "__defineGetter__",
            "__defineSetter__",
            "__lookupGetter__",
            "__lookupSetter__",
        ];
        if PROTO_HITS.contains(&key.as_str()) {
            return Err("nativeProviders.includes is not a function".to_string());
        }
        return Ok(false);
    };
    // provider.startsWith("anthropic-compatible") — provider must be a
    // string; null/undefined/non-strings throw in source order.
    let pstr = match provider {
        None => {
            return Err("Cannot read properties of undefined (reading 'startsWith')".to_string());
        }
        Some(Value::Null) => {
            return Err("Cannot read properties of null (reading 'startsWith')".to_string());
        }
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err("provider.startsWith is not a function".to_string()),
    };
    let normalized = if pstr.starts_with("anthropic-compatible") {
        "anthropic"
    } else {
        pstr
    };
    Ok(list.contains(&normalized))
}
