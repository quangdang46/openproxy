// ===== `rust/api-providers` (micro-crate `api-providers`) =====
//! Pure helpers ported from `src/app/api/providers/route.js`
//! (`normalizeProxyConfig`, `normalizeProxyPoolId`); GET/POST
//! handlers need DB. `normalizeProxyPoolId`'s DB lookup
//! (`getProxyPoolById`) is left to the caller: the port splits it
//! into a pure pre-check and a found/not-found verdict.

use openproxy_core::upstream_body::{MAX_UPSTREAM_BODY_BYTES, read_body_capped};
use serde_json::{Map, Value, json};

/// `normalizeProxyConfig(body)`. Returns either
/// `{"error": ...}` or the normalised config object.
pub fn normalize_proxy_config(body: &Value) -> Value {
    let enabled = body.get("connectionProxyEnabled") == Some(&Value::Bool(true));
    let url = body
        .get("connectionProxyUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let no_proxy = body
        .get("connectionNoProxy")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();

    if enabled && url.is_empty() {
        return json!({"error": "Connection proxy URL is required when connection proxy is enabled"});
    }
    json!({
        "connectionProxyEnabled": enabled,
        "connectionProxyUrl": url,
        "connectionNoProxy": no_proxy,
    })
}

/// `normalizeProxyPoolId` sentinels: `undefined`,
/// `null`, `""`, `"__none__"` all normalise to a null pool id.
pub fn proxy_pool_sentinel(id: Option<&Value>) -> Option<Value> {
    match id {
        None | Some(Value::Null) => Some(Value::Null),
        Some(Value::String(s)) if s.is_empty() || s == "__none__" => Some(Value::Null),
        _ => None,
    }
}

/// Pure half of `normalizeProxyPoolId`: trims the
/// id via JS `String()` coercion. `None` means the caller must do
/// the `getProxyPoolById` lookup; whitespace-only trims to null.
pub fn normalize_proxy_pool_id(id: Option<&Value>) -> Option<String> {
    if proxy_pool_sentinel(id).is_some() {
        return None;
    }
    let v = id?;
    let s = match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => return None,
    };
    if s.is_empty() { None } else { Some(s) }
}

/// GET handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/providers_routes.rs implements GET /api/providers against the SQLite store"
)]
pub async fn get() -> Result<Value, String> {
    Err("server-wired: crates/server implements GET /api/providers".into())
}

/// POST handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/providers_routes.rs implements POST /api/providers against the SQLite store"
)]
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements POST /api/providers".into())
}

// ===== `rust/api-providers-client` (micro-crate `api-providers-client`) =====
// Pure helpers ported from
// `src/app/api/providers/client/route.js` (`maskName`, `sanitize`,
// `parsePositiveInt`, `sortConnections`); the GET handler needs DB.
// `isUsageEligible` depends on the
// `USAGE_SUPPORTED_PROVIDERS`/`USAGE_APIKEY_PROVIDERS` tables and
// `isLeaseConnection` (already ported in minimax-code-lease) — the
// lease check is inlined here from `minimaxCodeLease.js:54`.

/// `SAFE_FIELDS`.
pub const SAFE_FIELDS: &[&str] = &[
    "id",
    "provider",
    "authType",
    "name",
    "email",
    "displayName",
    "priority",
    "globalPriority",
    "isActive",
    "defaultModel",
    "testStatus",
    "lastError",
    "lastErrorAt",
    "errorCode",
    "expiresAt",
    "lastUsedAt",
    "consecutiveUseCount",
    "createdAt",
    "updatedAt",
];

/// `SAFE_PSD_FIELDS`.
pub const SAFE_PSD_FIELDS: &[&str] = &[
    "baseUrl",
    "azureEndpoint",
    "deployment",
    "apiVersion",
    "accountId",
    "region",
    "projectId",
    "resourceUrl",
    "proxyPoolId",
    "connectionProxyEnabled",
    "connectionProxyUrl",
    "connectionNoProxy",
    "githubLogin",
    "githubName",
    "githubEmail",
    "githubUserId",
    "username",
    "firstName",
    "lastName",
    "authMethod",
    "authKind",
    "profileArn",
];

/// `maskName(name)`: long names containing a
/// 32+ char `[A-Za-z0-9_-]` run are masked to `first8***`.
pub fn mask_name(name: &Value) -> Value {
    let Some(s) = name.as_str() else {
        return name.clone();
    };
    if s.chars().count() <= 16 {
        return name.clone();
    }
    // Run detection over bytes (the class is ASCII-only).
    let bytes = s.as_bytes();
    let mut run = 0usize;
    let mut found = false;
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
            run += 1;
            if run >= 32 {
                found = true;
                break;
            }
        } else {
            run = 0;
        }
    }
    if found {
        json!(format!("{}***", s.chars().take(8).collect::<String>()))
    } else {
        name.clone()
    }
}

/// `sanitize(c)`: whitelisted fields only, name
/// masked, `providerSpecificData` whitelisted when present.
pub fn sanitize(c: &Value) -> Value {
    let mut safe = Map::new();
    if let Some(obj) = c.as_object() {
        for f in SAFE_FIELDS {
            if let Some(v) = obj.get(*f) {
                safe.insert((*f).to_string(), v.clone());
            }
        }
        if let Some(name) = safe.get("name").cloned() {
            let masked = mask_name(&name);
            safe.insert("name".to_string(), masked);
        }
        if let Some(psd) = obj.get("providerSpecificData") {
            let mut clean = Map::new();
            if let Some(psd_obj) = psd.as_object() {
                for f in SAFE_PSD_FIELDS {
                    if let Some(v) = psd_obj.get(*f) {
                        clean.insert((*f).to_string(), v.clone());
                    }
                }
            }
            safe.insert("providerSpecificData".to_string(), Value::Object(clean));
        }
    }
    Value::Object(safe)
}

/// `isLeaseConnection(credentials)` inlined
/// `authType === "mcode-lease"`.
fn is_lease_connection(c: &Value) -> bool {
    c.get("authType") == Some(&Value::String("mcode-lease".into()))
}

/// `isUsageEligible(connection)` over explicit
/// provider tables (the JS reads `USAGE_SUPPORTED_PROVIDERS` /
/// `USAGE_APIKEY_PROVIDERS`).
pub fn is_usage_eligible(
    connection: &Value,
    supported: &[&str],
    apikey_providers: &[&str],
) -> bool {
    let Some(provider) = connection.get("provider").and_then(Value::as_str) else {
        return false;
    };
    supported.contains(&provider)
        && (connection.get("authType") == Some(&Value::String("oauth".into()))
            || is_lease_connection(connection)
            || apikey_providers.contains(&provider))
}

/// `parsePositiveInt(value, fallback)`:
/// `parseInt(value, 10)`, finite and > 0, else `fallback`.
pub fn parse_positive_int(value: Option<&Value>, fallback: i64) -> i64 {
    let raw = match value {
        None | Some(Value::Null) => return fallback,
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(_) => return fallback,
    };
    parse_int10(&raw).filter(|p| *p > 0).unwrap_or(fallback)
}

/// JS `parseInt(s, 10)`: leading whitespace/sign, digits until the
/// first non-digit; `NaN` when no digits.
pub fn parse_int10(s: &str) -> Option<i64> {
    let t = s.trim_start();
    let (sign, digits) = match t.strip_prefix('-') {
        Some(r) => (-1i64, r),
        None => (1i64, t.strip_prefix('+').unwrap_or(t)),
    };
    let taken: String = digits.chars().take_while(|c| c.is_ascii_digit()).collect();
    if taken.is_empty() {
        return None;
    }
    taken.parse::<i64>().ok().map(|n| sign * n)
}

/// `sortConnections(connections, sort)`: provider
/// order by supported-list index then localeCompare, or priority
/// (`?? MAX_SAFE_INTEGER`) then provider localeCompare. JS sort is
/// stable; `localeCompare` is approximated by code-unit order.
pub fn sort_connections(connections: &[Value], sort: &str, supported: &[&str]) -> Vec<Value> {
    let mut list: Vec<Value> = connections.to_vec();
    sort_connections_in_place(&mut list, sort, supported);
    list
}

/// In-place variant for callers that already own the rows (the
/// `/api/providers/client` handler): avoids deep-cloning every
/// connection just to reorder it.
pub fn sort_connections_in_place(list: &mut [Value], sort: &str, supported: &[&str]) {
    if sort == "provider" {
        list.sort_by(|a, b| {
            let pa = a
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let pb = b
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let ia = supported
                .iter()
                .position(|p| *p == pa)
                .map(|i| i as i64)
                .unwrap_or(-1);
            let ib = supported
                .iter()
                .position(|p| *p == pb)
                .map(|i| i as i64)
                .unwrap_or(-1);
            ia.cmp(&ib).then_with(|| pa.cmp(pb))
        });
    } else {
        list.sort_by(|a, b| {
            let pra = a
                .get("priority")
                .and_then(Value::as_f64)
                .unwrap_or(9_007_199_254_740_992.0);
            let prb = b
                .get("priority")
                .and_then(Value::as_f64)
                .unwrap_or(9_007_199_254_740_992.0);
            pra.partial_cmp(&prb)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    let pa = a
                        .get("provider")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let pb = b
                        .get("provider")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    pa.cmp(pb)
                })
        });
    }
}

// ===== `rust/api-cli-tools` (micro-crate `api-cli-tools`) =====
// Pure half of `resolveCliApiKey`
// (`src/app/api/cli-tools/resolveApiKey.js:25`): the
// caller-key branch. The DB fallback (`getApiKeys`) needs DB.

/// `resolveCliApiKey` caller branch: a non-blank key other than
/// the `"sk_9router"` placeholder wins (trimmed); otherwise the
/// JS side falls back to the first active dashboard key.
pub fn caller_key(caller_key: Option<&str>) -> Option<String> {
    let k = caller_key?;
    let trimmed = k.trim();
    if !trimmed.is_empty() && trimmed != "sk_9router" {
        Some(trimmed.to_string())
    } else {
        None
    }
}

// ===== `rust/api-cli-tools-codewhale-settings` (micro-crate `api-cli-tools-codewhale-settings`) =====
// Pure helpers ported from
// `src/app/api/cli-tools/codewhale-settings/route.js`; route
// handlers need native IO.

/// `has9RouterConfig(content)` — falsy content ->
/// false; else contains the managed-by marker or the local port.
pub fn has_9_router_config(content: &str) -> bool {
    if content.is_empty() {
        return false;
    }
    content.contains("managed by 9Router") || content.contains("localhost:20128")
}

/// Base-URL `/v1` normalisation from the POST handler.
pub fn normalize_base_url_v1(base_url: &str) -> String {
    if base_url.ends_with("/v1") {
        base_url.to_string()
    } else {
        format!("{base_url}/v1")
    }
}

/// GET handler — needs native IO.
#[deprecated(
    note = "server-wired: crates/server/src/cli_tools_routes.rs status_codewhale implements the codewhale settings read"
)]
pub async fn get_codewhale_settings() -> Result<serde_json::Value, String> {
    Err("server-wired: crates/server implements codewhale settings GET".into())
}

/// POST handler — needs native IO.
#[deprecated(
    note = "server-wired: crates/server/src/cli_tools_routes.rs implements codewhale settings write"
)]
pub async fn post_codewhale_settings(
    request: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements codewhale settings POST".into())
}

/// DELETE handler — needs native IO.
#[deprecated(
    note = "server-wired: crates/server/src/cli_tools_routes.rs implements codewhale settings DELETE"
)]
pub async fn delete() -> Result<serde_json::Value, String> {
    Err("server-wired: crates/server implements codewhale settings DELETE".into())
}

// ===== `rust/api-cli-tools-grok-build-settings` (micro-crate `api-cli-tools-grok-build-settings`) =====
// Pure helpers ported from
// `src/app/api/cli-tools/grok-build-settings/route.js` (`:49-74`);
// route handlers need native IO.

/// `has9RouterConfig(settings)`
/// `Boolean(settings?.model?.base_url)`.
pub fn grok_has_9_router_config(settings: &Value) -> bool {
    settings
        .get("model")
        .and_then(|m| m.get("base_url"))
        .is_some_and(|v| {
            !v.is_null()
                && v.as_str().map(|s| !s.is_empty()).unwrap_or(true)
                && v.as_bool().unwrap_or(true)
        })
}

/// Explicit branch of `normalizeContextWindow`: a
/// finite positive `Number(value)` floors; anything else falls back
/// to the capability lookup (JS-side), represented here as `None`.
pub fn explicit_context_window(value: &Value) -> Option<i64> {
    let n = match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }?;
    if n.is_finite() && n > 0.0 {
        Some(n.floor() as i64)
    } else {
        None
    }
}

/// GET handler — needs native IO.
#[deprecated(
    note = "server-wired: crates/server/src/cli_tools_routes.rs status_grok_build implements the grok-build settings read"
)]
pub async fn get_grok_build_settings(stdout: &mut String) -> Result<Value, String> {
    let _ = &stdout;
    Err("server-wired: crates/server implements grok-build settings GET".into())
}

/// POST handler — needs native IO.
#[deprecated(
    note = "server-wired: crates/server/src/cli_tools_routes.rs implements grok-build settings write"
)]
pub async fn post_grok_build_settings(
    request: Value,
    stdout: &mut String,
) -> Result<Value, String> {
    let _ = (&request, &stdout);
    Err("server-wired: crates/server implements grok-build settings POST".into())
}

/// DELETE handler — needs native IO.
#[deprecated(
    note = "server-wired: crates/server/src/cli_tools_routes.rs implements grok-build settings DELETE"
)]
pub async fn delete_grok_build_settings(stdout: &mut String) -> Result<Value, String> {
    let _ = &stdout;
    Err("server-wired: crates/server implements grok-build settings DELETE".into())
}

// `api-cli-tools-codewhale-settings` above (diff was only the route path in
// the doc comment) — reuse `has_9_router_config` / `normalize_base_url_v1`.

// ===== `rust/api-cli-all-statuses` (micro-crate `api-cli-all-statuses`) =====
// Pure core ported from
// `src/app/api/cli-tools/all-statuses/route.js`
// (`STATUS_GETTERS` keys + the `Object.fromEntries` assembly);
// the per-tool GET calls need native IO.

/// `STATUS_GETTERS` keys in declaration order.
pub const STATUS_TOOL_IDS: &[&str] = &[
    "claude",
    "codex",
    "opencode",
    "droid",
    "openclaw",
    "hermes",
    "cowork",
    "cline",
    "kilo",
    "deepseek-tui",
    "jcode",
    "grok-build",
    "devin",
    "pi",
    "omp",
    "crush",
    "forge",
    "smelt",
    "codewhale",
];

/// `Object.fromEntries(entries)`: later values
/// overwrite earlier ones; key order follows first insertion.
pub fn from_entries(entries: &[(String, Value)]) -> Value {
    let mut map = Map::new();
    for (k, v) in entries {
        map.insert(k.clone(), v.clone());
    }
    Value::Object(map)
}

/// Aggregation core: call each
/// STATUS_GETTER, throwing getter -> `null`, `Object.fromEntries`.
/// Injectable getter seam for tests / in-process server wiring.
pub fn get_cli_all_statuses_with<F>(mut getter: F) -> Value
where
    F: FnMut(&str) -> Result<Value, String>,
{
    let entries: Vec<(String, Value)> = STATUS_TOOL_IDS
        .iter()
        .map(|id| {
            let v = getter(id).unwrap_or(Value::Null);
            (id.to_string(), v)
        })
        .collect();
    from_entries(&entries)
}

/// GET handler: aggregate per-tool statuses from a running server
/// (`{base}/api/cli-tools/{tool}-settings`; devin has no settings
/// route in the Rust server, so it nulls like a throwing getter).
/// Base from `OPENPROXY_BASE_URL` else `http://localhost:20128`
/// (oracle default port). Per-tool failure -> null, never Err.
pub async fn get_cli_all_statuses() -> Result<Value, String> {
    let base = std::env::var("OPENPROXY_BASE_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://localhost:20128".to_string());
    get_cli_all_statuses_from_base(&base).await
}

pub async fn get_cli_all_statuses_from_base(base: &str) -> Result<Value, String> {
    let base = base.trim_end_matches('/');
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?;
    let mut entries: Vec<(String, Value)> = Vec::new();
    for id in STATUS_TOOL_IDS {
        let url = format!("{base}/api/cli-tools/{id}-settings");
        let value = match client.get(&url).send().await {
            Ok(r) if r.status().is_success() => {
                match read_body_capped(r, MAX_UPSTREAM_BODY_BYTES).await {
                    Ok(bytes) => openproxy_core::json_depth::parse_guarded_json_slice(&bytes)
                        .unwrap_or(Value::Null),
                    Err(_) => Value::Null,
                }
            }
            _ => Value::Null,
        };
        entries.push((id.to_string(), value));
    }
    Ok(from_entries(&entries))
}
