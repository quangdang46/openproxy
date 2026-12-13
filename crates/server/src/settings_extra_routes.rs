//! `/api/settings/{database,payload-rules,proxy-test,system-prompt}`
//! route handlers.
//!
//! Oracles:
//! - `database` + `proxy-test` port
//!   `js/9router/src/app/api/settings/database/route.js`,
//!   `.../settings/proxy-test/route.js`, and
//!   `js/9router/src/lib/network/proxyTest.js` (+ `exportDb`/`importDb`
//!   in `js/9router/src/lib/db/index.js:73-177`). Export is assembled
//!   from `SqliteStore` read methods; import is transactional via
//!   `SqliteStore::replace_snapshot` (settings payload adapted by
//!   `db_backups_routes::settings_import_to_snapshot`).
//! - `payload-rules` + `system-prompt` have **no JS route oracle**
//!   (no matches under `js/9router/src/app/api/settings/**` or
//!   anywhere in `js/9router/src`). They are implemented to the exact
//!   UI contract in `web/src/components/PayloadRulesPageClient.tsx`
//!   (GET/PUT; `{config, summary}` and `{mode, content, active}`),
//!   persisted as the settings keys `payloadRules` / `systemPrompt`
//!   via `update_settings`. Applying the rules in the chat pipeline
//!   is a follow-up outside this slice.
//!
//! Password re-auth for `database` mirrors `verifyDashboardPassword`
//! (`js/9router/src/lib/auth/dashboardSession.js:77-84`): bcrypt
//! verify against the stored hash, else compare with
//! `INITIAL_PASSWORD` (default `"123456"`). The JS route reads the
//! `x-9r-password` header (GET) / body `password` field (POST) and
//! bypasses on any non-empty `x-9r-cli-token` header
//! (database/route.js:6-12); the OpenProxy UI sends the re-auth
//! password as `x-op-password` (ProfilePageClient.tsx:722,
//! DbBackupsPageClient.tsx:238), so both header names are accepted
//! on GET. The dashboard guard middleware still runs first.

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
};
use serde_json::{json, Map, Value};

use crate::AppState;

const CLI_TOKEN_HEADER: &str = "x-9r-cli-token"; // database/route.js:6
const PASSWORD_HEADER: &str = "x-9r-password"; // database/route.js:7
const PASSWORD_HEADER_UI: &str = "x-op-password"; // OpenProxy UI alias
const DEFAULT_PASSWORD: &str = "123456"; // dashboardSession.js:9

const PAYLOAD_RULES_KEY: &str = "payloadRules";
const SYSTEM_PROMPT_KEY: &str = "systemPrompt";
const PAYLOAD_RULE_BUCKETS: [&str; 4] = ["default", "override", "filter", "defaultRaw"];
const SYSTEM_PROMPT_MODES: [&str; 3] = ["off", "prepend", "override"];

#[allow(dead_code)]
const DEFAULT_TEST_URL: &str = "https://google.com/"; // proxyTest.js:3
const DEFAULT_TIMEOUT_MS: u64 = 8000; // proxyTest.js:4
const MAX_TIMEOUT_MS: u64 = 30000; // proxyTest.js:38

fn err(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn err_msg(status: StatusCode, msg: &str) -> Response {
    err(status, json!({"error": msg}))
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

// ── Dashboard-password re-auth (database route) ─────────────────────────────

/// `isCliRequest(request)` (database/route.js:10-12):
/// `Boolean(headers.get("x-9r-cli-token"))` — any non-empty value.
fn is_cli_request(headers: &HeaderMap) -> bool {
    header_str(headers, CLI_TOKEN_HEADER).is_some_and(|v| !v.is_empty())
}

/// GET password header: oracle `x-9r-password` first, UI `x-op-password`
/// second; empty values count as absent.
fn password_header(headers: &HeaderMap) -> Option<String> {
    header_str(headers, PASSWORD_HEADER)
        .or_else(|| header_str(headers, PASSWORD_HEADER_UI))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `verifyDashboardPassword(password)` (dashboardSession.js:77-84).
fn verify_dashboard_password(settings: &Value, candidate: Option<&str>) -> bool {
    let Some(candidate) = candidate.filter(|s| !s.is_empty()) else {
        return false;
    };
    let stored = settings
        .get("password")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    match stored {
        Some(hash) => openproxy_auth::password::verify_password(candidate, hash),
        None => {
            let initial = std::env::var("INITIAL_PASSWORD")
                .ok()
                .filter(|s| !s.is_empty());
            candidate == initial.as_deref().unwrap_or(DEFAULT_PASSWORD)
        }
    }
}

// ── GET/POST /api/settings/database ─────────────────────────────────────────
//
// GET gates like database/route.js:14-25 (`verifyDashboardPassword` on
// the `x-9r-password` header, CLI-token bypass), then returns the
// `exportDb()` payload (db/index.js:73-96). Any store failure is the
// route's fixed 500 `{"error": "Failed to export database"}`.
// POST mirrors route.js:27-51; import writes via replace_snapshot.

/// kv `(key, value)` pairs → JSON object (the `modelAliases` /
/// `mitmAlias` / `pricing` export loops, db/index.js:90-93).
fn kv_pairs_to_object(pairs: &[(String, Value)]) -> Value {
    let mut obj = Map::new();
    for (k, v) in pairs {
        obj.insert(k.clone(), v.clone());
    }
    Value::Object(obj)
}

/// Pure `exportDb()` assembly (db/index.js:77-88). Row shapes come from
/// the store read methods, which mirror the JS repo mappings.
#[allow(clippy::too_many_arguments)]
fn build_export(
    settings: Value,
    provider_connections: Vec<Value>,
    provider_nodes: Vec<Value>,
    proxy_pools: Vec<Value>,
    api_keys: Vec<Value>,
    combos: Vec<Value>,
    model_aliases: Value,
    custom_models: Vec<Value>,
    mitm_alias: Value,
    pricing: Value,
) -> Value {
    json!({
        "settings": settings,
        "providerConnections": provider_connections,
        "providerNodes": provider_nodes,
        "proxyPools": proxy_pools,
        "apiKeys": api_keys,
        "combos": combos,
        "modelAliases": model_aliases,
        "customModels": custom_models,
        "mitmAlias": mitm_alias,
        "pricing": pricing,
    })
}

fn collect_export(store: &openproxy_db::sqlite_store::SqliteStore) -> Result<Value, String> {
    Ok(build_export(
        // `exportSettings()` = raw stored settings (settingsRepo.js:55-57).
        store.read_raw_settings()?,
        store.get_provider_connections(None, None)?,
        store.get_provider_nodes(None)?,
        store.get_proxy_pools(None, None)?,
        store.get_api_keys()?,
        store.get_combos()?,
        store.get_model_aliases()?,
        store.get_custom_models()?,
        kv_pairs_to_object(&store.kv_get_all("mitmAlias")?),
        kv_pairs_to_object(&store.kv_get_all("pricing")?),
    ))
}

// GET /api/settings/database — export the full DB as JSON.
pub async fn database_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_cli_request(&headers) {
        let settings = match state.store.get_settings() {
            Ok(s) => s,
            Err(_) => {
                return err_msg(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to export database",
                );
            }
        };
        if !verify_dashboard_password(&settings, password_header(&headers).as_deref()) {
            return err_msg(StatusCode::UNAUTHORIZED, "Invalid password"); // route.js:17
        }
    }
    match collect_export(&state.store) {
        Ok(payload) => Json(payload).into_response(),
        Err(_) => err_msg(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to export database",
        ),
    }
}

// POST /api/settings/database — import. Auth + payload validation
// mirror route.js:27-33 and `importDb`'s guard (db/index.js:99-101).
pub async fn database_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    // JS destructures `{ password, ...payload }` (route.js:29); the
    // password field never reaches the import payload.
    let candidate = body
        .get("password")
        .and_then(Value::as_str)
        .map(str::to_string);
    if !is_cli_request(&headers) {
        let settings = match state.store.get_settings() {
            Ok(s) => s,
            Err(_) => {
                return err_msg(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to import database",
                );
            }
        };
        if !verify_dashboard_password(&settings, candidate.as_deref()) {
            return err_msg(StatusCode::UNAUTHORIZED, "Invalid password"); // route.js:31
        }
    }
    if !body.is_object() {
        // `importDb` throws "Invalid database payload" (db/index.js:100);
        // the route maps it to 400 `{error: message}` (route.js:46-48).
        return err_msg(StatusCode::BAD_REQUEST, "Invalid database payload");
    }
    // Strip password (never part of the import payload), then apply the
    // transactional snapshot replace. The settings exportDb payload shape
    // (modelAliases/customModels/mitmAlias/pricing top-level) is adapted
    // into the backup snapshot shape (kv scopes) before replace_snapshot.
    let mut payload = body.clone();
    if let Some(obj) = payload.as_object_mut() {
        obj.remove("password");
    }
    let snapshot = crate::db_backups_routes::settings_import_to_snapshot(&payload);
    // Same integrity gate as db-backups restore/import:
    // replace_snapshot deletes every table and re-inserts whatever
    // buckets are present, so a truncated/corrupt payload (`{}`,
    // missing arrays, duplicate ids/keys/names) would wipe the
    // store and report success. A real exportDb payload always
    // carries settings + all five row arrays.
    if crate::db_backups_routes::validate_snapshot_shape(&snapshot).is_err() {
        return err_msg(StatusCode::BAD_REQUEST, "Invalid database payload");
    }
    match state.store.replace_snapshot(&snapshot) {
        Ok(()) => Json(json!({ "success": true })).into_response(),
        Err(_) => err_msg(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to import database",
        ),
    }
}

// ── GET/PUT /api/settings/payload-rules ─────────────────────────────────────
//
// No JS route oracle; contract is PayloadRulesPageClient.tsx:
// GET -> `{config, summary}`, PUT (body = config object) -> same shape.
// Config buckets: `default`/`override`/`defaultRaw` mutation rules
// (`{models: [{name, protocol?}], params: {...}}`) and `filter` rules
// (`{models, params: string[]}`). Unknown top-level keys round-trip
// untouched (the UI editor is free-form JSON); missing buckets read
// back as `[]`.

/// Stored value → normalized config with all four buckets present.
fn shape_payload_rules(stored: Option<&Value>) -> Value {
    let mut out = Map::new();
    let src = stored.filter(|v| v.is_object());
    for bucket in PAYLOAD_RULE_BUCKETS {
        let arr = src
            .and_then(|o| o.get(bucket))
            .filter(|v| v.is_array())
            .cloned()
            .unwrap_or_else(|| json!([]));
        out.insert(bucket.to_string(), arr);
    }
    if let Some(obj) = src.and_then(Value::as_object) {
        for (k, v) in obj {
            if !PAYLOAD_RULE_BUCKETS.contains(&k.as_str()) {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Object(out)
}

/// `{default, override, filter, defaultRaw}` rule counts (UI summary).
fn summarize_payload_rules(config: &Value) -> Value {
    let count = |bucket: &str| -> u64 {
        config
            .get(bucket)
            .and_then(Value::as_array)
            .map(|a| a.len() as u64)
            .unwrap_or(0)
    };
    json!({
        "default": count("default"),
        "override": count("override"),
        "filter": count("filter"),
        "defaultRaw": count("defaultRaw"),
    })
}

fn validate_rule(bucket: &str, i: usize, rule: &Value) -> Result<(), String> {
    let Some(obj) = rule.as_object() else {
        return Err(format!("payloadRules.{bucket}[{i}] must be an object"));
    };
    if let Some(models) = obj.get("models") {
        let Some(models) = models.as_array() else {
            return Err(format!(
                "payloadRules.{bucket}[{i}].models must be an array"
            ));
        };
        for (j, m) in models.iter().enumerate() {
            let Some(mo) = m.as_object() else {
                return Err(format!(
                    "payloadRules.{bucket}[{i}].models[{j}] must be an object"
                ));
            };
            if let Some(name) = mo.get("name") {
                if !name.is_string() {
                    return Err(format!(
                        "payloadRules.{bucket}[{i}].models[{j}].name must be a string"
                    ));
                }
            }
        }
    }
    if let Some(params) = obj.get("params") {
        if bucket == "filter" {
            if !params.is_array() {
                return Err(format!(
                    "payloadRules.{bucket}[{i}].params must be an array"
                ));
            }
        } else if !params.is_object() {
            return Err(format!(
                "payloadRules.{bucket}[{i}].params must be an object"
            ));
        }
    }
    Ok(())
}

/// PUT body → normalized config (all four buckets present, unknown
/// top-level keys preserved). Err is the 400 `{error}` message.
fn validate_payload_rules(body: &Value) -> Result<Value, String> {
    let Some(obj) = body.as_object() else {
        return Err("payload rules must be a JSON object".to_string());
    };
    let mut out = Map::new();
    for bucket in PAYLOAD_RULE_BUCKETS {
        let rules = match obj.get(bucket) {
            None => Vec::new(),
            Some(Value::Array(a)) => a.clone(),
            Some(_) => return Err(format!("payloadRules.{bucket} must be an array")),
        };
        for (i, rule) in rules.iter().enumerate() {
            validate_rule(bucket, i, rule)?;
        }
        out.insert(bucket.to_string(), Value::Array(rules));
    }
    for (k, v) in obj {
        if !PAYLOAD_RULE_BUCKETS.contains(&k.as_str()) {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(Value::Object(out))
}

// GET /api/settings/payload-rules
pub async fn payload_rules_get(State(state): State<AppState>) -> Response {
    let settings = match state.store.get_settings() {
        Ok(s) => s,
        Err(_) => {
            return err_msg(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch payload rules",
            );
        }
    };
    let config = shape_payload_rules(settings.get(PAYLOAD_RULES_KEY));
    Json(json!({
        "config": config.clone(),
        "summary": summarize_payload_rules(&config),
    }))
    .into_response()
}

// PUT /api/settings/payload-rules — body is the config object itself.
pub async fn payload_rules_put(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let config = match validate_payload_rules(&body) {
        Ok(c) => c,
        Err(e) => return err_msg(StatusCode::BAD_REQUEST, &e),
    };
    match state
        .store
        .update_settings(&json!({ PAYLOAD_RULES_KEY: config.clone() }))
    {
        Ok(_) => Json(json!({
            "config": config.clone(),
            "summary": summarize_payload_rules(&config),
        }))
        .into_response(),
        Err(_) => err_msg(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to save payload rules",
        ),
    }
}

// ── GET/PUT /api/settings/system-prompt ─────────────────────────────────────
//
// No JS route oracle; contract is PayloadRulesPageClient.tsx:
// GET -> `{mode, content, active}`, PUT `{mode, content}` -> same.
// `active` = a mode other than `off` with non-blank content.

fn shape_system_prompt(mode: &str, content: &str) -> Value {
    json!({
        "mode": mode,
        "content": content,
        "active": mode != "off" && !content.trim().is_empty(),
    })
}

/// Stored settings → `(mode, content)`; invalid/missing pieces fall
/// back to `"off"` / `""` (the UI defaults).
fn stored_system_prompt(settings: &Value) -> (String, String) {
    let sp = settings.get(SYSTEM_PROMPT_KEY);
    let mode = sp
        .and_then(|s| s.get("mode"))
        .and_then(Value::as_str)
        .filter(|m| SYSTEM_PROMPT_MODES.contains(m))
        .unwrap_or("off")
        .to_string();
    let content = sp
        .and_then(|s| s.get("content"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    (mode, content)
}

/// PUT body → `(mode, content)`. Err is the 400 `{error}` message.
fn validate_system_prompt(body: &Value) -> Result<(String, String), String> {
    if !body.is_object() {
        return Err("system prompt must be a JSON object".to_string());
    }
    let mode = match body.get("mode") {
        None => "off".to_string(),
        Some(Value::String(s)) if SYSTEM_PROMPT_MODES.contains(&s.as_str()) => s.clone(),
        _ => return Err("Invalid system prompt mode".to_string()),
    };
    let content = match body.get("content") {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        _ => return Err("System prompt content must be a string".to_string()),
    };
    Ok((mode, content))
}

// GET /api/settings/system-prompt
pub async fn system_prompt_get(State(state): State<AppState>) -> Response {
    let settings = match state.store.get_settings() {
        Ok(s) => s,
        Err(_) => {
            return err_msg(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch system prompt",
            );
        }
    };
    let (mode, content) = stored_system_prompt(&settings);
    Json(shape_system_prompt(&mode, &content)).into_response()
}

// PUT /api/settings/system-prompt — body `{mode, content}`.
pub async fn system_prompt_put(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let (mode, content) = match validate_system_prompt(&body) {
        Ok(v) => v,
        Err(e) => return err_msg(StatusCode::BAD_REQUEST, &e),
    };
    let stored = json!({ SYSTEM_PROMPT_KEY: {"mode": mode, "content": content} });
    match state.store.update_settings(&stored) {
        Ok(_) => Json(shape_system_prompt(&mode, &content)).into_response(),
        Err(_) => err_msg(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to save system prompt",
        ),
    }
}

// ── POST /api/settings/proxy-test ───────────────────────────────────────────
//
// Port of proxy-test/route.js + lib/network/proxyTest.js `testProxyUrl`:
// HEAD the test URL (default https://google.com/, 8s default timeout
// clamped to 30s) through the given proxy via reqwest. Route mapping
// (route.js:13-18): ok -> 200 with the full result; not ok -> the
// result's status (500 when unset) with `{ok:false, error}`.

/// JS `String(value).trim()` for the wire values bodies can carry
/// (proxyTest.js:23-26; null/absent -> "").
#[allow(dead_code)]
fn js_string_trim(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string().trim().to_string(),
    }
}

/// JS `Number(value)` for the scalar shapes in a JSON body.
fn js_number(v: Option<&Value>) -> f64 {
    match v {
        None | Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Some(_) => f64::NAN,
    }
}

/// proxyTest.js:35-39 — finite positive timeouts clamp to 30s,
/// anything else (incl. NaN/0/negative/absent) is the 8s default.
#[allow(dead_code)]
fn normalize_timeout_ms(v: Option<&Value>) -> u64 {
    let n = js_number(v);
    if n.is_finite() && n > 0.0 {
        n.min(MAX_TIMEOUT_MS as f64) as u64
    } else {
        DEFAULT_TIMEOUT_MS
    }
}

#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)]
struct ProxyTestResult {
    ok: bool,
    status: u16,
    status_text: String,
    url: String,
    elapsed_ms: u64,
    error: Option<String>,
}

/// proxy-test/route.js:13-18 response shaping.
#[allow(dead_code)]
fn shape_proxy_test_response(result: &ProxyTestResult) -> (u16, Value) {
    if result.ok {
        return (
            200,
            json!({
                "ok": true,
                "status": result.status,
                "statusText": result.status_text,
                "url": result.url,
                "elapsedMs": result.elapsed_ms,
            }),
        );
    }
    let status = if result.status == 0 {
        500
    } else {
        result.status
    };
    let error = result
        .error
        .clone()
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| "Proxy test failed".to_string());
    (status, json!({"ok": false, "error": error}))
}

// POST /api/settings/proxy-test — body `{proxyUrl, testUrl?, timeoutMs?}`.
pub async fn proxy_test_post(Json(body): Json<Value>) -> Response {
    // Duplication rewire: probe + shaping live in core::proxy_test
    // (testProxyUrl port); this route is only the HTTP adapter.
    let out = openproxy_core::proxy_test::post(body)
        .await
        .unwrap_or_else(|e| json!({"status": 500, "body": {"ok": false, "error": e}}));
    let status = out.get("status").and_then(Value::as_u64).unwrap_or(500) as u16;
    let payload = out.get("body").cloned().unwrap_or_else(|| json!({}));
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        Json(payload),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_normalization_mirrors_proxy_test_js() {
        // proxyTest.js:35-39 — finite >0 clamps at 30000, else 8000.
        let cases: Vec<(Value, u64)> = vec![
            (Value::Null, 8000),
            (json!(0), 8000),
            (json!(-5), 8000),
            (json!("abc"), 8000),
            (json!(true), 1), // Number(true) === 1
            (json!(1500), 1500),
            (json!(1500.9), 1500), // setTimeout truncation
            (json!(45000), 30000),
            (json!("2000"), 2000),
            (json!(" 2500 "), 2500),
        ];
        for (input, expected) in cases {
            assert_eq!(
                normalize_timeout_ms(Some(&input)),
                expected,
                "input {input}"
            );
        }
        assert_eq!(normalize_timeout_ms(None), 8000);
    }

    #[test]
    fn js_string_trim_shapes() {
        assert_eq!(js_string_trim(None), "");
        assert_eq!(js_string_trim(Some(&Value::Null)), "");
        assert_eq!(
            js_string_trim(Some(&json!("  http://p:8080 "))),
            "http://p:8080"
        );
        assert_eq!(js_string_trim(Some(&json!(8080))), "8080");
        assert_eq!(js_string_trim(Some(&json!(true))), "true");
    }

    #[test]
    fn proxy_test_response_shaping() {
        // ok -> 200 + full result (route.js:13-15).
        let ok = ProxyTestResult {
            ok: true,
            status: 200,
            status_text: "OK".into(),
            url: "https://google.com/".into(),
            elapsed_ms: 42,
            error: None,
        };
        let (status, body) = shape_proxy_test_response(&ok);
        assert_eq!(status, 200);
        assert_eq!(
            body,
            json!({"ok": true, "status": 200, "statusText": "OK", "url": "https://google.com/", "elapsedMs": 42})
        );
        // HTTP failure without error text -> that status + fallback
        // message (route.js:17-18).
        let http_fail = ProxyTestResult {
            ok: false,
            error: None,
            ..ok.clone()
        };
        let (status, body) = shape_proxy_test_response(&http_fail);
        assert_eq!(status, 200); // status carried verbatim
        assert_eq!(body, json!({"ok": false, "error": "Proxy test failed"}));
        // Empty proxyUrl validation (proxyTest.js:31).
        let bad = ProxyTestResult {
            ok: false,
            status: 400,
            status_text: String::new(),
            url: "https://google.com/".into(),
            elapsed_ms: 0,
            error: Some("proxyUrl is required".into()),
        };
        let (status, body) = shape_proxy_test_response(&bad);
        assert_eq!(status, 400);
        assert_eq!(body, json!({"ok": false, "error": "proxyUrl is required"}));
        // Unset status (0 sentinel) -> 500 (route.js:17).
        let unset = ProxyTestResult {
            status: 0,
            error: Some("Proxy test timed out".into()),
            ..bad.clone()
        };
        let (status, body) = shape_proxy_test_response(&unset);
        assert_eq!(status, 500);
        assert_eq!(body, json!({"ok": false, "error": "Proxy test timed out"}));
    }

    #[test]
    fn payload_rules_validation_and_defaults() {
        // Missing buckets fill with []; unknown keys round-trip.
        let cfg = validate_payload_rules(&json!({
            "default": [{"models": [{"name": "gpt-4*"}], "params": {"temperature": 0.2}}],
            "custom": 1,
        }))
        .unwrap();
        assert_eq!(cfg["default"].as_array().unwrap().len(), 1);
        assert_eq!(cfg["override"], json!([]));
        assert_eq!(cfg["filter"], json!([]));
        assert_eq!(cfg["defaultRaw"], json!([]));
        assert_eq!(cfg["custom"], json!(1));

        // Summary counts per bucket.
        let summary = summarize_payload_rules(&cfg);
        assert_eq!(
            summary,
            json!({"default": 1, "override": 0, "filter": 0, "defaultRaw": 0})
        );

        // Full example from the UI editor (PayloadRulesPageClient.tsx:59-76).
        let cfg = validate_payload_rules(&json!({
            "default": [{"models": [{"name": "gpt-4*"}], "params": {"temperature": 0.2}}],
            "override": [{"models": [{"name": "o1*", "protocol": "openai"}], "params": {"reasoning_effort": "medium", "max_tokens": 4096}}],
            "filter": [{"models": [{"name": "claude-*"}], "params": ["metadata.user_id"]}],
            "defaultRaw": [{"models": [{"name": "*"}], "params": {"stream_options": {"include_usage": true}}}],
        }))
        .unwrap();
        assert_eq!(
            summarize_payload_rules(&cfg),
            json!({"default": 1, "override": 1, "filter": 1, "defaultRaw": 1})
        );

        // Error table.
        let e = validate_payload_rules(&json!([])).unwrap_err();
        assert_eq!(e, "payload rules must be a JSON object");
        let e = validate_payload_rules(&json!({"default": {}})).unwrap_err();
        assert_eq!(e, "payloadRules.default must be an array");
        let e = validate_payload_rules(&json!({"default": [1]})).unwrap_err();
        assert_eq!(e, "payloadRules.default[0] must be an object");
        let e = validate_payload_rules(&json!({"default": [{"models": {}}]})).unwrap_err();
        assert_eq!(e, "payloadRules.default[0].models must be an array");
        let e =
            validate_payload_rules(&json!({"default": [{"models": [{"name": 7}]}]})).unwrap_err();
        assert_eq!(e, "payloadRules.default[0].models[0].name must be a string");
        let e = validate_payload_rules(&json!({"default": [{"params": []}]})).unwrap_err();
        assert_eq!(e, "payloadRules.default[0].params must be an object");
        let e = validate_payload_rules(&json!({"filter": [{"params": {}}]})).unwrap_err();
        assert_eq!(e, "payloadRules.filter[0].params must be an array");
    }

    #[test]
    fn payload_rules_shape_from_stored_garbage() {
        let empty = json!({"default": [], "override": [], "filter": [], "defaultRaw": []});
        assert_eq!(shape_payload_rules(None), empty);
        assert_eq!(shape_payload_rules(Some(&json!("junk"))), empty);
        // Non-array buckets degrade to [] on read; valid ones survive.
        let shaped = shape_payload_rules(Some(&json!({
            "default": "nope",
            "filter": [{"models": [], "params": []}],
        })));
        assert_eq!(shaped["default"], json!([]));
        assert_eq!(shaped["filter"].as_array().unwrap().len(), 1);
        assert_eq!(summarize_payload_rules(&shaped)["filter"], json!(1));
    }

    #[test]
    fn system_prompt_validation_and_active() {
        // Defaults: absent mode/content -> off/"".
        let (mode, content) = validate_system_prompt(&json!({})).unwrap();
        assert_eq!((mode.as_str(), content.as_str()), ("off", ""));
        assert_eq!(
            shape_system_prompt(&mode, &content),
            json!({"mode": "off", "content": "", "active": false})
        );
        // off + content stays inactive; prepend/override + blank
        // content stays inactive; override + text is active.
        assert_eq!(shape_system_prompt("off", "hi")["active"], json!(false));
        assert_eq!(shape_system_prompt("prepend", "  ")["active"], json!(false));
        assert_eq!(
            shape_system_prompt("override", "Be terse."),
            json!({"mode": "override", "content": "Be terse.", "active": true})
        );

        let (mode, content) =
            validate_system_prompt(&json!({"mode": "prepend", "content": "ctx"})).unwrap();
        assert_eq!((mode.as_str(), content.as_str()), ("prepend", "ctx"));

        let e = validate_system_prompt(&json!([])).unwrap_err();
        assert_eq!(e, "system prompt must be a JSON object");
        let e = validate_system_prompt(&json!({"mode": "append"})).unwrap_err();
        assert_eq!(e, "Invalid system prompt mode");
        let e = validate_system_prompt(&json!({"content": 5})).unwrap_err();
        assert_eq!(e, "System prompt content must be a string");

        // Stored-shape fallbacks.
        let (mode, content) = stored_system_prompt(&json!({}));
        assert_eq!((mode.as_str(), content.as_str()), ("off", ""));
        let (mode, content) =
            stored_system_prompt(&json!({"systemPrompt": {"mode": "bogus", "content": 9}}));
        assert_eq!((mode.as_str(), content.as_str()), ("off", ""));
        let (mode, content) =
            stored_system_prompt(&json!({"systemPrompt": {"mode": "prepend", "content": "hi"}}));
        assert_eq!((mode.as_str(), content.as_str()), ("prepend", "hi"));
    }

    #[test]
    fn export_assembly_shape() {
        let out = build_export(
            json!({"requireLogin": true}),
            vec![json!({"id": "c1"})],
            vec![],
            vec![json!({"id": "p1"})],
            vec![json!({"id": "k1"})],
            vec![json!({"id": "cb1"})],
            json!({"a": "b"}),
            vec![json!({"id": "m1"})],
            json!({"tool": {}}),
            json!({"prov": {}}),
        );
        // Exact exportDb() top-level shape (db/index.js:77-88).
        assert_eq!(
            out,
            json!({
                "settings": {"requireLogin": true},
                "providerConnections": [{"id": "c1"}],
                "providerNodes": [],
                "proxyPools": [{"id": "p1"}],
                "apiKeys": [{"id": "k1"}],
                "combos": [{"id": "cb1"}],
                "modelAliases": {"a": "b"},
                "customModels": [{"id": "m1"}],
                "mitmAlias": {"tool": {}},
                "pricing": {"prov": {}},
            })
        );
        // kv pairs -> object, later duplicates win (JS object assign).
        let obj = kv_pairs_to_object(&[("a".to_string(), json!(1)), ("a".to_string(), json!(2))]);
        assert_eq!(obj, json!({"a": 2}));
    }

    #[test]
    fn dashboard_password_verification() {
        // Missing/empty candidate never verifies (dashboardSession.js:78).
        let settings = json!({});
        assert!(!verify_dashboard_password(&settings, None));
        assert!(!verify_dashboard_password(&settings, Some("")));

        // Stored-bcrypt path.
        let hash = openproxy_auth::password::hash_password("s3cret").unwrap();
        let settings = json!({"password": hash});
        assert!(verify_dashboard_password(&settings, Some("s3cret")));
        assert!(!verify_dashboard_password(&settings, Some("wrong")));
        assert!(!verify_dashboard_password(&settings, Some("123456")));

        // No stored hash -> INITIAL_PASSWORD env or default "123456"
        // (dashboardSession.js:82-83); only assert the default when
        // the env override is unset, so the test stays hermetic.
        let env_initial = std::env::var("INITIAL_PASSWORD")
            .ok()
            .filter(|s| !s.is_empty());
        if env_initial.is_none() {
            let settings = json!({"password": ""});
            assert!(verify_dashboard_password(&settings, Some("123456")));
            assert!(!verify_dashboard_password(&settings, Some("nope")));
        }
    }

    #[test]
    fn database_auth_headers() {
        let mut headers = HeaderMap::new();
        assert!(!is_cli_request(&headers));
        assert_eq!(password_header(&headers), None);

        headers.insert("x-9r-cli-token", "anything".parse().unwrap());
        assert!(is_cli_request(&headers));

        let mut headers = HeaderMap::new();
        headers.insert("x-9r-password", "oracle".parse().unwrap());
        headers.insert("x-op-password", "ui".parse().unwrap());
        // Oracle header wins when both are present.
        assert_eq!(password_header(&headers).as_deref(), Some("oracle"));

        let mut headers = HeaderMap::new();
        headers.insert("x-op-password", "ui".parse().unwrap());
        assert_eq!(password_header(&headers).as_deref(), Some("ui"));

        // Empty header values count as absent (Boolean("") === false).
        let mut headers = HeaderMap::new();
        headers.insert("x-9r-cli-token", "".parse().unwrap());
        headers.insert("x-9r-password", "".parse().unwrap());
        assert!(!is_cli_request(&headers));
        assert_eq!(password_header(&headers), None);
    }
}
