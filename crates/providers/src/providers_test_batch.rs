#![forbid(unsafe_code)]

use serde_json::{Value, json};

/// `OPENAI_COMPATIBLE_PREFIX` (`providers.js:88`).
pub const OPENAI_COMPATIBLE_PREFIX: &str = "openai-compatible-";
/// `ANTHROPIC_COMPATIBLE_PREFIX` (`providers.js:89`).
pub const ANTHROPIC_COMPATIBLE_PREFIX: &str = "anthropic-compatible-";

/// `isCompatibleProvider(providerId)` (`route.js:35`).
pub fn is_compatible_provider(provider_id: &Value) -> bool {
    provider_id.as_str().is_some_and(|s| {
        s.starts_with(OPENAI_COMPATIBLE_PREFIX) || s.starts_with(ANTHROPIC_COMPATIBLE_PREFIX)
    })
}

/// `getAuthGroup(providerId, connection)` (`route.js:12`).
pub fn get_auth_group(
    provider_id: &Value,
    connection: Option<&Value>,
    free: &[&str],
    oauth: &[&str],
    apikey: &[&str],
) -> String {
    let pid = provider_id.as_str().unwrap_or_default();
    if let Some(conn) = connection
        && let Some(at) = conn
            .get("authType")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        if at == "oauth" {
            return if free.contains(&pid) { "free" } else { "oauth" }.to_string();
        }
        return at.to_string();
    }
    if free.contains(&pid) {
        return "free".to_string();
    }
    if oauth.contains(&pid) {
        return "oauth".to_string();
    }
    if apikey.contains(&pid) {
        return "apikey".to_string();
    }
    if is_compatible_provider(provider_id) {
        return "compatible".to_string();
    }
    "apikey".to_string()
}

/// Injectable per-connection tester (`testSingleConnection` seam):
/// connection in, `{valid,latencyMs,error,diagnosis,statusCode,testedAt}` out.
pub type Tester<'a> = &'a dyn Fn(&Value) -> Result<Value, String>;

fn auth_group(conn: &Value) -> String {
    get_auth_group(
        conn.get("provider").unwrap_or(&Value::Null),
        Some(conn),
        &[],
        &[],
        &[],
    )
}

/// POST core with injected store + tester (`test-batch/route.js`).
pub fn post_with(
    store: &crate::handler_seam::SqliteStore,
    tester: Tester,
    request: &Value,
) -> Result<Value, String> {
    let body = crate::handler_seam::request_body(request);
    let mode = body.get("mode").and_then(Value::as_str).unwrap_or_default();
    if mode.is_empty() {
        return Ok(json!({"error": "mode is required", "status": 400}));
    }
    let provider_id = body.get("providerId").cloned().unwrap_or(Value::Null);
    let all = store.get_provider_connections(None, Some(true))?;
    let to_test: Vec<Value> = match mode {
        "provider" if provider_id.as_str().is_some_and(|s| !s.is_empty()) => all
            .into_iter()
            .filter(|c| c.get("provider") == Some(&provider_id))
            .collect(),
        "oauth" | "free" | "apikey" => all.into_iter().filter(|c| auth_group(c) == mode).collect(),
        "compatible" => all
            .into_iter()
            .filter(|c| is_compatible_provider(c.get("provider").unwrap_or(&Value::Null)))
            .collect(),
        "all" => all,
        _ => {
            return Ok(json!({
                "error": "Invalid mode. Use: provider, oauth, free, apikey, compatible, all",
                "status": 400,
            }));
        }
    };
    let now = || crate::handler_seam::iso_from_ms(crate::entropy::now_ms() as i64);
    let mut results = Vec::new();
    for conn in &to_test {
        let name = conn
            .get("name")
            .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
            .or_else(|| {
                conn.get("email")
                    .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
            })
            .or_else(|| conn.get("provider"))
            .cloned()
            .unwrap_or(Value::Null);
        let auth_type = conn
            .get("authType")
            .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
            .cloned()
            .unwrap_or_else(|| json!(auth_group(conn)));
        let base = json!({
            "provider": conn.get("provider").cloned().unwrap_or(Value::Null),
            "connectionId": conn.get("id").cloned().unwrap_or(Value::Null),
            "connectionName": name,
            "authType": auth_type,
        });
        let mut row = base.as_object().cloned().unwrap_or_default();
        match tester(conn) {
            Ok(data) => {
                row.insert(
                    "valid".into(),
                    data.get("valid").cloned().unwrap_or(json!(false)),
                );
                row.insert(
                    "latencyMs".into(),
                    data.get("latencyMs").cloned().unwrap_or(json!(0)),
                );
                row.insert(
                    "error".into(),
                    data.get("error").cloned().unwrap_or(Value::Null),
                );
                row.insert(
                    "diagnosis".into(),
                    data.get("diagnosis").cloned().unwrap_or(Value::Null),
                );
                row.insert(
                    "statusCode".into(),
                    data.get("statusCode").cloned().unwrap_or(Value::Null),
                );
                row.insert(
                    "testedAt".into(),
                    data.get("testedAt")
                        .cloned()
                        .unwrap_or_else(|| json!(now())),
                );
            }
            Err(e) => {
                row.insert("valid".into(), json!(false));
                row.insert("latencyMs".into(), json!(0));
                row.insert("error".into(), json!(e));
                row.insert("diagnosis".into(), json!({
                    "type": "network_error", "source": "local", "code": Value::Null, "message": e,
                }));
                row.insert("statusCode".into(), Value::Null);
                row.insert("testedAt".into(), json!(now()));
            }
        }
        results.push(Value::Object(row));
    }
    let passed = results
        .iter()
        .filter(|r| r.get("valid") == Some(&Value::Bool(true)))
        .count();
    Ok(json!({
        "mode": mode,
        "providerId": if provider_id.is_null() { Value::Null } else { provider_id },
        "results": results,
        "testedAt": now(),
        "summary": {
            "total": results.len(),
            "passed": passed,
            "failed": results.len() - passed,
        },
    }))
}

/// Default probe: GET the provider's models endpoint derived from its
/// registry transport (`.../chat/completions` -> `.../models`) with
/// the connection credential. This is a real reachability/auth check;
/// the JS `testUtils.js` per-provider probes are richer (OAuth
/// refresh etc.) and remain the host's richer tester via [`post_with`].
pub async fn probe_connection(conn: &Value) -> Value {
    let started = std::time::Instant::now();
    let provider = conn
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let resolved = crate::registry::resolve_provider(&json!(provider));
    let base = resolved
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let tested_at = crate::handler_seam::iso_from_ms(crate::entropy::now_ms() as i64);
    if !base.starts_with("http") {
        return json!({
            "valid": false, "latencyMs": 0,
            "error": format!("no HTTP transport for provider {provider}"),
            "diagnosis": {"type": "unsupported", "source": "local", "code": Value::Null,
                          "message": format!("no HTTP transport for provider {provider}")},
            "statusCode": Value::Null, "testedAt": tested_at,
        });
    }
    let url = base
        .replace("/chat/completions", "/models")
        .replace("/messages", "/models");
    let credential = conn
        .get("apiKey")
        .or_else(|| conn.get("accessToken"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let descriptor = crate::handler_seam::http_request(
        "GET",
        &url,
        json!({"Authorization": format!("Bearer {credential}")}),
        None,
    );
    match crate::handler_seam::execute_http(&descriptor).await {
        Ok(resp) => {
            let status = crate::handler_seam::status_of(&resp);
            json!({
                "valid": status < 400,
                "latencyMs": started.elapsed().as_millis() as u64,
                "error": if status < 400 { Value::Null } else { json!(format!("HTTP {status}")) },
                "diagnosis": Value::Null,
                "statusCode": status,
                "testedAt": tested_at,
            })
        }
        Err(e) => json!({
            "valid": false,
            "latencyMs": started.elapsed().as_millis() as u64,
            "error": e,
            "diagnosis": {"type": "network_error", "source": "local", "code": Value::Null, "message": e},
            "statusCode": Value::Null,
            "testedAt": tested_at,
        }),
    }
}

/// POST handler — real store + default probe per connection.
pub async fn post(request: Value) -> Result<Value, String> {
    let store = crate::handler_seam::open_default_store()?;
    // Collect probe results first (async), then run the sync core
    // with a tester replaying them by connection id.
    let body = crate::handler_seam::request_body(&request);
    let mode = body
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut probed: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    if !mode.is_empty() {
        for conn in store.get_provider_connections(None, Some(true))? {
            let id = conn
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            probed.insert(id, probe_connection(&conn).await);
        }
    }
    post_with(
        &store,
        &|conn| {
            let id = conn.get("id").and_then(Value::as_str).unwrap_or_default();
            probed
                .get(id)
                .cloned()
                .ok_or_else(|| "connection not probed".to_string())
        },
        &request,
    )
}
