#![forbid(unsafe_code)]

use serde_json::{Value, json};

/// POST validation (`route.js:15-20`): string, non-blank after trim.
pub fn validate_api_key_input(body: &Value) -> Result<String, Value> {
    match body.get("apiKey") {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.clone()),
        _ => Err(json!({"error": "API key is required", "status": 400})),
    }
}

/// `region || "us-east-1"` (`route.js:27`).
pub fn resolve_region(body: &Value) -> String {
    match body.get("region") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => "us-east-1".to_string(),
    }
}

/// DB payload shaping (`route.js:35-49`) over the validated
/// credential + extracted email (caller-supplied): profileArn rides
/// in psd only when truthy (`:43`); `expiresAtMs` is the
/// `now_ms + 365d` horizon (`:40`).
pub fn build_connection_payload(credential: &Value, email: Option<&Value>, now_ms: i64) -> Value {
    let mut psd = serde_json::Map::new();
    if let Some(arn) = credential.get("profileArn")
        && !matches!(arn, Value::Null | Value::Bool(false))
        && arn.as_str().is_none_or(|s| !s.is_empty())
    {
        psd.insert("profileArn".into(), arn.clone());
    }
    psd.insert(
        "region".into(),
        credential.get("region").cloned().unwrap_or(Value::Null),
    );
    psd.insert("authMethod".into(), json!("api_key"));
    psd.insert("provider".into(), json!("API Key"));
    json!({
        "provider": "kiro",
        "authType": "api_key",
        "accessToken": credential.get("accessToken").cloned().unwrap_or(Value::Null),
        "refreshToken": Value::Null,
        "expiresAtMs": now_ms + 365 * 24 * 60 * 60 * 1000,
        "email": email.filter(|v| !matches!(v, Value::Null)).cloned().unwrap_or(Value::Null),
        "providerSpecificData": Value::Object(psd),
        "testStatus": "active",
    })
}

/// POST success body (`route.js:51-58`).
pub fn success_body(connection: &Value) -> Value {
    json!({"success": true, "connection": {
        "id": connection.get("id").cloned().unwrap_or(Value::Null),
        "provider": connection.get("provider").cloned().unwrap_or(Value::Null),
        "email": connection.get("email").cloned().unwrap_or(Value::Null),
    }})
}

/// Validation request descriptor (`validateApiKey` ->
/// `listAvailableApiKeyModels`, services/kiro.js:299-328).
pub fn validation_request(api_key: &str, region: &str) -> Value {
    crate::handler_seam::http_request(
        "GET",
        &format!("https://q.{region}.amazonaws.com/ListAvailableModels?origin=AI_EDITOR"),
        json!({
            "Authorization": format!("Bearer {}", api_key.trim()),
            "TokenType": "API_KEY",
            "Accept": "application/json",
            "User-Agent": "AWS-SDK-JS/3.0.0 kiro-ide/1.0.0",
            "X-Amz-User-Agent": "aws-sdk-js/3.0.0 kiro-ide/1.0.0",
        }),
        None,
    )
}

/// POST core with injected store + transport (`api-key/route.js`):
/// validate key against Amazon Q catalog, persist connection.
/// Upstream failure returns the route's opaque 500 body.
pub fn post_with(
    store: &crate::handler_seam::SqliteStore,
    transport: crate::handler_seam::Transport,
    request: &Value,
) -> Result<Value, String> {
    let body = crate::handler_seam::request_body(request);
    let api_key = match validate_api_key_input(&body) {
        Ok(k) => k,
        Err(e) => return Ok(e),
    };
    let region = resolve_region(&body);
    let resp = transport(&validation_request(&api_key, &region))
        .map_err(|_| "API key validation failed".to_string())?;
    let data = crate::handler_seam::json_of(&resp);
    let models_ok = data
        .get("models")
        .and_then(Value::as_array)
        .is_some_and(|m| !m.is_empty());
    if crate::handler_seam::status_of(&resp) >= 400 || !models_ok {
        return Ok(json!({"error": "API key validation failed", "status": 500}));
    }
    let credential = json!({
        "accessToken": api_key.trim(),
        "profileArn": Value::Null,
        "region": region,
    });
    let email = crate::handler_seam::jwt_email(api_key.trim()).map(Value::String);
    let payload =
        build_connection_payload(&credential, email.as_ref(), crate::entropy::now_ms() as i64);
    let connection = store
        .create_provider_connection(&crate::handler_seam::finalize_connection_payload(payload))?;
    Ok(success_body(&connection))
}

/// POST handler — real store + reqwest validation.
pub async fn post(request: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = &stdout;
    let store = crate::handler_seam::open_default_store()?;
    let body = crate::handler_seam::request_body(&request);
    let api_key = match validate_api_key_input(&body) {
        Ok(k) => k,
        Err(e) => return Ok(e),
    };
    let region = resolve_region(&body);
    let resp = crate::handler_seam::execute_http(&validation_request(&api_key, &region))
        .await
        .unwrap_or_else(|_| json!({"status": 502, "json": Value::Null}));
    post_with(&store, &|_| Ok(resp.clone()), &request)
}
