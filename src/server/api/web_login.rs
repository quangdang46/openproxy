//! `GET|POST|DELETE /api/providers/web-login` — interactive web login.
//!
//! Port of `src/app/api/providers/web-login/route.js` (9router): open a
//! headed browser at the provider's login page, let the user log in by
//! hand, harvest cookies/localStorage, auto-create the connection. The
//! credential itself never travels back to the client — only a short
//! preview does.
//!
//! Divergence (owner decision §9.4): re-login refreshes the existing
//! `authMethod:"web-login"` connection's `api_key` in place instead of
//! 9router's dedupe-to-single-row.

use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::server::state::AppState;
use crate::web_login::config::{display_name, web_login_config, CredentialFrom};
use crate::web_login::identity::{self, IdentityStatus};
use crate::web_login::session::{Session, SessionSnapshot, WebLoginService};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderQuery {
    provider: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartRequest {
    provider: Option<String>,
    profile: Option<String>,
}

pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/providers/web-login",
        get(web_login_get)
            .post(web_login_start)
            .delete(web_login_cancel),
    )
}

fn service(state: &AppState) -> &std::sync::Arc<WebLoginService> {
    &state.web_login
}

fn snapshot_response(snapshot: &SessionSnapshot) -> Response {
    Json(serde_json::to_value(snapshot).unwrap_or_else(|_| json!({}))).into_response()
}

/// `GET /api/providers/web-login` — supported providers + profile dirs.
/// `GET /api/providers/web-login?provider=x` — session status; on the first
/// `success` poll this runs the identity probe and persists the connection.
async fn web_login_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ProviderQuery>,
) -> Response {
    if let Err(response) = super::require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let Some(provider) = query
        .provider
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
    else {
        return Json(json!({
            "providers": crate::web_login::config::list_web_login_providers(),
            "profiles": service(&state).list_profiles(),
        }))
        .into_response();
    };

    let Some(session) = service(&state).session(&provider) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "No login session for this provider" })),
        )
            .into_response();
    };

    // First successful poll: probe identity, then persist (route.js:27-104).
    if session.needs_save() {
        persist_captured_credential(&state, &session).await;
    }

    match service(&state).session(&provider) {
        Some(session) => snapshot_response(&session.snapshot()),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "No login session for this provider" })),
        )
            .into_response(),
    }
}

/// The route.js save block: identity probe → upsert the
/// `authMethod:"web-login"` connection → drop the secret from the session.
async fn persist_captured_credential(state: &AppState, session: &std::sync::Arc<Session>) {
    let provider = session.provider.clone();
    let Some(config) = web_login_config(&provider) else {
        session.fail_save(format!("No web-login config for provider \"{provider}\""));
        return;
    };

    // The credential leaves the session exactly once — a second poll can
    // never replay the secret.
    let Some(credential) = session.take_credential() else {
        return;
    };

    // A login that just finished in the browser is authoritative: an
    // "invalid" verdict here means the probe endpoint rejected the request
    // shape, not that the user's session is stale — but upstream still
    // treats it as fatal, so we do too.
    let identity = identity::fetch_web_identity(&provider, &credential).await;
    if identity.status == IdentityStatus::Invalid {
        session.fail_save(
            identity
                .error
                .unwrap_or_else(|| "The captured session was rejected".to_string()),
        );
        return;
    }

    let email = identity.email.clone();
    session.set_account_email(if email.is_empty() {
        None
    } else {
        Some(email.clone())
    });

    let mut provider_specific_data = serde_json::Map::new();
    provider_specific_data.insert(
        "authMethod".to_string(),
        Value::String("web-login".to_string()),
    );
    if config.credential_from == CredentialFrom::LocalStorageValue {
        provider_specific_data.insert(
            "tokenSource".to_string(),
            Value::String("localStorage".to_string()),
        );
    }

    let provider_name = {
        let name = display_name(&provider);
        if name.is_empty() {
            provider.as_str()
        } else {
            name
        }
    };
    let name = if email.is_empty() {
        provider_name.to_string()
    } else {
        email.clone()
    };
    let email_value = if email.is_empty() {
        None
    } else {
        Some(email.clone())
    };

    // Re-login refreshes the credential in place (owner decision §9.4).
    // Prefer the row matching the probed account email; otherwise the most
    // recently updated web-login row for this provider.
    let existing_id = {
        let snapshot = state.db.snapshot();
        let mut rows: Vec<_> = snapshot
            .provider_connections
            .iter()
            .filter(|c| {
                c.provider == provider
                    && c.provider_specific_data
                        .get("authMethod")
                        .and_then(Value::as_str)
                        == Some("web-login")
            })
            .collect();
        rows.sort_by(|a, b| {
            b.updated_at
                .as_deref()
                .unwrap_or("")
                .cmp(a.updated_at.as_deref().unwrap_or(""))
        });
        if !email.is_empty() {
            rows.iter()
                .find(|c| c.email.as_deref() == Some(email.as_str()))
                .or_else(|| rows.first())
                .map(|c| c.id.clone())
        } else {
            rows.first().map(|c| c.id.clone())
        }
    };

    // Pre-generate the id for the create path so the saved id is known
    // without re-querying the snapshot.
    let new_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let psd = provider_specific_data;
    let result = state
        .db
        .update(|db| {
            if let Some(existing_id) = &existing_id {
                if let Some(conn) = db
                    .provider_connections
                    .iter_mut()
                    .find(|c| &c.id == existing_id)
                {
                    conn.api_key = Some(credential.clone());
                    conn.name = Some(name.clone());
                    if email_value.is_some() {
                        conn.email = email_value.clone();
                    }
                    for (key, value) in &psd {
                        conn.provider_specific_data
                            .insert(key.clone(), value.clone());
                    }
                    conn.test_status = Some("active".to_string());
                    conn.last_error = None;
                    conn.last_error_at = None;
                    conn.is_active = Some(true);
                    conn.updated_at = Some(now.clone());
                    return;
                }
            }
            db.provider_connections
                .push(crate::types::ProviderConnection {
                    id: new_id.clone(),
                    provider: provider.clone(),
                    // Web-cookie providers store the session in `api_key` but
                    // keep auth_type "cookie" (route.js:84).
                    auth_type: "cookie".to_string(),
                    name: Some(name.clone()),
                    email: email_value.clone(),
                    priority: Some(1),
                    is_active: Some(true),
                    created_at: Some(now.clone()),
                    updated_at: Some(now.clone()),
                    api_key: Some(credential.clone()),
                    // Harvested from a live logged-in session — known good.
                    test_status: Some("active".to_string()),
                    provider_specific_data: psd
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    ..Default::default()
                });
        })
        .await;

    match result {
        Ok(next) => {
            // The update path keeps `existing_id`; the create path wrote
            // `new_id` (the existing row may have vanished mid-update, in
            // which case the push is what actually landed).
            let saved = if existing_id
                .as_ref()
                .map(|id| next.provider_connections.iter().any(|c| &c.id == id))
                .unwrap_or(false)
            {
                existing_id.unwrap()
            } else {
                new_id
            };
            session.mark_saved(&saved, email_value);
        }
        Err(e) => session.fail_save(format!("Failed to save connection: {e}")),
    }
}

/// `POST /api/providers/web-login {provider, profile?}` → 202 start.
async fn web_login_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<StartRequest>,
) -> Response {
    if let Err(response) = super::require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let provider = body.provider.unwrap_or_default().trim().to_string();
    let profile = body.profile.unwrap_or_default().trim().to_string();
    let profile = if profile.is_empty() {
        "default".to_string()
    } else {
        profile
    };

    if web_login_config(&provider).is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("Web login not supported for \"{provider}\"") })),
        )
            .into_response();
    }

    match service(&state).start(&provider, &profile) {
        Ok(session) => (
            StatusCode::ACCEPTED,
            Json(json!({
                "provider": session.provider,
                "profile": session.profile,
                "status": session.status().as_str(),
            })),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": error })),
        )
            .into_response(),
    }
}

/// `DELETE /api/providers/web-login?provider=x` → cancel a running session.
async fn web_login_cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ProviderQuery>,
) -> Response {
    if let Err(response) = super::require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let Some(provider) = query
        .provider
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "provider is required" })),
        )
            .into_response();
    };

    Json(json!({ "cancelled": service(&state).cancel(&provider) })).into_response()
}
