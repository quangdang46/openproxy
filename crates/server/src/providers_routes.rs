//! `/api/providers`, `/api/providers/client`, `/api/providers/{id}`
//! route handlers — mirrors
//! `js/9router/src/app/api/providers/route.js`,
//! `providers/client/route.js`, and `providers/[id]/route.js`.
//! Pure cores live in `openproxy_http_api::providers` / `::catalog`;
//! persistence goes through `openproxy_db::SqliteStore`.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use openproxy_http_api::{catalog, providers as p};
use serde_json::{json, Map, Value};

use crate::AppState;

fn err(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error": msg}))).into_response()
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `toProviderConnectionResponse`: strip credential fields
/// (`apiKey`, `accessToken`, `refreshToken`, `idToken`); for AWS-form
/// providers also strip `providerSpecificData.sessionToken`.
/// Consumes the row: callers own it, and the list endpoint shapes
/// every connection — cloning each field of each row was pure waste.
fn response_shape(c: Value) -> Value {
    let Value::Object(mut obj) = c else {
        return c;
    };
    let aws_form = obj
        .get("provider")
        .and_then(Value::as_str)
        .is_some_and(catalog::uses_aws_credential_form);
    for k in ["apiKey", "accessToken", "refreshToken", "idToken"] {
        obj.shift_remove(k);
    }
    if aws_form {
        if let Some(Value::Object(psd_obj)) = obj.get_mut("providerSpecificData") {
            psd_obj.shift_remove("sessionToken");
        }
    }
    Value::Object(obj)
}

fn psd_merged(base: Option<&Value>, extra: &Value) -> Value {
    let mut out: Map<String, Value> = match base {
        Some(Value::Object(o)) => o.clone(),
        _ => Map::new(),
    };
    if let Value::Object(o) = extra {
        for (k, v) in o {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

fn normalize_provider_id(provider: &Value) -> String {
    // JS: non-string passes through; string trims, then exact id,
    // then slug, then display-name match (needs AI_PROVIDERS names —
    // snapshot carries ids only, so name match is skipped: ponytail,
    // slugs cover the common case).
    let Some(s) = provider.as_str() else {
        return match provider {
            Value::Null => String::new(),
            other => other.to_string(),
        };
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let known = |id: &str| {
        catalog::is_apikey_provider(id)
            || catalog::is_free_tier_provider(id)
            || catalog::is_web_cookie_provider(id)
            || catalog::supports_apikey_mode(id)
            || openproxy_core::constants::resolve_provider_id_value(Value::String(id.to_string()))
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .is_some_and(|r| r != id)
    };
    if known(trimmed) {
        return trimmed.to_string();
    }
    let slug: String = {
        let mut out = String::new();
        let mut last_dash = true; // trims leading dashes like /^-/
        for ch in trimmed.to_lowercase().chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch);
                last_dash = false;
            } else if !last_dash {
                out.push('-');
                last_dash = true;
            }
        }
        while out.ends_with('-') {
            out.pop();
        }
        out
    };
    if known(&slug) {
        slug
    } else {
        trimmed.to_string()
    }
}

pub async fn providers_get(
    State(state): State<AppState>,
    Query(q): Query<ClientQuery>,
) -> Response {
    // The quota page fetches `/api/providers?page&pageSize&
    // accountStatus&sort` expecting the usage-eligible, paginated
    // client shape (providerOptions/pagination/totals). Without
    // this delegation it received every connection unfiltered and
    // no pagination, rendering ineligible cards with "Showing
    // 0-0 of 0". Bare `/api/providers` keeps the full-list shape.
    if q.page.is_some()
        || q.page_size.is_some()
        || q.account_status.is_some()
        || q.provider.is_some()
    {
        return providers_client_get(State(state), Query(q)).await;
    }
    let connections = match state.store.get_provider_connections(None, None) {
        Ok(c) => c,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch providers",
            );
        }
    };
    let nodes = state.store.get_provider_nodes(None).unwrap_or_default();
    let mut node_names: Map<String, Value> = Map::new();
    for n in &nodes {
        if let (Some(id), Some(name)) = (
            n.get("id").and_then(Value::as_str),
            n.get("name").and_then(Value::as_str),
        ) {
            if !id.is_empty() && !name.is_empty() {
                node_names.insert(id.to_string(), Value::String(name.to_string()));
            }
        }
    }
    let safe: Vec<Value> = connections
        .into_iter()
        .map(|c| {
            let provider = c
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let compatible = openproxy_core::constants::is_openai_compatible_provider(&provider)
                || openproxy_core::constants::is_anthropic_compatible_provider(&provider);
            // Resolve the display name before shaping consumes the row.
            let name = compatible.then(|| match c.get("name") {
                Some(v) if truthy(Some(v)) => v.clone(),
                _ => node_names
                    .get(&provider)
                    .cloned()
                    .or_else(|| {
                        c.get("providerSpecificData")
                            .and_then(|psd| psd.get("nodeName"))
                            .cloned()
                            .filter(|v| truthy(Some(v)))
                    })
                    .unwrap_or_else(|| Value::String(provider.clone())),
            });
            let mut shaped = response_shape(c);
            if let (Some(name), Value::Object(o)) = (name, &mut shaped) {
                o.insert("name".into(), name);
            }
            shaped
        })
        .collect();
    Json(json!({"connections": safe})).into_response()
}

pub async fn providers_post(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let store = &state.store;
    let provider = normalize_provider_id(body.get("provider").unwrap_or(&Value::Null));
    let proxy = p::normalize_proxy_config(&body);
    if let Some(e) = proxy.get("error") {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response();
    }
    // Proxy pool: sentinel -> null; else must exist.
    let pool_id: Option<String> = match p::proxy_pool_sentinel(body.get("proxyPoolId")) {
        Some(_) => None,
        None => match p::normalize_proxy_pool_id(body.get("proxyPoolId")) {
            None => None,
            Some(id) => match store.get_proxy_pool_by_id(&id) {
                Ok(Some(_)) => Some(id),
                _ => return err(StatusCode::BAD_REQUEST, "Proxy pool not found"),
            },
        },
    };

    let is_web_cookie = catalog::is_web_cookie_provider(&provider);
    let valid = !provider.is_empty()
        && (catalog::is_apikey_provider(&provider)
            || catalog::is_free_tier_provider(&provider)
            || catalog::supports_apikey_mode(&provider)
            || is_web_cookie
            || openproxy_core::constants::is_openai_compatible_provider(&provider)
            || openproxy_core::constants::is_anthropic_compatible_provider(&provider)
            || openproxy_core::constants::is_custom_embedding_provider(&provider)
        // B3 deployment providers (UI catalog, no oracle registry entry)
        || openproxy_providers::executors_deployment::DEPLOYMENT_PROVIDERS
            .contains(&provider.as_str()));
    if !valid {
        return err(StatusCode::BAD_REQUEST, "Invalid provider");
    }
    let api_key = body.get("apiKey").cloned().unwrap_or(Value::Null);
    let has_substitute = body
        .get("providerSpecificData")
        .and_then(|psd| psd.get("profile"))
        .is_some_and(|v| truthy(Some(v)))
        && (provider == "bedrock" || provider == "bedrock-xai");
    if !truthy(Some(&api_key)) && provider != "ollama-local" && !has_substitute {
        let label = if is_web_cookie {
            "Cookie value"
        } else {
            "API Key"
        };
        return err(StatusCode::BAD_REQUEST, &format!("{label} is required"));
    }
    let name = ["name", "displayName"]
        .iter()
        .find_map(|k| body.get(*k).filter(|v| truthy(Some(v))))
        .cloned();
    let Some(name) = name else {
        return err(StatusCode::BAD_REQUEST, "Name is required");
    };

    // providerSpecificData: ollama-local normalization is identity for
    // non-ollama providers (the port only special-cases ollama-local);
    // compatible nodes override from the node row.
    let mut psd: Map<String, Value> = match body.get("providerSpecificData") {
        Some(Value::Object(o)) => o.clone(),
        _ => Map::new(),
    };
    let node_kind = if openproxy_core::constants::is_openai_compatible_provider(&provider) {
        Some("OpenAI Compatible")
    } else if openproxy_core::constants::is_anthropic_compatible_provider(&provider) {
        Some("Anthropic Compatible")
    } else if openproxy_core::constants::is_custom_embedding_provider(&provider) {
        Some("Custom Embedding")
    } else {
        None
    };
    if let Some(kind) = node_kind {
        match store.get_provider_node_by_id(&provider) {
            Ok(Some(node)) => {
                psd = Map::new();
                let put = |psd: &mut Map<String, Value>, k: &str| {
                    if let Some(v) = node.get(k) {
                        psd.insert(k.to_string(), v.clone());
                    }
                };
                put(&mut psd, "prefix");
                if kind == "OpenAI Compatible" {
                    put(&mut psd, "apiType");
                }
                put(&mut psd, "baseUrl");
                if let Some(n) = node.get("name") {
                    psd.insert("nodeName".into(), n.clone());
                }
            }
            _ => return err(StatusCode::NOT_FOUND, &format!("{kind} node not found")),
        }
    }
    psd.insert(
        "connectionProxyEnabled".into(),
        proxy
            .get("connectionProxyEnabled")
            .cloned()
            .unwrap_or(Value::Bool(false)),
    );
    psd.insert(
        "connectionProxyUrl".into(),
        proxy
            .get("connectionProxyUrl")
            .cloned()
            .unwrap_or(Value::String(String::new())),
    );
    psd.insert(
        "connectionNoProxy".into(),
        proxy
            .get("connectionNoProxy")
            .cloned()
            .unwrap_or(Value::String(String::new())),
    );
    if let Some(id) = &pool_id {
        psd.insert("proxyPoolId".into(), Value::String(id.clone()));
    }

    let allow_overwrite = truthy(Some(&body.get("id").cloned().unwrap_or(Value::Null)))
        || body.get("allowOverwrite") == Some(&Value::Bool(true))
        || body.get("overwrite") == Some(&Value::Bool(true));
    let new_conn = json!({
        "provider": provider,
        "authType": if is_web_cookie { "cookie" } else { "apikey" },
        "name": name,
        "apiKey": if truthy(Some(&api_key)) { api_key } else { json!("") },
        "priority": body.get("priority").cloned().filter(|v| truthy(Some(v))).unwrap_or_else(|| json!(1)),
        "globalPriority": body.get("globalPriority").cloned().unwrap_or(Value::Null),
        "defaultModel": body.get("defaultModel").cloned().unwrap_or(Value::Null),
        "providerSpecificData": Value::Object(psd),
        "isActive": true,
        "testStatus": body.get("testStatus").cloned().filter(|v| truthy(Some(v))).unwrap_or_else(|| json!("unknown")),
        "allowOverwrite": allow_overwrite,
    });
    match store.create_provider_connection(&new_conn) {
        Ok(created) => (
            StatusCode::CREATED,
            Json(json!({"connection": response_shape(created)})),
        )
            .into_response(),
        Err(e) => {
            if let Some(rest) = e.strip_prefix("PROVIDER_NAME_CONFLICT\u{1f}") {
                let parts: Vec<&str> = rest.splitn(3, '\u{1f}').collect();
                if parts.len() == 3 {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "error": parts[2],
                            "code": "PROVIDER_NAME_CONFLICT",
                            "existingId": parts[0],
                            "existingName": parts[1],
                        })),
                    )
                        .into_response();
                }
            }
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to create provider",
            )
        }
    }
}

pub async fn provider_get(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.get_provider_connection_by_id(&id) {
        Ok(Some(c)) => Json(json!({"connection": response_shape(c)})).into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch connection",
        ),
    }
}

pub async fn provider_put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let store = &state.store;
    if let Some(resp) = crate::mock_routes::mode_only_put(&state, &id, &body).await {
        return resp;
    }
    let existing = match store.get_provider_connection_by_id(&id) {
        Ok(Some(c)) => c,
        Ok(None) => return err(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update connection",
            );
        }
    };
    // Proxy config: only when any of the three fields is present.
    let has_proxy_field = [
        "connectionProxyEnabled",
        "connectionProxyUrl",
        "connectionNoProxy",
    ]
    .iter()
    .any(|k| body.as_object().is_some_and(|o| o.contains_key(*k)));
    let (mut proxy_enabled, mut proxy_url, mut proxy_no) = (
        Value::Bool(false),
        Value::String(String::new()),
        Value::String(String::new()),
    );
    if has_proxy_field {
        let proxy = p::normalize_proxy_config(&body);
        if let Some(e) = proxy.get("error") {
            return (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response();
        }
        proxy_enabled = proxy
            .get("connectionProxyEnabled")
            .cloned()
            .unwrap_or(Value::Bool(false));
        proxy_url = proxy
            .get("connectionProxyUrl")
            .cloned()
            .unwrap_or(Value::String(String::new()));
        proxy_no = proxy
            .get("connectionNoProxy")
            .cloned()
            .unwrap_or(Value::String(String::new()));
    }
    // Proxy pool update.
    let (has_pool_field, pool_id): (bool, Option<String>) = {
        let obj = body.as_object();
        match obj.and_then(|o| o.get("proxyPoolId")) {
            None => (false, None),
            Some(v) => {
                if p::proxy_pool_sentinel(Some(v)).is_some() {
                    (true, None)
                } else {
                    match p::normalize_proxy_pool_id(Some(v)) {
                        None => (true, None),
                        Some(pid) => match store.get_proxy_pool_by_id(&pid) {
                            Ok(Some(_)) => (true, Some(pid)),
                            _ => return err(StatusCode::BAD_REQUEST, "Proxy pool not found"),
                        },
                    }
                }
            }
        }
    };

    let mut update: Map<String, Value> = Map::new();
    for k in [
        "name",
        "priority",
        "globalPriority",
        "defaultModel",
        "isActive",
        "testStatus",
        "lastError",
        "lastErrorAt",
    ] {
        if body.as_object().is_some_and(|o| o.contains_key(k)) {
            update.insert(k.to_string(), body.get(k).cloned().unwrap_or(Value::Null));
        }
    }
    if truthy(body.get("apiKey"))
        && existing.get("authType").and_then(Value::as_str) == Some("apikey")
    {
        update.insert("apiKey".into(), body.get("apiKey").cloned().unwrap());
    }

    let existing_psd = existing.get("providerSpecificData").cloned();
    let incoming_psd = body.get("providerSpecificData").cloned();
    let should_merge =
        existing_psd.is_some() || incoming_psd.is_some() || has_proxy_field || has_pool_field;
    if should_merge {
        let provider = existing
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let is_aws = catalog::uses_aws_credential_form(provider);
        let mut incoming = match &incoming_psd {
            Some(Value::Object(o)) => o.clone(),
            _ => Map::new(),
        };
        if is_aws && incoming.get("sessionToken") == Some(&Value::String(String::new())) {
            incoming.remove("sessionToken");
        }
        let mut merged = psd_merged(existing_psd.as_ref(), &Value::Object(incoming.clone()));
        if is_aws && incoming.get("sessionToken") == Some(&Value::Null) {
            if let Value::Object(o) = &mut merged {
                o.remove("sessionToken");
            }
        }
        if let Value::Object(o) = &mut merged {
            if has_proxy_field {
                o.insert("connectionProxyEnabled".into(), proxy_enabled);
                o.insert("connectionProxyUrl".into(), proxy_url);
                o.insert("connectionNoProxy".into(), proxy_no);
            }
            if has_pool_field {
                match &pool_id {
                    None => {
                        o.remove("proxyPoolId");
                    }
                    Some(pid) => {
                        o.insert("proxyPoolId".into(), Value::String(pid.clone()));
                    }
                }
            }
        }
        update.insert("providerSpecificData".into(), merged);
    }

    match store.update_provider_connection(&id, &Value::Object(update)) {
        Ok(Some(updated)) => Json(json!({"connection": response_shape(updated)})).into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update connection",
        ),
    }
}

pub async fn provider_delete(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.delete_provider_connection(&id) {
        Ok(true) => Json(json!({"message": "Connection deleted successfully"})).into_response(),
        Ok(false) => err(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to delete connection",
        ),
    }
}

#[derive(serde::Deserialize, Default)]
pub struct ClientQuery {
    pub provider: Option<String>,
    #[serde(rename = "accountStatus")]
    pub account_status: Option<String>,
    pub sort: Option<String>,
    pub page: Option<String>,
    #[serde(rename = "pageSize")]
    pub page_size: Option<String>,
}

pub async fn providers_client_get(
    State(state): State<AppState>,
    Query(q): Query<ClientQuery>,
) -> Response {
    let all = match state.store.get_provider_connections(None, None) {
        Ok(c) => c,
        Err(_) => {
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch providers",
            );
        }
    };
    // Move/filter in place: each stage used to deep-clone every
    // surviving connection row (eligible -> provider -> account -> sort).
    let mut eligible: Vec<Value> = all
        .into_iter()
        .filter(|c| p::is_usage_eligible(c, catalog::USAGE_SUPPORTED, catalog::USAGE_APIKEY))
        .collect();
    let eligible_total = eligible.len();
    let provider_options: Vec<String> = {
        let mut seen: Vec<&str> = eligible
            .iter()
            .filter_map(|c| c.get("provider").and_then(Value::as_str))
            .collect();
        seen.sort_unstable();
        seen.dedup();
        seen.into_iter().map(str::to_string).collect()
    };
    let provider_filter = q
        .provider
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all".to_string());
    if provider_filter != "all" {
        eligible.retain(|c| {
            c.get("provider").and_then(Value::as_str) == Some(provider_filter.as_str())
        });
    }
    let provider_filtered_total = eligible.len();
    let status_filter = q
        .account_status
        .clone()
        .unwrap_or_else(|| "all".to_string());
    if status_filter == "active" || status_filter == "inactive" {
        let want_active = status_filter == "active";
        eligible.retain(|c| c.get("isActive").is_none_or(|v| truthy(Some(v))) == want_active);
    }
    let sort = q.sort.clone().unwrap_or_else(|| "priority".to_string());
    p::sort_connections_in_place(&mut eligible, &sort, catalog::USAGE_SUPPORTED);
    let sorted = eligible;
    let page_value = q.page.as_ref().map(|s| Value::String(s.clone()));
    let page = p::parse_positive_int(page_value.as_ref(), 1) as usize;
    let page_size_value = q.page_size.as_ref().map(|s| Value::String(s.clone()));
    let page_size_raw = p::parse_positive_int(page_size_value.as_ref(), 20) as usize;
    let page_size = page_size_raw.min(500);
    let total = sorted.len();
    let total_pages = if page_size == 0 {
        1
    } else {
        total.div_ceil(page_size).max(1)
    };
    let current_page = page.min(total_pages);
    let offset = (current_page - 1) * page_size;
    let page_items: Vec<Value> = sorted
        .iter()
        .skip(offset)
        .take(page_size)
        .map(p::sanitize)
        .collect();
    Json(json!({
        "connections": page_items,
        "providerOptions": provider_options,
        "pagination": {"page": current_page, "pageSize": page_size, "total": total, "totalPages": total_pages},
        "totals": {
            "eligibleConnections": eligible_total,
            "providerFilteredConnections": provider_filtered_total,
        },
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_shape_strips_credentials_and_keeps_other_fields() {
        let shaped = response_shape(json!({
            "id": "c1", "provider": "openai", "name": "Key",
            "apiKey": "secret", "accessToken": "a", "refreshToken": "r",
            "idToken": "i", "providerSpecificData": {"baseUrl": "https://x"},
        }));
        assert_eq!(shaped["id"], json!("c1"));
        assert_eq!(shaped["name"], json!("Key"));
        assert_eq!(
            shaped["providerSpecificData"]["baseUrl"],
            json!("https://x")
        );
        for k in ["apiKey", "accessToken", "refreshToken", "idToken"] {
            assert!(shaped.get(k).is_none(), "{k} stripped");
        }
        // Non-object rows pass through unchanged.
        assert_eq!(response_shape(json!("raw")), json!("raw"));
    }

    #[test]
    fn response_shape_strips_aws_session_token_only() {
        assert!(catalog::uses_aws_credential_form("bedrock"));
        let shaped = response_shape(json!({
            "provider": "bedrock",
            "providerSpecificData": {"sessionToken": "s", "region": "us"},
        }));
        assert_eq!(shaped["providerSpecificData"]["region"], json!("us"));
        assert!(shaped["providerSpecificData"].get("sessionToken").is_none());
    }
}
