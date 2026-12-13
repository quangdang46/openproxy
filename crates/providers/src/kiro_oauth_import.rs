#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

/// POST validation (`route.js:15-20`): string `refreshToken`
/// (blank strings pass — JS checks type only, then trims at `:31`).
pub fn validate_import_input(body: &Value) -> Result<String, Value> {
    match body.get("refreshToken") {
        Some(Value::String(s)) => Ok(s.clone()),
        _ => Err(json!({"error": "Refresh token is required", "status": 400})),
    }
}

fn truthy_str(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

/// IDC branch (`route.js:23,27-29,34-36`): `isIdc = !!(clientId &&
/// clientSecret)` (JS truthiness); refresh psd + labels.
pub fn resolve_idc_branch(body: &Value) -> Value {
    let is_idc = truthy_str(body.get("clientId")).is_some()
        && truthy_str(body.get("clientSecret")).is_some();
    if is_idc {
        json!({
            "isIdc": true,
            "refreshProviderSpecificData": {
                "clientId": body.get("clientId"),
                "clientSecret": body.get("clientSecret"),
                "region": truthy_str(body.get("region")).unwrap_or_else(|| "us-east-1".to_string()),
                "authMethod": "idc",
            },
            "authMethod": "idc",
            "providerLabel": "Enterprise",
        })
    } else {
        json!({
            "isIdc": false,
            "refreshProviderSpecificData": {},
            "authMethod": "imported",
            "providerLabel": "Imported",
        })
    }
}

/// DB payload shaping (`route.js:38-52`) over caller-supplied
/// tokenData/email. `expiresAtMs` = `now_ms + (expiresIn||3600)*1000`
/// (`:43`); `resolvedProfileArn` (`:36`) rides in psd even when null.
pub fn build_connection_payload(
    body: &Value,
    token_data: &Value,
    email: Option<&Value>,
    branch: &Value,
    now_ms: i64,
) -> Value {
    let is_idc = branch.get("isIdc") == Some(&Value::Bool(true));
    let profile_arn = match body.get("profileArn") {
        Some(v)
            if !matches!(v, Value::Null | Value::Bool(false))
                && v.as_str().is_none_or(|s| !s.is_empty()) =>
        {
            v.clone()
        }
        _ => token_data.get("profileArn").cloned().unwrap_or(Value::Null),
    };
    let expires_in = token_data
        .get("expiresIn")
        .and_then(Value::as_f64)
        .filter(|x| *x != 0.0)
        .unwrap_or(3600.0);
    let mut psd = Map::new();
    psd.insert("profileArn".into(), profile_arn);
    psd.insert(
        "authMethod".into(),
        branch.get("authMethod").cloned().unwrap_or(Value::Null),
    );
    psd.insert(
        "provider".into(),
        branch.get("providerLabel").cloned().unwrap_or(Value::Null),
    );
    if is_idc {
        psd.insert(
            "clientId".into(),
            body.get("clientId").cloned().unwrap_or(Value::Null),
        );
        psd.insert(
            "clientSecret".into(),
            body.get("clientSecret").cloned().unwrap_or(Value::Null),
        );
        psd.insert(
            "region".into(),
            Value::String(
                truthy_str(body.get("region")).unwrap_or_else(|| "us-east-1".to_string()),
            ),
        );
    }
    let refresh = match token_data.get("refreshToken") {
        Some(v)
            if !matches!(v, Value::Null | Value::Bool(false))
                && v.as_str().is_none_or(|s| !s.is_empty()) =>
        {
            v.clone()
        }
        _ => Value::String(
            body.get("refreshToken")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string(),
        ),
    };
    json!({
        "provider": "kiro",
        "authType": "oauth",
        "accessToken": token_data.get("accessToken").cloned().unwrap_or(Value::Null),
        "refreshToken": refresh,
        "expiresAtMs": now_ms + (expires_in * 1000.0) as i64,
        "email": email.filter(|v| !matches!(v, Value::Null)).cloned().unwrap_or(Value::Null),
        "providerSpecificData": Value::Object(psd),
        "testStatus": "active",
    })
}

/// POST success body (`route.js:54-61`).
pub fn success_body(connection: &Value) -> Value {
    json!({"success": true, "connection": {
        "id": connection.get("id").cloned().unwrap_or(Value::Null),
        "provider": connection.get("provider").cloned().unwrap_or(Value::Null),
        "email": connection.get("email").cloned().unwrap_or(Value::Null),
    }})
}

/// Refresh request descriptor (`KiroService.refreshToken`,
/// services/kiro.js:177-238): IDC -> regional OIDC, else social.
pub fn refresh_request(body: &Value, refresh_token: &str) -> Value {
    let branch = resolve_idc_branch(body);
    if branch.get("isIdc") == Some(&Value::Bool(true)) {
        let region = body
            .get("region")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("us-east-1");
        crate::handler_seam::http_request(
            "POST",
            &format!("https://oidc.{region}.amazonaws.com/token"),
            json!({"Content-Type": "application/json"}),
            Some(json!({
                "clientId": body.get("clientId").cloned().unwrap_or(Value::Null),
                "clientSecret": body.get("clientSecret").cloned().unwrap_or(Value::Null),
                "refreshToken": refresh_token.trim(),
                "grantType": "refresh_token",
            })),
        )
    } else {
        crate::handler_seam::http_request(
            "POST",
            "https://prod.us-east-1.auth.desktop.kiro.dev/refreshToken",
            json!({"Content-Type": "application/json"}),
            Some(json!({"refreshToken": refresh_token.trim()})),
        )
    }
}

/// POST core with injected store + transport (`import/route.js`).
pub fn post_with(
    store: &crate::handler_seam::SqliteStore,
    transport: crate::handler_seam::Transport,
    request: &Value,
) -> Result<Value, String> {
    let body = crate::handler_seam::request_body(request);
    let refresh_token = match validate_import_input(&body) {
        Ok(t) => t,
        Err(e) => return Ok(e),
    };
    let resp = transport(&refresh_request(&body, &refresh_token))?;
    if crate::handler_seam::status_of(&resp) >= 400 {
        let text = resp.get("text").and_then(Value::as_str).unwrap_or_default();
        return Ok(json!({"error": format!("Token refresh failed: {text}"), "status": 500}));
    }
    let data = crate::handler_seam::json_of(&resp);
    let is_idc = resolve_idc_branch(&body).get("isIdc") == Some(&Value::Bool(true));
    let token_data = json!({
        "accessToken": data.get("accessToken").cloned().unwrap_or(Value::Null),
        "refreshToken": data.get("refreshToken").cloned()
            .filter(|v| !v.is_null())
            .unwrap_or_else(|| json!(refresh_token.trim())),
        "profileArn": data.get("profileArn").cloned().unwrap_or(Value::Null),
        "expiresIn": data.get("expiresIn").cloned()
            .filter(|v| !v.is_null())
            .unwrap_or_else(|| if is_idc { Value::Null } else { json!(3600) }),
    });
    let email = token_data
        .get("accessToken")
        .and_then(Value::as_str)
        .and_then(crate::handler_seam::jwt_email)
        .map(Value::String);
    let payload = build_connection_payload(
        &body,
        &token_data,
        email.as_ref(),
        &resolve_idc_branch(&body),
        crate::entropy::now_ms() as i64,
    );
    let connection = store
        .create_provider_connection(&crate::handler_seam::finalize_connection_payload(payload))?;
    Ok(success_body(&connection))
}

/// POST handler — real store + reqwest refresh.
pub async fn post(request: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = &stdout;
    let store = crate::handler_seam::open_default_store()?;
    let body = crate::handler_seam::request_body(&request);
    let refresh_token = match validate_import_input(&body) {
        Ok(t) => t,
        Err(e) => return Ok(e),
    };
    let resp = crate::handler_seam::execute_http(&refresh_request(&body, &refresh_token)).await?;
    post_with(&store, &|_| Ok(resp.clone()), &request)
}
