#![forbid(unsafe_code)]

use serde_json::{Value, json};

/// `body?.cliProxyAuth ?? body?.auth ?? body?.json ?? body`
/// (`route.js:12`): first non-null/undefined, else the body itself.
pub fn select_raw_auth(body: &Value) -> Value {
    for key in ["cliProxyAuth", "auth", "json"] {
        match body.get(key) {
            None | Some(Value::Null) => continue,
            Some(v) => return v.clone(),
        }
    }
    body.clone()
}

/// DB payload shaping (`route.js:15-24`) over the normalized
/// auth (caller computed `normalizeKiroExternalIdpAuth`).
pub fn build_connection_payload(token_data: &Value) -> Value {
    json!({
        "provider": "kiro",
        "authType": "oauth",
        "accessToken": token_data.get("accessToken").cloned().unwrap_or(Value::Null),
        "refreshToken": token_data.get("refreshToken").cloned().unwrap_or(Value::Null),
        "expiresAt": token_data.get("expiresAt").cloned().unwrap_or(Value::Null),
        "email": token_data.get("email")
            .filter(|v| !matches!(v, Value::Null))
            .cloned()
            .unwrap_or(Value::Null),
        "providerSpecificData": token_data.get("providerSpecificData").cloned().unwrap_or(Value::Null),
        "testStatus": "active",
    })
}

/// POST success body (`route.js:26-33`).
pub fn success_body(connection: &Value) -> Value {
    json!({"success": true, "connection": {
        "id": connection.get("id").cloned().unwrap_or(Value::Null),
        "provider": connection.get("provider").cloned().unwrap_or(Value::Null),
        "email": connection.get("email").cloned().unwrap_or(Value::Null),
    }})
}

/// POST core over an injected store (`route.js:12-33`): select raw
/// auth, normalize external-IdP auth, persist connection.
pub fn post_with_store(
    store: &crate::handler_seam::SqliteStore,
    request: &Value,
) -> Result<Value, String> {
    let body = crate::handler_seam::request_body(request);
    let token_data =
        crate::kiro_external_idp::normalize_kiro_external_idp_auth_value(select_raw_auth(&body))?;
    let connection = store.create_provider_connection(
        &crate::handler_seam::finalize_connection_payload(build_connection_payload(&token_data)),
    )?;
    Ok(success_body(&connection))
}

/// POST handler — real store write.
pub async fn post(request: Value) -> Result<Value, String> {
    post_with_store(&crate::handler_seam::open_default_store()?, &request)
}
