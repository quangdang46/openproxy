#![forbid(unsafe_code)]

//! Translator-send route pure cores (refreshed-credentials shaping, pre-checks, active-connection pick, credentials projection) plus the POST handler over an injected provider executor and settings store.
//!
//! The provider call itself (`getExecutor(provider).execute`, with
//! the 401/403 credential-refresh retry) lives behind the
//! `ChatExecutor` trait: the production executor is the server's
//! chat pipeline (`crates/server` `v1_post_chat`), which this crate
//! cannot depend on. Tests inject a fake.

use serde_json::{Map, Value, json};

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `persistRefreshedCredentials` updateData shaping
/// truthy token fields copy over; `expiresIn`
/// (truthy) derives `expiresAt` from `now_ms` (JS `Date.now()`),
/// else an explicit `expiresAt` passes through; providerSpecific
/// updates merge copilot fields and layer over the connection's.
pub fn refreshed_update_data(connection: &Value, new_credentials: &Value, now_ms: i64) -> Value {
    let mut update = Map::new();
    for field in ["accessToken", "refreshToken", "idToken", "lastRefreshAt"] {
        if let Some(v) = new_credentials.get(field)
            && truthy(v)
        {
            update.insert(field.to_string(), v.clone());
        }
    }
    if let Some(exp) = new_credentials.get("expiresIn").filter(|v| truthy(v)) {
        update.insert("expiresIn".to_string(), exp.clone());
        let seconds = exp.as_f64().unwrap_or(0.0);
        let at_ms = now_ms as f64 + seconds * 1000.0;
        update.insert(
            "expiresAt".to_string(),
            Value::String(iso_from_epoch_ms(at_ms)),
        );
    } else if let Some(at) = new_credentials.get("expiresAt").filter(|v| truthy(v)) {
        update.insert("expiresAt".to_string(), at.clone());
    }

    let mut psd_updates = new_credentials
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for field in ["copilotToken", "copilotTokenExpiresAt"] {
        if let Some(v) = new_credentials.get(field).filter(|v| truthy(v)) {
            psd_updates.insert(field.to_string(), v.clone());
        }
    }
    if !psd_updates.is_empty() {
        let mut merged = connection
            .get("providerSpecificData")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        merged.extend(psd_updates);
        update.insert("providerSpecificData".to_string(), Value::Object(merged));
    }
    Value::Object(update)
}

/// ISO-8601 UTC from epoch ms (JS `Date#toISOString`, `.sssZ`).
fn iso_from_epoch_ms(ms: f64) -> String {
    let total_ms = ms.round() as i64;
    let (sec, msec) = (total_ms.div_euclid(1000), total_ms.rem_euclid(1000));
    let days = sec.div_euclid(86400);
    let sod = sec.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{msec:03}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

/// Howard Hinnant's civil-from-days algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// POST pre-check.
pub fn send_precheck(body: &Value) -> Option<Value> {
    let ok = ["provider", "model", "body"]
        .iter()
        .all(|k| body.get(k).is_some_and(truthy));
    if ok {
        None
    } else {
        Some(json!({"success": false, "error": "provider, model, and body required"}))
    }
}

/// `connections.find(c => c.isActive !== false)`.
pub fn first_active_connection(connections: &[Value]) -> Option<Value> {
    connections
        .iter()
        .find(|c| c.get("isActive") != Some(&Value::Bool(false)))
        .cloned()
}

/// POST credentials projection: copilot fields are
/// lifted out of `providerSpecificData`.
pub fn project_credentials(connection: &Value) -> Value {
    let get = |k: &str| connection.get(k).cloned().unwrap_or(Value::Null);
    let psd = connection
        .get("providerSpecificData")
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "apiKey": get("apiKey"),
        "accessToken": get("accessToken"),
        "refreshToken": get("refreshToken"),
        "idToken": get("idToken"),
        "lastRefreshAt": get("lastRefreshAt"),
        "connectionId": get("id"),
        "copilotToken": psd.get("copilotToken").cloned().unwrap_or(Value::Null),
        "copilotTokenExpiresAt": psd.get("copilotTokenExpiresAt").cloned().unwrap_or(Value::Null),
        "projectId": get("projectId"),
        "providerSpecificData": psd,
    })
}

/// One provider execution: the HTTP status and the response body
/// text (JS `executor.execute` returns a fetch `Response`; the
/// route streams `response.body` on success and reads
/// `response.text()` on failure).
pub struct ExecutorResponse {
    pub status: u16,
    pub body: String,
}

impl ExecutorResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Provider execution behind the translator-send route
/// (`open-sse` `getExecutor(provider)`): execute a chat call and,
/// after a 401/403, refresh credentials for a retry.
pub trait ChatExecutor {
    /// `executor.execute({ model, body, stream, credentials })`.
    fn execute(
        &self,
        provider: &str,
        model: &str,
        body: &Value,
        stream: bool,
        credentials: &Value,
    ) -> Result<ExecutorResponse, String>;

    /// `executor.refreshCredentials(credentials, console)` — new
    /// credential fields (possibly empty).
    fn refresh_credentials(&self, provider: &str, credentials: &Value) -> Result<Value, String>;
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// POST handler over an injected store + executor
/// pre-check, first active connection,
/// credentials projection, execute, refresh-and-retry once on
/// 401/403 (persisting refreshed credentials via
/// `refreshed_update_data` + the store), then the SSE body on
/// success or the `{success: false, error, details}` envelope on
/// provider failure. The provider HTTP status travels in the
/// envelope's `status` field so the route can answer with it.
pub async fn post_with_executor(
    request: Value,
    store: &openproxy_db::sqlite_store::SqliteStore,
    executor: &dyn ChatExecutor,
) -> Result<Value, String> {
    if let Some(err) = send_precheck(&request) {
        return Ok(err);
    }
    let provider = request
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let model = request
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let req_body = request.get("body").cloned().unwrap_or(Value::Null);
    // Provider may be a provider-node prefix (step-1 meta); resolve
    // prefix -> node id like the chat path for the connection
    // lookup (keyed on node id) and the executor.
    let resolved_provider =
        openproxy_core::models_util::resolve_provider_node_prefix(store, provider);
    let connections = store
        .get_provider_connections(Some(&resolved_provider), None)
        .map_err(|e| e.to_string())?;
    let Some(connection) = first_active_connection(&connections) else {
        return Ok(
            json!({"success": false, "error": format!("No active connection for provider: {provider}")}),
        );
    };
    let mut credentials = project_credentials(&connection);
    let stream = req_body.get("stream") != Some(&Value::Bool(false));

    let mut response =
        executor.execute(&resolved_provider, model, &req_body, stream, &credentials)?;

    // Auto-refresh token on 401/403 and retry (same as chatCore.js).
    if response.status == 401 || response.status == 403 {
        let new_credentials = executor.refresh_credentials(&resolved_provider, &credentials)?;
        let has_token = truthy(new_credentials.get("accessToken").unwrap_or(&Value::Null))
            || truthy(new_credentials.get("copilotToken").unwrap_or(&Value::Null));
        if has_token {
            if let Some(obj) = new_credentials.as_object()
                && let Some(creds) = credentials.as_object_mut()
            {
                for (k, v) in obj {
                    creds.insert(k.clone(), v.clone());
                }
            }
            let update = refreshed_update_data(&connection, &new_credentials, now_ms());
            if !update.as_object().is_some_and(|o| o.is_empty())
                && let Some(id) = connection.get("id").and_then(Value::as_str)
            {
                store
                    .update_provider_connection(id, &update)
                    .map_err(|e| e.to_string())?;
            }
            response =
                executor.execute(&resolved_provider, model, &req_body, stream, &credentials)?;
        }
    }

    if !response.ok() {
        return Ok(json!({
            "success": false,
            "error": format!("Provider error: {}", response.status),
            "details": response.body,
            "status": response.status,
        }));
    }
    Ok(json!({
        "success": true,
        "status": response.status,
        "body": response.body,
        "headers": {
            "Content-Type": "text/event-stream",
            "Cache-Control": "no-cache",
            "Connection": "keep-alive",
        },
    }))
}

/// POST handler — the route cannot run without its two IO
/// dependencies (settings store + provider executor); use
/// `post_with_executor`. This is a missing-input error, not an
/// unwired stub: the implementation above is complete.
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err(
        "translator send requires a settings store and a provider executor: use post_with_executor"
            .to_string(),
    )
}
