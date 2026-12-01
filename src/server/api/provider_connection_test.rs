use std::time::Duration;

use axum::{
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{Duration as ChronoDuration, Utc};
use reqwest::{Client, Proxy, RequestBuilder};
use serde::Serialize;
use serde_json::{json, Value};
use url::Url;

use crate::core::model::catalog::provider_catalog;
use crate::server::state::AppState;
use crate::types::ProviderConnection;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const PROXY_TEST_TIMEOUT: Duration = Duration::from_secs(8);
const TOKEN_EXPIRY_BUFFER_SECS: i64 = 5 * 60;
const OLLAMA_LOCAL_DEFAULT_HOST: &str = "http://localhost:11434";

const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_TOKEN_URL: &str = "https://api.anthropic.com/v1/oauth/token";
const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CODEX_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const GEMINI_CLIENT_ID: &str =
    "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com";
const ANTIGRAVITY_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const KIRO_SOCIAL_REFRESH_URL: &str = "https://prod.us-east-1.auth.desktop.kiro.dev/refreshToken";
const CLINE_REFRESH_URL: &str = "https://api.cline.bot/api/v1/auth/refresh";
const CLINE_USERS_ME_URL: &str = "https://api.cline.bot/api/v1/users/me";
/// gemini-cli and antigravity do not talk to the identity endpoint — the
/// service they actually hold a quota against is Cloud Code Assist, so that is
/// what the test probes (testUtils.js:172-215).
const CLOUD_CODE_ASSIST_TEST_URL: &str =
    "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";
const CLOUD_CODE_ASSIST_TEST_BODY: &str = r#"{"metadata":{"ideType":"IDE_UNSPECIFIED","platform":"PLATFORM_UNSPECIFIED","pluginType":"GEMINI"}}"#;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderTestResponse {
    valid: bool,
    error: Option<String>,
    refreshed: bool,
}

#[derive(Debug, Clone, Default)]
struct EffectiveProxy {
    connection_proxy_enabled: bool,
    connection_proxy_url: String,
    connection_no_proxy: String,
    vercel_relay_url: Option<String>,
}

#[derive(Debug, Clone)]
struct RefreshResult {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
}

#[derive(Debug)]
struct ConnectionTestResult {
    valid: bool,
    /// Hard failure — the credential is no good.
    error: Option<String>,
    refreshed: bool,
    new_tokens: Option<RefreshResult>,
    /// Soft failure — the credential is good but the account needs attention
    /// (9router's `result.warning`), e.g. Grok CLI's 402 spending limit.
    soft_error: Option<String>,
}

#[derive(Debug)]
struct PreparedRequest {
    method: Method,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<PreparedBody>,
}

#[derive(Debug)]
enum PreparedBody {
    Json(Value),
    Form(Vec<(String, String)>),
}

pub(super) async fn test_provider_connection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(response) = super::require_dashboard_or_management_api_key(&headers, &state) {
        return response;
    }

    let Some(connection) = state
        .db
        .snapshot()
        .provider_connections
        .iter()
        .find(|connection| connection.id == id)
        .cloned()
    else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Connection not found" })),
        )
            .into_response();
    };

    let effective_proxy = resolve_effective_proxy(&state, &connection);
    if effective_proxy.connection_proxy_enabled
        && !effective_proxy.connection_proxy_url.is_empty()
        && effective_proxy.vercel_relay_url.is_none()
    {
        if let Err(error) = test_proxy_url(&effective_proxy.connection_proxy_url).await {
            persist_test_result(
                &state,
                &connection.id,
                ConnectionTestResult {
                    valid: false,
                    error: Some(error.clone()),
                    refreshed: false,
                    new_tokens: None,
                    soft_error: None,
                },
            )
            .await;

            return Json(ProviderTestResponse {
                valid: false,
                error: Some(error),
                refreshed: false,
            })
            .into_response();
        }
    }

    let auth_type = connection.auth_type.trim().to_ascii_lowercase();
    let result = if matches!(auth_type.as_str(), "apikey" | "api_key" | "cookie") {
        test_api_key_connection(&state, &connection, &effective_proxy).await
    } else {
        test_oauth_connection(&state, &connection, &effective_proxy).await
    };

    persist_test_result(&state, &connection.id, result).await
}

/// 9router's `updateData` block (testUtils.js:863-872) — the columns a test
/// result writes back. A soft-accepted status (Grok CLI's 402 spending limit)
/// keeps `test_status` "active" but still records the operator warning, so the
/// dashboard shows a green connection with something to act on instead of
/// dropping the message on the floor.
fn test_result_persistence(
    result: &ConnectionTestResult,
    now: &str,
) -> (Option<String>, Option<String>, &'static str) {
    let test_status = if result.valid { "active" } else { "error" };
    let last_error = if result.valid {
        result.soft_error.clone().or_else(|| result.error.clone())
    } else {
        result.error.clone()
    };
    let last_error_at = if result.valid {
        last_error.as_ref().map(|_| now.to_string())
    } else {
        Some(now.to_string())
    };
    (last_error, last_error_at, test_status)
}

async fn persist_test_result(
    state: &AppState,
    connection_id: &str,
    result: ConnectionTestResult,
) -> Response {
    // 9router's route returns the soft message in `error` alongside
    // `valid: true` (route.js:14-18), so the HTTP body and the stored
    // warning come from the same value.
    let error = result.soft_error.clone().or_else(|| result.error.clone());
    let refreshed = result.refreshed;
    let new_tokens = result.new_tokens.clone();
    let (last_error, last_error_at, test_status) =
        test_result_persistence(&result, &Utc::now().to_rfc3339());

    let connection_id = connection_id.to_string();
    let _ = state
        .db
        .update(|db| {
            let Some(connection) = db
                .provider_connections
                .iter_mut()
                .find(|connection| connection.id == connection_id)
            else {
                return;
            };

            connection.test_status = Some(test_status.to_string());
            connection.last_error = last_error.clone();
            connection.last_error_at = last_error_at.clone();
            // A green Test is a re-enable: 9router expands any write landing on
            // "active" into a full health reset (connectionsRepo.js:15-33), so a
            // connection that had been locked by a 429 becomes routable again
            // instead of waiting the cooldown out. `last_error` above is the
            // patch's own value and survives the reset untouched.
            crate::core::account_fallback::reset_health_state_on_activation(connection);
            connection.updated_at = Some(Utc::now().to_rfc3339());

            if let Some(tokens) = &new_tokens {
                connection.access_token = Some(tokens.access_token.clone());
                if let Some(refresh_token) = &tokens.refresh_token {
                    connection.refresh_token = Some(refresh_token.clone());
                }
                if let Some(expires_in) = tokens.expires_in {
                    connection.expires_in = Some(expires_in);
                    connection.expires_at =
                        Some((Utc::now() + ChronoDuration::seconds(expires_in)).to_rfc3339());
                }
            }
        })
        .await;

    Json(ProviderTestResponse {
        valid: result.valid,
        error,
        refreshed,
    })
    .into_response()
}

async fn test_oauth_connection(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
) -> ConnectionTestResult {
    if connection
        .access_token
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .is_empty()
    {
        return invalid("No access token");
    }

    let token_expired = is_token_expired(connection);
    let mut access_token = connection.access_token.clone().unwrap_or_default();
    let mut refreshed = false;
    let mut new_tokens = None;

    if is_refreshable_provider(&connection.provider) && token_expired {
        if let Some(refresh_token) = connection
            .refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            match refresh_oauth_token(connection, refresh_token, effective_proxy).await {
                Ok(tokens) => {
                    access_token = tokens.access_token.clone();
                    refreshed = true;
                    new_tokens = Some(tokens);
                }
                Err(_) if is_check_expiry_provider(&connection.provider) => {
                    return invalid("Token expired and refresh failed");
                }
                Err(_) => {}
            }
        } else if is_check_expiry_provider(&connection.provider) {
            return invalid("Token expired");
        }
    }

    if is_check_expiry_provider(&connection.provider) {
        if refreshed {
            return ConnectionTestResult {
                valid: true,
                error: None,
                refreshed,
                new_tokens,
                soft_error: None,
            };
        }

        if token_expired {
            return invalid("Token expired");
        }

        return ConnectionTestResult {
            valid: true,
            error: None,
            refreshed: false,
            new_tokens: None,
            soft_error: None,
        };
    }

    if uses_token_exists_shortcut(&connection.provider) {
        return ConnectionTestResult {
            valid: true,
            error: None,
            refreshed,
            new_tokens,
            soft_error: None,
        };
    }

    if matches!(connection.provider.as_str(), "gemini-cli" | "antigravity") {
        let initial =
            probe_cloud_code_assist_access(state, connection, &access_token, effective_proxy).await;
        if initial.valid {
            return ConnectionTestResult {
                valid: true,
                error: None,
                refreshed,
                new_tokens,
                soft_error: None,
            };
        }

        // A 401 here is the only status worth a second mint — the other
        // failures (403, 429, 5xx) are the account's, not the token's.
        let Some(refresh_token) = connection
            .refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return invalid(&initial.error);
        };
        if initial.status != 401 || refreshed {
            return invalid(&initial.error);
        }

        let tokens = match refresh_oauth_token(connection, refresh_token, effective_proxy).await {
            Ok(tokens) if !tokens.access_token.is_empty() => tokens,
            _ => return invalid("Token invalid or revoked"),
        };
        let retry = probe_cloud_code_assist_access(
            state,
            connection,
            &tokens.access_token,
            effective_proxy,
        )
        .await;

        return ConnectionTestResult {
            valid: retry.valid,
            error: (!retry.valid).then_some(retry.error),
            refreshed: true,
            new_tokens: Some(tokens),
            soft_error: None,
        };
    }

    if connection.provider == "cline" {
        let initial = probe_cline_access_token(state, effective_proxy, &access_token).await;
        if initial.valid || initial.error.as_deref() != Some("Token invalid or revoked") {
            return ConnectionTestResult {
                valid: initial.valid,
                error: initial.error,
                refreshed,
                new_tokens,
                soft_error: None,
            };
        }

        let Some(refresh_token) = connection
            .refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return ConnectionTestResult {
                valid: false,
                error: Some("Token invalid or revoked".to_string()),
                refreshed,
                new_tokens,
                soft_error: None,
            };
        };

        match refresh_cline_token(refresh_token, effective_proxy).await {
            Ok(tokens) => {
                let access_token = tokens.access_token.clone();
                let retry = probe_cline_access_token(state, effective_proxy, &access_token).await;
                ConnectionTestResult {
                    valid: retry.valid,
                    error: retry.error,
                    refreshed: retry.valid,
                    new_tokens: if retry.valid { Some(tokens) } else { None },
                    soft_error: None,
                }
            }
            Err(_) => invalid("Token invalid or revoked"),
        }
    } else {
        let request = oauth_probe_request(&connection.provider, &access_token);
        match request {
            Some(request) => {
                let response =
                    execute_request(state, &connection.provider, effective_proxy, request).await;
                let accepted = match response {
                    Ok(response) => response,
                    Err(error) => return invalid(&error),
                };

                // 9router classifies on the status alone (testUtils.js:137-159).
                // The body-text gate this replaced was narrower than
                // `acceptStatuses`, so a grok-cli account out of credits (402)
                // was stored as a hard "error" and a codex 400 that did not
                // echo the probe body was misread as a revoked token.
                let (valid, soft_error, error) =
                    classify_oauth_probe(&connection.provider, accepted.status().as_u16());

                ConnectionTestResult {
                    valid,
                    error,
                    refreshed,
                    new_tokens,
                    soft_error,
                }
            }
            None => invalid("Provider test not supported"),
        }
    }
}

async fn test_api_key_connection(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
) -> ConnectionTestResult {
    if is_openai_compatible_provider(&connection.provider) {
        let Some(base_url) = provider_specific_string(connection, "baseUrl") else {
            return invalid("Missing base URL");
        };
        let response = execute_request(
            state,
            &connection.provider,
            effective_proxy,
            PreparedRequest {
                method: Method::GET,
                url: format!("{}/models", base_url.trim_end_matches('/')),
                headers: vec![(
                    "Authorization".to_string(),
                    format!("Bearer {}", connection.api_key.clone().unwrap_or_default()),
                )],
                body: None,
            },
        )
        .await;
        return compatible_result(response, "Invalid API key or base URL");
    }

    if is_anthropic_compatible_provider(&connection.provider) {
        let Some(base_url) = provider_specific_string(connection, "baseUrl") else {
            return invalid("Missing base URL");
        };
        let api_key = connection.api_key.clone().unwrap_or_default();
        let response = execute_request(
            state,
            &connection.provider,
            effective_proxy,
            anthropic_compatible_messages_request(connection, &base_url, &api_key),
        )
        .await;
        return match response {
            Ok(response) => {
                let valid = anthropic_compatible_is_valid(response.status().as_u16());
                ConnectionTestResult {
                    valid,
                    error: (!valid).then(|| "Invalid API key or base URL".to_string()),
                    refreshed: false,
                    new_tokens: None,
                    soft_error: None,
                }
            }
            Err(error) => invalid(&error),
        };
    }

    let response = match connection.provider.as_str() {
        "cloudflare-ai" => test_cloudflare_ai_connection(state, connection, effective_proxy).await,
        "azure" => test_azure_connection(state, connection, effective_proxy).await,
        "openai" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.openai.com/v1/models",
                "Invalid API key",
            )
            .await
        }
        "anthropic" => {
            anthropic_first_party_test(
                state,
                connection,
                effective_proxy,
                "https://api.anthropic.com/v1/messages",
                "claude-3-haiku-20240307",
            )
            .await
        }
        "gemini" => test_gemini_api_key_connection(state, connection, effective_proxy).await,
        "openrouter" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://openrouter.ai/api/v1/auth/key",
                "Invalid API key",
            )
            .await
        }
        "glm" => {
            anthropic_like_status_test(
                state,
                connection,
                effective_proxy,
                "https://api.z.ai/api/anthropic/v1/messages",
                "glm-4.7",
                "Invalid API key",
            )
            .await
        }
        "glm-cn" => {
            openai_chat_status_test(
                state,
                connection,
                effective_proxy,
                "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions",
                "glm-4.7",
                "Invalid API key",
            )
            .await
        }
        "minimax" => {
            bearer_anthropic_like_status_test(
                state,
                connection,
                effective_proxy,
                "https://api.minimax.io/anthropic/v1/messages",
                "minimax-m2",
                "Invalid API key",
            )
            .await
        }
        "minimax-cn" => {
            bearer_anthropic_like_status_test(
                state,
                connection,
                effective_proxy,
                "https://api.minimaxi.com/anthropic/v1/messages",
                "minimax-m2",
                "Invalid API key",
            )
            .await
        }
        "kimi" => {
            anthropic_like_status_test(
                state,
                connection,
                effective_proxy,
                "https://api.kimi.com/coding/v1/messages",
                "kimi-latest",
                "Invalid API key",
            )
            .await
        }
        "alicode" => {
            openai_chat_status_test(
                state,
                connection,
                effective_proxy,
                "https://coding.dashscope.aliyuncs.com/v1/chat/completions",
                &default_catalog_model("alicode"),
                "Invalid API key",
            )
            .await
        }
        "alicode-intl" => {
            openai_chat_status_test(
                state,
                connection,
                effective_proxy,
                "https://coding-intl.dashscope.aliyuncs.com/v1/chat/completions",
                &default_catalog_model("alicode-intl"),
                "Invalid API key",
            )
            .await
        }
        "volcengine-ark" => {
            openai_chat_status_test(
                state,
                connection,
                effective_proxy,
                "https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions",
                &default_catalog_model("volcengine-ark"),
                "Invalid API key",
            )
            .await
        }
        "byteplus" => {
            openai_chat_status_test(
                state,
                connection,
                effective_proxy,
                "https://ark.ap-southeast.bytepluses.com/api/coding/v3/chat/completions",
                &default_catalog_model("byteplus"),
                "Invalid API key",
            )
            .await
        }
        "deepseek" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.deepseek.com/models",
                "Invalid API key",
            )
            .await
        }
        "muse" => {
            // 9router registry/muse.js validateUrl (/v1/models). Subscription
            // keys also carry x-api-version via museHeaders; sending it for
            // pay-as-you-go keys too is harmless.
            let response = execute_request(
                state,
                &connection.provider,
                effective_proxy,
                PreparedRequest {
                    method: Method::GET,
                    url: "https://api.meta.ai/v1/models".to_string(),
                    headers: vec![
                        (
                            "Authorization".to_string(),
                            format!("Bearer {}", connection.api_key.clone().unwrap_or_default()),
                        ),
                        ("x-api-version".to_string(), "1.0.0".to_string()),
                    ],
                    body: None,
                },
            )
            .await;
            compatible_result(response, "Invalid API key")
        }
        "groq" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.groq.com/openai/v1/models",
                "Invalid API key",
            )
            .await
        }
        "mistral" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.mistral.ai/v1/models",
                "Invalid API key",
            )
            .await
        }
        "xai" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.x.ai/v1/models",
                "Invalid API key",
            )
            .await
        }
        "nvidia" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://integrate.api.nvidia.com/v1/models",
                "Invalid API key",
            )
            .await
        }
        "perplexity" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.perplexity.ai/models",
                "Invalid API key",
            )
            .await
        }
        "together" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.together.xyz/v1/models",
                "Invalid API key",
            )
            .await
        }
        "fireworks" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.fireworks.ai/inference/v1/models",
                "Invalid API key",
            )
            .await
        }
        "cerebras" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.cerebras.ai/v1/models",
                "Invalid API key",
            )
            .await
        }
        "cohere" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.cohere.ai/v1/models",
                "Invalid API key",
            )
            .await
        }
        "nebius" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.studio.nebius.ai/v1/models",
                "Invalid API key",
            )
            .await
        }
        "siliconflow" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.siliconflow.com/v1/models",
                "Invalid API key",
            )
            .await
        }
        "hyperbolic" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.hyperbolic.xyz/v1/models",
                "Invalid API key",
            )
            .await
        }
        "ollama" => test_ollama_connection(connection).await,
        "ollama-local" => test_ollama_local_connection(state, connection, effective_proxy).await,
        "deepgram" => {
            simple_get_token_test(
                state,
                connection,
                effective_proxy,
                "https://api.deepgram.com/v1/projects",
                "Token",
                "Invalid API key",
            )
            .await
        }
        "assemblyai" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.assemblyai.com/v1/account",
                "Invalid API key",
            )
            .await
        }
        "nanobanana" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://api.nanobananaapi.ai/v1/models",
                "Invalid API key",
            )
            .await
        }
        "chutes" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://llm.chutes.ai/v1/models",
                "Invalid API key",
            )
            .await
        }
        // runcrate's public /v1/models answers 200 for any key, so the generic
        // {base}/models fallback below would rubber-stamp a bad credential.
        // 9router registry/runcrate.js:24 validates against the billing
        // balance endpoint instead (Bearer, valid when the GET succeeds).
        "runcrate" | "rc" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://www.runcrate.ai/api/v1/billing/balance",
                "Invalid API key",
            )
            .await
        }
        // 9router registry/sensenova.js:21 — validateUrl is the standard
        // OpenAI-style /v1/models bearer probe.
        "sensenova" => {
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                "https://token.sensenova.cn/v1/models",
                "Invalid API key",
            )
            .await
        }
        "xiaomi-tokenplan" => {
            let region =
                provider_specific_string(connection, "region").unwrap_or("sgp".to_string());
            let base = match region.as_str() {
                "cn" => "https://token-plan-cn.xiaomimimo.com/v1",
                "ams" => "https://token-plan-ams.xiaomimimo.com/v1",
                _ => "https://token-plan-sgp.xiaomimimo.com/v1",
            };
            simple_get_bearer_test(
                state,
                connection,
                effective_proxy,
                &format!("{base}/models"),
                "Invalid API key",
            )
            .await
        }
        "grok-web" => test_grok_web_connection(state, connection, effective_proxy).await,
        "perplexity-web" => {
            test_perplexity_web_connection(state, connection, effective_proxy).await
        }
        "chatgpt-web" | "cg" => {
            test_chatgpt_web_connection(state, connection, effective_proxy).await
        }
        "deepseek-web" | "ds-web" => {
            test_deepseek_web_connection(state, connection, effective_proxy).await
        }
        "uc-web" | "uc" => test_uc_web_connection(state, connection, effective_proxy).await,
        "opencode-go" => {
            openai_chat_status_test(
                state,
                connection,
                effective_proxy,
                "https://opencode.ai/inference/go/openai/v1/chat/completions",
                "deepseek-v4-flash",
                "Invalid API key",
            )
            .await
        }
        // 9router testUtils.js:591-608 — Command Code's only meaningful probe
        // is GET /alpha/whoami?limits=1 (the generate endpoint is an NDJSON
        // chat stream, not a models listing). valid = res.ok; 401/403 →
        // "Invalid API key", anything else → "Command Code API error (n)".
        "commandcode" => {
            let request = PreparedRequest {
                method: Method::GET,
                url: "https://api.commandcode.ai/alpha/whoami?limits=1".to_string(),
                headers: vec![
                    (
                        "Authorization".to_string(),
                        format!("Bearer {}", connection.api_key.clone().unwrap_or_default()),
                    ),
                    ("Accept".to_string(), "application/json".to_string()),
                ],
                body: None,
            };
            match execute_request(state, &connection.provider, effective_proxy, request).await {
                Ok(response) => {
                    let status = response.status().as_u16();
                    let valid = (200..300).contains(&status);
                    ConnectionTestResult {
                        valid,
                        error: if valid {
                            None
                        } else if status == 401 || status == 403 {
                            Some("Invalid API key".to_string())
                        } else {
                            Some(format!("Command Code API error ({status})"))
                        },
                        refreshed: false,
                        new_tokens: None,
                        soft_error: None,
                    }
                }
                Err(error) => invalid(&error),
            }
        }
        // AWS Bedrock: SigV4-signed control-plane probe
        // (GET bedrock.{region}.amazonaws.com/foundation-models, service
        // `bedrock`). The generic {base}/models fallback cannot express
        // SigV4 and would dial the literal `{region}` template host.
        "bedrock" | "bedrock-xai" | "br" | "brx" | "aws-bedrock" | "bedrock-grok" => {
            // Aliases resolve to the canonical id so the wire format is right
            // even if a connection was stored under "br"/"brx".
            let canonical = match connection.provider.as_str() {
                "br" | "aws-bedrock" => "bedrock",
                "brx" | "bedrock-grok" => "bedrock-xai",
                other => other,
            };
            let executor = match crate::core::executor::BedrockExecutor::new(
                state.client_pool.clone(),
                canonical.to_string(),
            ) {
                Ok(e) => e,
                Err(e) => return invalid(&e.to_string()),
            };
            // No-redirect client: a 3xx would replay the signed probe —
            // including x-amz-security-token — at whatever origin it names.
            let probe_client = match reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()
            {
                Ok(c) => c,
                Err(e) => return invalid(&e.to_string()),
            };
            match executor.probe_credentials(connection, &probe_client).await {
                Ok(_) => ConnectionTestResult {
                    valid: true,
                    error: None,
                    refreshed: false,
                    new_tokens: None,
                    soft_error: None,
                },
                Err(e) => invalid(&e.to_string()),
            }
        }
        // 9router probes several API-key providers this table has no arm for
        // (alims-intl, blackbox, chutes, codebuddy-cn, grok-web, llm7, …), and
        // they used to fall into "not supported" — so their test always failed
        // and every one of them looked broken in the dashboard.
        //
        // Rather than a hand-written URL per provider, fall back to the one
        // probe every OpenAI-compatible provider exposes: GET {base}/models
        // with the connection's own key. The base URL comes from the provider's
        // configured entry, so this cannot drift from what the executor dials —
        // the failure mode behind the oauth probe arms fixed earlier.
        _ => {
            let Some(base) = generic_probe_base_url(connection) else {
                return invalid("Provider test not supported");
            };
            let api_key = connection.api_key.clone().unwrap_or_default();
            let request = PreparedRequest {
                method: Method::GET,
                url: format!("{}/models", base.trim_end_matches('/')),
                headers: vec![
                    ("Authorization".to_string(), format!("Bearer {api_key}")),
                    ("Accept".to_string(), "application/json".to_string()),
                ],
                body: None,
            };
            status_test_excluding(
                state,
                connection,
                effective_proxy,
                request,
                &[StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN],
                "Invalid API key",
            )
            .await
        }
    };

    response
}

async fn test_cloudflare_ai_connection(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
) -> ConnectionTestResult {
    let Some(account_id) = provider_specific_string(connection, "accountId") else {
        return invalid("Missing Account ID");
    };

    let request = PreparedRequest {
        method: Method::POST,
        url: format!(
            "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/v1/chat/completions"
        ),
        headers: authorization_headers(connection),
        body: Some(PreparedBody::Json(json!({
            "model": default_catalog_model("cloudflare-ai"),
            "messages": [{ "role": "user", "content": "test" }],
            "max_tokens": 1
        }))),
    };

    match execute_request(state, &connection.provider, effective_proxy, request).await {
        Ok(response) => {
            let valid = !matches!(
                response.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
            );
            ConnectionTestResult {
                valid,
                error: if valid {
                    None
                } else {
                    Some("Invalid API token or Account ID".to_string())
                },
                refreshed: false,
                new_tokens: None,
                soft_error: None,
            }
        }
        Err(error) => invalid(&error),
    }
}

async fn test_azure_connection(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
) -> ConnectionTestResult {
    let endpoint = provider_specific_string(connection, "azureEndpoint").unwrap_or_default();
    let deployment = provider_specific_string(connection, "deployment")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "gpt-4".to_string());
    let api_version = provider_specific_string(connection, "apiVersion")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "2024-10-01-preview".to_string());
    let url = format!(
        "{}/openai/deployments/{deployment}/chat/completions?api-version={api_version}",
        endpoint.trim_end_matches('/')
    );

    let mut headers = vec![
        (
            "api-key".to_string(),
            connection.api_key.clone().unwrap_or_default(),
        ),
        ("Content-Type".to_string(), "application/json".to_string()),
    ];
    if let Some(organization) = provider_specific_string(connection, "organization") {
        headers.push(("OpenAI-Organization".to_string(), organization));
    }

    let request = PreparedRequest {
        method: Method::POST,
        url,
        headers,
        body: Some(PreparedBody::Json(json!({
            "messages": [{ "role": "user", "content": "test" }],
            "max_completion_tokens": 1
        }))),
    };

    match execute_request(state, &connection.provider, effective_proxy, request).await {
        Ok(response) => {
            let valid = !matches!(
                response.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            );
            ConnectionTestResult {
                valid,
                error: if valid {
                    None
                } else {
                    Some("Invalid API key or Azure configuration".to_string())
                },
                refreshed: false,
                new_tokens: None,
                soft_error: None,
            }
        }
        Err(error) => invalid(&error),
    }
}

async fn test_gemini_api_key_connection(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
) -> ConnectionTestResult {
    let api_key = connection.api_key.clone().unwrap_or_default();
    let request = PreparedRequest {
        method: Method::GET,
        url: format!("https://generativelanguage.googleapis.com/v1/models?key={api_key}"),
        headers: vec![],
        body: None,
    };
    match execute_request(state, &connection.provider, effective_proxy, request).await {
        Ok(response) => ConnectionTestResult {
            valid: response.status().is_success(),
            error: if response.status().is_success() {
                None
            } else {
                Some("Invalid API key".to_string())
            },
            refreshed: false,
            new_tokens: None,
            soft_error: None,
        },
        Err(error) => invalid(&error),
    }
}

async fn test_ollama_local_connection(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
) -> ConnectionTestResult {
    let host = provider_specific_string(connection, "baseUrl")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OLLAMA_LOCAL_DEFAULT_HOST.to_string());

    let request = PreparedRequest {
        method: Method::GET,
        url: format!("{}/api/tags", host.trim_end_matches('/')),
        headers: vec![],
        body: None,
    };

    match execute_request(state, &connection.provider, effective_proxy, request).await {
        Ok(response) => ConnectionTestResult {
            valid: response.status().is_success(),
            error: if response.status().is_success() {
                None
            } else {
                Some(format!(
                    "Ollama not reachable at {}",
                    host.trim_end_matches('/')
                ))
            },
            refreshed: false,
            new_tokens: None,
            soft_error: None,
        },
        Err(_) => invalid(&format!(
            "Ollama not reachable at {}",
            host.trim_end_matches('/')
        )),
    }
}

/// 9router's `ollama` arm is the one API-key probe that calls bare `fetch`
/// (testUtils.js:691-693) — not `fetchWithConnectionProxy`. It therefore
/// inherits neither the connection proxy / Vercel relay nor the 15 s abort
/// signal that `fetchWithConnectionProxy` bolts on, so this arm builds its own
/// client instead of going through `execute_request`.
async fn test_ollama_connection(connection: &ProviderConnection) -> ConnectionTestResult {
    let client = ollama_probe_client();
    match build_direct_request(&client, ollama_probe_request(connection))
        .send()
        .await
    {
        Ok(response) => ConnectionTestResult {
            valid: response.status().is_success(),
            error: (!response.status().is_success()).then(|| "Invalid API key".to_string()),
            refreshed: false,
            new_tokens: None,
            soft_error: None,
        },
        Err(error) => invalid(&error.to_string()),
    }
}

fn ollama_probe_client() -> Client {
    // No `.timeout(DEFAULT_TIMEOUT)`: a bare `reqwest::Client::new()` is what
    // makes this arm's request unbounded, matching `fetch` without an
    // `AbortSignal`.
    Client::new()
}

fn ollama_probe_request(connection: &ProviderConnection) -> PreparedRequest {
    PreparedRequest {
        method: Method::GET,
        url: "https://ollama.com/api/tags".to_string(),
        headers: vec![(
            "Authorization".to_string(),
            format!("Bearer {}", connection.api_key.clone().unwrap_or_default()),
        )],
        body: None,
    }
}

async fn test_grok_web_connection(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
) -> ConnectionTestResult {
    // webIdentity.js `grok-web` probe parity: GET /api/auth/session with the
    // raw pasted credential as the Cookie header (upstream sends the blob
    // verbatim) and the wreq UA. `status == "authenticated"` proves the sso
    // session; anything else is rejected/unknown.
    //
    // Upstream tries grokTlsFetch (wreq-js chrome_146 session) FIRST and only
    // falls back to plain fetch when the TLS client is unavailable
    // (webIdentity.js:131-135). Rust ports that order: wreq impersonation →
    // reqwest fallback, but only on transport error — an HTTP response
    // (including a Cloudflare challenge) is a definitive answer either way.
    let raw_credential = connection.api_key.clone().unwrap_or_default();
    let cookie_value = crate::core::utils::web_cookie::strip_cookie_input_prefix(&raw_credential);
    let user_agent = crate::core::executor::GROK_WEB_USER_AGENT.to_string();

    let mut tls_headers = HeaderMap::new();
    for (name, value) in [
        (axum::http::header::ACCEPT, "application/json"),
        (axum::http::header::COOKIE, cookie_value.as_str()),
        (axum::http::header::ORIGIN, "https://grok.com"),
        (axum::http::header::REFERER, "https://grok.com/"),
        (axum::http::header::USER_AGENT, user_agent.as_str()),
    ] {
        if let Ok(v) = axum::http::HeaderValue::from_str(value) {
            tls_headers.insert(name, v);
        }
    }
    let tls_proxy = if effective_proxy.connection_proxy_enabled
        && !effective_proxy.connection_proxy_url.is_empty()
    {
        Some(crate::core::proxy::ProxyTarget {
            url: effective_proxy.connection_proxy_url.clone(),
            no_proxy: effective_proxy.connection_no_proxy.clone(),
            strict_proxy: false,
            pool_id: None,
            label: None,
            rtt_ms: None,
        })
    } else {
        None
    };
    if let Ok(resp) = crate::core::executor::grok_tls::request(
        Method::GET,
        "https://grok.com/api/auth/session",
        tls_headers,
        None,
        DEFAULT_TIMEOUT,
        tls_proxy.as_ref(),
    )
    .await
    {
        let code = resp.status;
        if code == 401 || code == 403 {
            return invalid("sso cookie is invalid or expired");
        }
        if !(200..300).contains(&code) {
            return invalid(&format!("Grok returned HTTP {code}"));
        }
        return match serde_json::from_str::<Value>(&resp.text()) {
            Ok(payload)
                if payload.get("status").and_then(Value::as_str) == Some("authenticated") =>
            {
                ConnectionTestResult {
                    valid: true,
                    error: None,
                    refreshed: false,
                    new_tokens: None,
                    soft_error: None,
                }
            }
            Ok(_) => invalid("Grok session is not signed in"),
            Err(error) => invalid(&error.to_string()),
        };
    }
    // wreq transport failed — fall back to the reqwest path (upstream's
    // plain-fetch fallback when the TLS client is unavailable).

    let request = PreparedRequest {
        method: Method::GET,
        url: "https://grok.com/api/auth/session".to_string(),
        headers: vec![
            ("Accept".to_string(), "application/json".to_string()),
            (
                "Cookie".to_string(),
                crate::core::utils::web_cookie::strip_cookie_input_prefix(&raw_credential),
            ),
            ("Origin".to_string(), "https://grok.com".to_string()),
            ("Referer".to_string(), "https://grok.com/".to_string()),
            (
                "User-Agent".to_string(),
                crate::core::executor::GROK_WEB_USER_AGENT.to_string(),
            ),
        ],
        body: None,
    };

    match execute_request(state, &connection.provider, effective_proxy, request).await {
        Ok(response) => {
            let code = response.status().as_u16();
            if code == 401 || code == 403 {
                return invalid("sso cookie is invalid or expired");
            }
            if !response.status().is_success() {
                return invalid(&format!("Grok returned HTTP {code}"));
            }
            match response.json::<Value>().await {
                Ok(payload)
                    if payload.get("status").and_then(Value::as_str) == Some("authenticated") =>
                {
                    ConnectionTestResult {
                        valid: true,
                        error: None,
                        refreshed: false,
                        new_tokens: None,
                        soft_error: None,
                    }
                }
                Ok(_) => invalid("Grok session is not signed in"),
                Err(error) => invalid(&error.to_string()),
            }
        }
        Err(error) => invalid(&error),
    }
}

async fn test_perplexity_web_connection(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
) -> ConnectionTestResult {
    // webIdentity-style cookie normalization (webCookieAuth.js
    // normalizeSessionCookieHeader): bare value, name=value, full cookie blob,
    // or cookie-editor JSON array all become a valid Cookie header.
    let session_cookie = crate::core::utils::web_cookie::normalize_session_cookie_header(
        &connection.api_key.clone().unwrap_or_default(),
        "__Secure-next-auth.session-token",
    );
    if session_cookie.is_empty() {
        return invalid("Missing session cookie");
    }

    let request = PreparedRequest {
        method: Method::GET,
        url: "https://www.perplexity.ai/api/auth/session".to_string(),
        headers: vec![
            (
                "User-Agent".to_string(),
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36".to_string(),
            ),
            ("Cookie".to_string(), session_cookie),
            ("Accept".to_string(), "application/json".to_string()),
        ],
        body: None,
    };

    match execute_request(state, &connection.provider, effective_proxy, request).await {
        Ok(response) => {
            if !response.status().is_success() {
                return invalid("Invalid session cookie");
            }

            match response.json::<Value>().await {
                Ok(payload) if payload.get("user").is_some() => ConnectionTestResult {
                    valid: true,
                    error: None,
                    refreshed: false,
                    new_tokens: None,
                    soft_error: None,
                },
                Ok(_) => invalid("Session expired — re-paste cookie"),
                Err(error) => invalid(&error.to_string()),
            }
        }
        Err(error) => invalid(&error),
    }
}

async fn test_uc_web_connection(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
) -> ConnectionTestResult {
    // webIdentity.js `uc-web` probe parity: extract `__client` from the
    // pasted cookie header, resolve the Clerk session id (JWT `sid` claim or
    // the client sessions list), then POST the token endpoint — a valid
    // credential mints a `jwt`.
    use base64::Engine as _;

    let raw = connection.api_key.clone().unwrap_or_default();
    let mut client_jwt = String::new();
    for part in raw.split(';') {
        if let Some((name, value)) = part.split_once('=') {
            if name.trim() == "__client" {
                client_jwt = value.trim().to_string();
                break;
            }
        }
    }
    if client_jwt.is_empty() {
        return invalid("Missing __client cookie");
    }
    let cookie_header = format!("__client={client_jwt}");
    let ua = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";

    let decode_sid = |token: &str| -> Option<String> {
        let payload = token.split('.').nth(1)?;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .ok()?;
        serde_json::from_slice::<Value>(&bytes)
            .ok()?
            .get("sid")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let mut sid = decode_sid(&client_jwt);

    if sid.is_none() {
        let list_req = PreparedRequest {
            method: Method::GET,
            url: "https://clerk.uncensored.com/v1/client?_clerk_js_version=5.127.1".to_string(),
            headers: vec![
                ("Cookie".to_string(), cookie_header.clone()),
                ("Accept".to_string(), "application/json".to_string()),
                ("Origin".to_string(), "https://uncensored.com".to_string()),
                ("Referer".to_string(), "https://uncensored.com/".to_string()),
                ("User-Agent".to_string(), ua.to_string()),
            ],
            body: None,
        };
        match execute_request(state, &connection.provider, effective_proxy, list_req).await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                if code == 401 || code == 403 {
                    return invalid("Clerk session is invalid or expired");
                }
                if !resp.status().is_success() {
                    return invalid(&format!("Clerk returned HTTP {code}"));
                }
                match resp.json::<Value>().await {
                    Ok(body) => {
                        let payload = body
                            .get("response")
                            .or_else(|| body.get("client"))
                            .unwrap_or(&body);
                        let sessions = payload.get("sessions").and_then(Value::as_array);
                        sid = sessions.and_then(|list| {
                            list.iter()
                                .find(|s| s.get("status").and_then(Value::as_str) == Some("active"))
                                .or_else(|| list.first())
                                .and_then(|s| s.get("id"))
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        });
                    }
                    Err(e) => return invalid(&format!("Clerk returned invalid JSON: {e}")),
                }
            }
            Err(e) => return invalid(&e),
        }
    }
    let Some(sid) = sid.filter(|s| !s.is_empty()) else {
        return invalid("Not signed in to uncensored.com — use Login via Browser");
    };
    let sid_enc = sid
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect::<String>();

    let mint_req = PreparedRequest {
        method: Method::POST,
        url: format!(
            "https://clerk.uncensored.com/v1/client/sessions/{sid_enc}/tokens?_clerk_js_version=5.127.1"
        ),
        headers: vec![
            ("Cookie".to_string(), cookie_header),
            (
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ),
            ("Origin".to_string(), "https://uncensored.com".to_string()),
            ("Referer".to_string(), "https://uncensored.com/".to_string()),
            ("User-Agent".to_string(), ua.to_string()),
        ],
        body: Some(PreparedBody::Form(vec![])),
    };
    match execute_request(state, &connection.provider, effective_proxy, mint_req).await {
        Ok(resp) => {
            let code = resp.status().as_u16();
            if code == 401 || code == 403 {
                return invalid("Clerk session is invalid or expired");
            }
            if !resp.status().is_success() {
                return invalid(&format!("Clerk returned HTTP {code}"));
            }
            match resp.json::<Value>().await {
                Ok(json)
                    if json
                        .get("jwt")
                        .and_then(Value::as_str)
                        .map(|s| !s.is_empty())
                        .unwrap_or(false) =>
                {
                    ConnectionTestResult {
                        valid: true,
                        error: None,
                        refreshed: false,
                        new_tokens: None,
                        soft_error: None,
                    }
                }
                Ok(_) => invalid("Clerk did not mint a session token"),
                Err(e) => invalid(&format!("Clerk returned invalid JSON: {e}")),
            }
        }
        Err(e) => invalid(&e),
    }
}

async fn test_chatgpt_web_connection(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
) -> ConnectionTestResult {
    // ChatGPT Web storage state (Playwright JSON, Cookie blob, or bare
    // session token) → cookie header → GET /api/auth/session must return an
    // `accessToken` (same probe the executor's fetchAccessToken performs).
    let cookie = match crate::core::executor::chatgpt_web_cookie_header(connection) {
        Ok(c) => c,
        Err(e) => return invalid(&e.to_string()),
    };
    let request = PreparedRequest {
        method: Method::GET,
        url: "https://chatgpt.com/api/auth/session".to_string(),
        headers: vec![
            ("Accept".to_string(), "application/json".to_string()),
            (
                "User-Agent".to_string(),
                crate::core::executor::CHATGPT_WEB_DEFAULT_USER_AGENT.to_string(),
            ),
            ("Cookie".to_string(), cookie),
        ],
        body: None,
    };
    match execute_request(state, &connection.provider, effective_proxy, request).await {
        Ok(response) => {
            let code = response.status().as_u16();
            if code == 401 || code == 403 {
                return invalid("ChatGPT session cookie is invalid or expired");
            }
            if !response.status().is_success() {
                return invalid(&format!("ChatGPT returned HTTP {code}"));
            }
            match response.json::<Value>().await {
                Ok(payload)
                    if payload
                        .get("accessToken")
                        .and_then(Value::as_str)
                        .map(|s| !s.is_empty())
                        .unwrap_or(false) =>
                {
                    ConnectionTestResult {
                        valid: true,
                        error: None,
                        refreshed: false,
                        new_tokens: None,
                        soft_error: None,
                    }
                }
                Ok(_) => invalid("ChatGPT session is not signed in"),
                Err(error) => invalid(&error.to_string()),
            }
        }
        Err(error) => invalid(&error),
    }
}

async fn test_deepseek_web_connection(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
) -> ConnectionTestResult {
    // OmniRoute webProvidersA parity: unwrap JSON-wrapped userToken, then
    // GET /api/v0/users/current with web-client headers.
    let raw = connection.api_key.clone().unwrap_or_default();
    let mut token = raw.trim().to_string();
    if token.starts_with('{') {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&token) {
            if let Some(v) = map.get("value").and_then(Value::as_str) {
                token = v.to_string();
            }
        }
    }
    if token.is_empty() {
        return invalid(
            "Missing userToken — paste the value from DevTools → Application → Local Storage → chat.deepseek.com → userToken",
        );
    }
    let request = PreparedRequest {
        method: Method::GET,
        url: "https://chat.deepseek.com/api/v0/users/current".to_string(),
        headers: vec![
            ("Authorization".to_string(), format!("Bearer {token}")),
            ("Accept".to_string(), "*/*".to_string()),
            ("Origin".to_string(), "https://chat.deepseek.com".to_string()),
            ("Referer".to_string(), "https://chat.deepseek.com/".to_string()),
            (
                "User-Agent".to_string(),
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36".to_string(),
            ),
            ("X-Client-Bundle-Id".to_string(), "com.deepseek.chat".to_string()),
            ("X-Client-Platform".to_string(), "web".to_string()),
            ("X-Client-Version".to_string(), "2.0.0".to_string()),
        ],
        body: None,
    };

    match execute_request(state, &connection.provider, effective_proxy, request).await {
        Ok(response) => {
            let code = response.status().as_u16();
            if code == 401 || code == 403 {
                return invalid("userToken is invalid or expired");
            }
            if !response.status().is_success() {
                return invalid(&format!("DeepSeek returned HTTP {code}"));
            }
            // webIdentity.js deepseek-web probe: auth failures also arrive as
            // HTTP 200 with application-level `code: 40003`, and a healthy
            // session carries `data.biz_data.token` (+ email for naming).
            match response.json::<Value>().await {
                Ok(payload) => {
                    if payload.get("code").and_then(Value::as_i64) == Some(40003) {
                        return invalid("userToken is invalid or expired");
                    }
                    let biz = payload.pointer("/data/biz_data");
                    match biz.and_then(|b| b.get("token")).and_then(Value::as_str) {
                        Some(_) => ConnectionTestResult {
                            valid: true,
                            error: None,
                            refreshed: false,
                            new_tokens: None,
                            soft_error: None,
                        },
                        None => invalid("DeepSeek rejected the userToken"),
                    }
                }
                Err(error) => invalid(&error.to_string()),
            }
        }
        Err(error) => invalid(&error),
    }
}

async fn simple_get_bearer_test(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
    url: &str,
    error_message: &str,
) -> ConnectionTestResult {
    simple_get_token_test(
        state,
        connection,
        effective_proxy,
        url,
        "Bearer",
        error_message,
    )
    .await
}

async fn simple_get_token_test(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
    url: &str,
    auth_prefix: &str,
    error_message: &str,
) -> ConnectionTestResult {
    let request = PreparedRequest {
        method: Method::GET,
        url: url.to_string(),
        headers: vec![(
            "Authorization".to_string(),
            format!(
                "{auth_prefix} {}",
                connection.api_key.clone().unwrap_or_default()
            ),
        )],
        body: None,
    };

    match execute_request(state, &connection.provider, effective_proxy, request).await {
        Ok(response) => ConnectionTestResult {
            valid: response.status().is_success(),
            error: if response.status().is_success() {
                None
            } else {
                Some(error_message.to_string())
            },
            refreshed: false,
            new_tokens: None,
            soft_error: None,
        },
        Err(error) => invalid(&error),
    }
}

async fn anthropic_first_party_test(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
    url: &str,
    model: &str,
) -> ConnectionTestResult {
    let api_key = connection.api_key.clone().unwrap_or_default();
    let request = PreparedRequest {
        method: Method::POST,
        url: url.to_string(),
        headers: vec![
            ("x-api-key".to_string(), api_key),
            ("anthropic-version".to_string(), "2023-06-01".to_string()),
            ("content-type".to_string(), "application/json".to_string()),
        ],
        body: Some(PreparedBody::Json(json!({
            "model": model,
            "max_tokens": 1,
            "messages": [{ "role": "user", "content": "test" }]
        }))),
    };

    match execute_request(state, &connection.provider, effective_proxy, request).await {
        Ok(response) => {
            let valid = response.status() != StatusCode::UNAUTHORIZED;
            ConnectionTestResult {
                valid,
                error: if valid {
                    None
                } else {
                    Some("Invalid API key".to_string())
                },
                refreshed: false,
                new_tokens: None,
                soft_error: None,
            }
        }
        Err(error) => invalid(&error),
    }
}

async fn anthropic_like_status_test(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
    url: &str,
    model: &str,
    error_message: &str,
) -> ConnectionTestResult {
    let api_key = connection.api_key.clone().unwrap_or_default();
    let request = PreparedRequest {
        method: Method::POST,
        url: url.to_string(),
        headers: vec![
            ("x-api-key".to_string(), api_key),
            ("anthropic-version".to_string(), "2023-06-01".to_string()),
            ("content-type".to_string(), "application/json".to_string()),
        ],
        body: Some(PreparedBody::Json(json!({
            "model": model,
            "max_tokens": 1,
            "messages": [{ "role": "user", "content": "test" }]
        }))),
    };

    status_test_excluding(
        state,
        connection,
        effective_proxy,
        request,
        &[StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN],
        error_message,
    )
    .await
}

async fn bearer_anthropic_like_status_test(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
    url: &str,
    model: &str,
    error_message: &str,
) -> ConnectionTestResult {
    let api_key = connection.api_key.clone().unwrap_or_default();
    let request = PreparedRequest {
        method: Method::POST,
        url: url.to_string(),
        headers: vec![
            ("Authorization".to_string(), format!("Bearer {api_key}")),
            ("anthropic-version".to_string(), "2023-06-01".to_string()),
            ("content-type".to_string(), "application/json".to_string()),
        ],
        body: Some(PreparedBody::Json(json!({
            "model": model,
            "max_tokens": 1,
            "messages": [{ "role": "user", "content": "test" }]
        }))),
    };
    status_test_excluding(
        state,
        connection,
        effective_proxy,
        request,
        &[StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN],
        error_message,
    )
    .await
}

async fn openai_chat_status_test(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
    url: &str,
    model: &str,
    error_message: &str,
) -> ConnectionTestResult {
    let request = PreparedRequest {
        method: Method::POST,
        url: url.to_string(),
        headers: authorization_headers(connection),
        body: Some(PreparedBody::Json(json!({
            "model": model,
            "max_tokens": 1,
            "messages": [{ "role": "user", "content": "test" }]
        }))),
    };
    status_test_excluding(
        state,
        connection,
        effective_proxy,
        request,
        &[StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN],
        error_message,
    )
    .await
}

/// Non-2xx statuses that still prove the credential is good, matching
/// 9router's per-provider probe config
/// (`src/app/api/providers/[id]/test/testUtils.js`).
///
/// 9router's rule is `res.ok || config.acceptStatuses.includes(status)`.
/// The previous logic here was the INVERSE — "valid unless 401/403" — so a 500
/// from an upstream outage was recorded as a successful test and persisted a
/// green "active" badge to SQLite. Inverting to `is_success() || allowlisted`
/// matches the baseline and fixes the data integrity problem.
///
/// 9router entries that declare one:
///   codex    -> [400]  a deliberately minimal body earns a fast 400 that
///                        proves auth without consuming quota
///   grok-cli -> [402]  subscription spending-limit: the token is fine, the
///                        credits are not, so the connection stays active
pub fn probe_accept_statuses(provider: &str) -> &'static [u16] {
    match provider {
        "codex" => &[400],
        "grok-cli" | "gcli" | "gb" | "grok-build" => &[402],
        _ => &[],
    }
}

/// 9router soft-fail message: connected, but warn the operator.
pub fn probe_soft_fail_message(provider: &str, status: u16) -> Option<&'static str> {
    match (provider, status) {
        ("grok-cli" | "gcli" | "gb" | "grok-build", 402) => Some(
            "Connected, but Grok Build credits are exhausted (spending limit). Add credits or upgrade SuperGrok.",
        ),
        _ => None,
    }
}

/// Providers 9router configures as `tokenExists: true`
/// (`OAUTH_TEST_CONFIG`, testUtils.js:79, :94). Their API is protobuf or
/// otherwise has no cheap unauthenticated endpoint, so the test can only
/// assert that a token is present.
fn uses_token_exists_shortcut(provider: &str) -> bool {
    matches!(provider, "cursor" | "codebuddy-cn")
}

/// 9router `classifyOAuthProbeResult` (testUtils.js:137-159), reduced to the
/// status since the body is not consulted.
///
/// Returns `(valid, warning, error)`. `warning` is 9router's `soft` flag: the
/// credential proved good but the account cannot be used, so the connection
/// stays active and the message is surfaced instead of the connection being
/// marked broken.
fn classify_oauth_probe(provider: &str, status: u16) -> (bool, Option<String>, Option<String>) {
    let accepted =
        (200..300).contains(&status) || probe_accept_statuses(provider).contains(&status);
    if !accepted {
        let error = match status {
            401 => "Token invalid or revoked".to_string(),
            403 => "Access denied".to_string(),
            other => format!("API returned {other}"),
        };
        return (false, None, Some(error));
    }

    // Soft only when the provider declared a message for this status. Codex
    // accepts a 400 too, but there the 400 just proves auth — there is nothing
    // for the operator to act on, so it stays a silent success.
    let warning = probe_soft_fail_message(provider, status).map(str::to_string);
    (true, warning, None)
}

async fn status_test_excluding(
    state: &AppState,
    connection: &ProviderConnection,
    effective_proxy: &EffectiveProxy,
    request: PreparedRequest,
    invalid_statuses: &[StatusCode],
    error_message: &str,
) -> ConnectionTestResult {
    let _ = invalid_statuses;
    match execute_request(state, &connection.provider, effective_proxy, request).await {
        Ok(response) => {
            let status = response.status();
            // 9router: accepted = res.ok || acceptStatuses.includes(status).
            let accept = probe_accept_statuses(&connection.provider);
            let valid = status.is_success() || accept.contains(&status.as_u16());
            let (error, soft_error) = if valid {
                // A soft-accepted status still carries its operator warning.
                (
                    None,
                    probe_soft_fail_message(&connection.provider, status.as_u16())
                        .map(str::to_string),
                )
            } else {
                (Some(error_message.to_string()), None)
            };
            ConnectionTestResult {
                valid,
                error,
                refreshed: false,
                new_tokens: None,
                soft_error,
            }
        }
        Err(error) => invalid(&error),
    }
}

async fn refresh_oauth_token(
    connection: &ProviderConnection,
    refresh_token: &str,
    effective_proxy: &EffectiveProxy,
) -> Result<RefreshResult, String> {
    match connection.provider.as_str() {
        "gemini-cli" => {
            refresh_google_token(
                refresh_token,
                GEMINI_CLIENT_ID,
                crate::oauth::secret::gemini_cli_client_secret(),
                effective_proxy,
            )
            .await
        }
        "antigravity" => {
            refresh_google_token(
                refresh_token,
                ANTIGRAVITY_CLIENT_ID,
                crate::oauth::secret::antigravity_client_secret(),
                effective_proxy,
            )
            .await
        }
        "codex" => {
            refresh_form_token(
                CODEX_TOKEN_URL,
                vec![
                    ("grant_type".to_string(), "refresh_token".to_string()),
                    ("client_id".to_string(), CODEX_CLIENT_ID.to_string()),
                    ("refresh_token".to_string(), refresh_token.to_string()),
                ],
                effective_proxy,
            )
            .await
        }
        "claude" => {
            refresh_json_token(
                CLAUDE_TOKEN_URL,
                json!({
                    "grant_type": "refresh_token",
                    "refresh_token": refresh_token,
                    "client_id": CLAUDE_CLIENT_ID,
                }),
                effective_proxy,
            )
            .await
        }
        "kiro" => refresh_kiro_token(connection, refresh_token, effective_proxy).await,
        "cline" => refresh_cline_token(refresh_token, effective_proxy).await,
        "nous" | "nous-research" => {
            // Shared refresh path also re-mints the short-lived inference
            // agent key; it does not take the test proxy (same as
            // dispatch_oauth_refresh used by the chat retry path).
            crate::oauth::token_refresh::refresh_nous_token(refresh_token)
                .await
                .map(|r| RefreshResult {
                    access_token: r.access_token,
                    refresh_token: r.refresh_token,
                    expires_in: r.expires_in,
                })
        }
        _ => Err("Provider refresh not supported".to_string()),
    }
}

async fn refresh_google_token(
    refresh_token: &str,
    client_id: &str,
    client_secret: &str,
    effective_proxy: &EffectiveProxy,
) -> Result<RefreshResult, String> {
    refresh_form_token(
        GOOGLE_TOKEN_URL,
        vec![
            ("client_id".to_string(), client_id.to_string()),
            ("client_secret".to_string(), client_secret.to_string()),
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), refresh_token.to_string()),
        ],
        effective_proxy,
    )
    .await
}

async fn refresh_kiro_token(
    connection: &ProviderConnection,
    refresh_token: &str,
    _effective_proxy: &EffectiveProxy,
) -> Result<RefreshResult, String> {
    // Shared path covers external_idp (Microsoft form-POST), AWS OIDC, and
    // Cognito social/imported. Proxy routing for this path is residual.
    let result = crate::oauth::token_refresh::refresh_kiro_token(
        refresh_token,
        &connection.provider_specific_data,
    )
    .await?;
    Ok(RefreshResult {
        access_token: result.access_token,
        refresh_token: result.refresh_token,
        expires_in: result.expires_in,
    })
}

async fn refresh_cline_token(
    refresh_token: &str,
    effective_proxy: &EffectiveProxy,
) -> Result<RefreshResult, String> {
    let request = PreparedRequest {
        method: Method::POST,
        url: CLINE_REFRESH_URL.to_string(),
        headers: vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Accept".to_string(), "application/json".to_string()),
        ],
        body: Some(PreparedBody::Json(json!({
            "refreshToken": refresh_token,
            "grantType": "refresh_token",
            "clientType": "extension"
        }))),
    };

    let client = reqwest::Client::builder()
        .timeout(DEFAULT_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;
    let response = execute_prepared_request(&client, effective_proxy, request)
        .await
        .map_err(|error| error.to_string())?;
    let payload: Value = response.json().await.map_err(|error| error.to_string())?;
    let data = payload.get("data").unwrap_or(&payload);
    let access_token = data
        .get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Cline refresh response did not include access token".to_string())?;

    let expires_in = data
        .get("expiresAt")
        .and_then(Value::as_str)
        .and_then(|expires_at| chrono::DateTime::parse_from_rfc3339(expires_at).ok())
        .map(|expires_at| (expires_at.timestamp() - Utc::now().timestamp()).max(1));

    Ok(RefreshResult {
        access_token: access_token.to_string(),
        refresh_token: data
            .get("refreshToken")
            .and_then(Value::as_str)
            .map(str::to_string),
        expires_in,
    })
}

async fn refresh_form_token(
    url: &str,
    fields: Vec<(String, String)>,
    effective_proxy: &EffectiveProxy,
) -> Result<RefreshResult, String> {
    let request = PreparedRequest {
        method: Method::POST,
        url: url.to_string(),
        headers: vec![
            (
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ),
            ("Accept".to_string(), "application/json".to_string()),
        ],
        body: Some(PreparedBody::Form(fields)),
    };
    decode_refresh_response(execute_simple_request(effective_proxy, request).await?).await
}

async fn refresh_json_token(
    url: &str,
    body: Value,
    effective_proxy: &EffectiveProxy,
) -> Result<RefreshResult, String> {
    let request = PreparedRequest {
        method: Method::POST,
        url: url.to_string(),
        headers: vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Accept".to_string(), "application/json".to_string()),
        ],
        body: Some(PreparedBody::Json(body)),
    };
    decode_refresh_response(execute_simple_request(effective_proxy, request).await?).await
}

async fn decode_refresh_response(response: reqwest::Response) -> Result<RefreshResult, String> {
    let payload: Value = response.json().await.map_err(|error| error.to_string())?;
    let access_token = payload
        .get("access_token")
        .or_else(|| payload.get("accessToken"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Refresh response did not include access token".to_string())?;

    Ok(RefreshResult {
        access_token: access_token.to_string(),
        refresh_token: payload
            .get("refresh_token")
            .or_else(|| payload.get("refreshToken"))
            .and_then(Value::as_str)
            .map(str::to_string),
        expires_in: payload
            .get("expires_in")
            .or_else(|| payload.get("expiresIn"))
            .and_then(Value::as_i64),
    })
}

struct CloudCodeAssistProbe {
    valid: bool,
    error: String,
    status: u16,
}

async fn probe_cloud_code_assist_access(
    state: &AppState,
    connection: &ProviderConnection,
    access_token: &str,
    effective_proxy: &EffectiveProxy,
) -> CloudCodeAssistProbe {
    let request = cloud_code_assist_probe_request(&connection.provider, access_token);
    let response =
        match execute_request(state, &connection.provider, effective_proxy, request).await {
            Ok(response) => response,
            Err(error) => {
                return CloudCodeAssistProbe {
                    valid: false,
                    error,
                    status: 0,
                };
            }
        };

    let status = response.status().as_u16();
    if response.status().is_success() {
        return CloudCodeAssistProbe {
            valid: true,
            error: String::new(),
            status,
        };
    }

    let fallback = format!("API returned {status}");
    let body_text = response.text().await.unwrap_or_default();
    CloudCodeAssistProbe {
        valid: false,
        error: parse_provider_error_message(&body_text, &fallback),
        status,
    }
}

fn cloud_code_assist_probe_request(provider: &str, access_token: &str) -> PreparedRequest {
    PreparedRequest {
        method: Method::POST,
        url: CLOUD_CODE_ASSIST_TEST_URL.to_string(),
        headers: vec![
            (
                "Authorization".to_string(),
                format!("Bearer {access_token}"),
            ),
            ("Content-Type".to_string(), "application/json".to_string()),
            (
                "User-Agent".to_string(),
                cloud_code_assist_user_agent(provider).to_string(),
            ),
        ],
        body: Some(PreparedBody::Json(
            serde_json::from_str(CLOUD_CODE_ASSIST_TEST_BODY).unwrap_or(Value::Null),
        )),
    }
}

/// Cloud Code Assist meters quota per client, so the probe has to look like the
/// CLI the token was minted for (testUtils.js:196-198).
fn cloud_code_assist_user_agent(provider: &str) -> &'static str {
    if provider == "antigravity" {
        // Port of `ANTIGRAVITY_CONFIG.loadCodeAssistUserAgent` →
        // `ANTIGRAVITY_IDE_USER_AGENT` (Antigravity Hub 2.24.0).
        crate::core::config::app_constants::ANTIGRAVITY_IDE_USER_AGENT
    } else {
        "google-api-nodejs-client/9.15.1 gemini-cli/0.34.0"
    }
}

/// 9router surfaces Google's own error text rather than a bare status, because
/// the actionable detail ("Code Assist is not enabled for this account") only
/// appears in the body (testUtils.js:181-196).
fn parse_provider_error_message(body_text: &str, fallback: &str) -> String {
    let trimmed = body_text.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
        let message = parsed
            .get("error")
            .and_then(|error| {
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| error.as_str())
            })
            .or_else(|| parsed.get("message").and_then(Value::as_str))
            .or_else(|| parsed.get("error").and_then(|error| error.as_str()));
        if let Some(message) = message {
            if !message.trim().is_empty() {
                return message.trim().to_string();
            }
        }
    }
    trimmed.to_string()
}

async fn probe_cline_access_token(
    state: &AppState,
    effective_proxy: &EffectiveProxy,
    access_token: &str,
) -> ConnectionTestResult {
    let request = PreparedRequest {
        method: Method::GET,
        url: CLINE_USERS_ME_URL.to_string(),
        headers: cline_headers(
            access_token,
            vec![("Accept".to_string(), "application/json".to_string())],
        ),
        body: None,
    };

    match execute_request(state, "cline", effective_proxy, request).await {
        Ok(response) if response.status().is_success() => ConnectionTestResult {
            valid: true,
            error: None,
            refreshed: false,
            new_tokens: None,
            soft_error: None,
        },
        Ok(response) if response.status() == StatusCode::UNAUTHORIZED => {
            invalid("Token invalid or revoked")
        }
        Ok(response) if response.status() == StatusCode::FORBIDDEN => invalid("Access denied"),
        Ok(response) => invalid(&format!("API returned {}", response.status().as_u16())),
        Err(error) => invalid(&error),
    }
}

fn oauth_probe_request(provider: &str, access_token: &str) -> Option<PreparedRequest> {
    match provider {
        "codex" => Some(PreparedRequest {
            method: Method::POST,
            url: "https://chatgpt.com/backend-api/codex/responses".to_string(),
            headers: vec![
                (
                    "Authorization".to_string(),
                    format!("Bearer {access_token}"),
                ),
                ("Content-Type".to_string(), "application/json".to_string()),
                ("originator".to_string(), "codex_cli_rs".to_string()),
                ("session_id".to_string(), "default".to_string()),
                (
                    "User-Agent".to_string(),
                    // 9router probes codex as `codex_cli_rs/<version>`
                    // (testUtils.js:31, CODEX_CLI_VERSION in
                    // registry/codex.js:5), not as a codex-cli/1.0.18 desktop
                    // build. The UA is part of how the upstream decides what to
                    // answer, so a probe that misidentifies itself tests a
                    // request the real client never makes — and can call a
                    // healthy key broken, or the reverse.
                    //
                    // openproxy has no CODEX_CLI_VERSION of its own; the value
                    // is pinned to the reference so the probe keeps matching
                    // 9router when that constant moves. The sibling
                    // `originator: codex_cli_rs` header the executor already
                    // sends (codex.rs:376) is what this pairs with.
                    "codex_cli_rs/0.154.0".to_string(),
                ),
            ],
            body: Some(PreparedBody::Json(json!({
                "model": "gpt-5.3-codex",
                "input": [],
                "stream": false,
                "store": false
            }))),
        }),
        // gemini-cli and antigravity deliberately have no arm here: they are
        // dispatched to `probe_cloud_code_assist_access` before this table is
        // consulted, because the identity endpoint says nothing about whether
        // the account can actually use Code Assist.
        "github" => Some(PreparedRequest {
            method: Method::GET,
            url: "https://api.github.com/user".to_string(),
            headers: vec![
                (
                    "Authorization".to_string(),
                    format!("Bearer {access_token}"),
                ),
                ("User-Agent".to_string(), "OpenProxy".to_string()),
                (
                    "Accept".to_string(),
                    "application/vnd.github+json".to_string(),
                ),
            ],
            body: None,
        }),
        "iflow" => Some(PreparedRequest {
            method: Method::GET,
            url: format!(
                "https://iflow.cn/api/oauth/getUserInfo?accessToken={}",
                url::form_urlencoded::byte_serialize(access_token.as_bytes()).collect::<String>()
            ),
            headers: vec![],
            body: None,
        }),
        "kilocode" => Some(PreparedRequest {
            method: Method::GET,
            url: "https://api.kilo.ai/api/profile".to_string(),
            headers: vec![(
                "Authorization".to_string(),
                format!("Bearer {access_token}"),
            )],
            body: None,
        }),
        "gitlab" => Some(PreparedRequest {
            method: Method::GET,
            url: "https://gitlab.com/api/v4/user".to_string(),
            headers: vec![(
                "Authorization".to_string(),
                format!("Bearer {access_token}"),
            )],
            body: None,
        }),
        // These three had no arm at all, so `_ => None` turned every probe
        // into invalid("Provider test not supported") and persisted
        // testStatus "error" regardless of whether the token was valid.
        //
        // The endpoints come from the providers' own executors rather than
        // 9router's registry, which disagrees with the in-tree hosts: 9router
        // lists openapi.qoder.sh for qoder while the executor dials
        // api2/api3.qoder.sh depending on the token prefix, and 9router has a
        // userInfoUrl OpenProxy has no equivalent of. A GET on /models is the
        // one cheap, auth-required endpoint all three expose.
        "grok-cli" => {
            let base = crate::core::executor::GROK_CLI_RESPONSES_URL.trim_end_matches("/responses");
            Some(PreparedRequest {
                method: Method::GET,
                url: format!("{base}/models"),
                headers: vec![
                    (
                        "Authorization".to_string(),
                        format!("Bearer {access_token}"),
                    ),
                    ("Accept".to_string(), "application/json".to_string()),
                ],
                body: None,
            })
        }
        "qoder" | "qoder-cn" => {
            // 9router testUtils: qoder-cn probes the CN userinfo endpoint
            // (Bearer device token); intl keeps the inference-base /models GET.
            if provider == "qoder-cn" {
                return Some(PreparedRequest {
                    method: Method::GET,
                    url: "https://openapi.qoder.com.cn/api/v1/userinfo".to_string(),
                    headers: vec![
                        (
                            "Authorization".to_string(),
                            format!("Bearer {access_token}"),
                        ),
                        ("Accept".to_string(), "application/json".to_string()),
                    ],
                    body: None,
                });
            }
            let base = crate::core::executor::QoderExecutor::inference_base_for(
                &crate::types::ProviderConnection {
                    api_key: Some(access_token.to_string()),
                    access_token: Some(access_token.to_string()),
                    ..Default::default()
                },
                crate::core::executor::qoder::QoderRegion::of(provider),
            );
            Some(PreparedRequest {
                method: Method::GET,
                url: format!("{}/models", base.trim_end_matches('/')),
                headers: vec![
                    (
                        "Authorization".to_string(),
                        format!("Bearer {access_token}"),
                    ),
                    ("Accept".to_string(), "application/json".to_string()),
                ],
                body: None,
            })
        }
        "kimchi" => {
            let base = crate::core::executor::KIMCHI_BASE_URL;
            Some(PreparedRequest {
                method: Method::GET,
                url: format!("{}/models", base.trim_end_matches('/')),
                headers: vec![
                    (
                        "Authorization".to_string(),
                        format!("Bearer {access_token}"),
                    ),
                    ("Accept".to_string(), "application/json".to_string()),
                ],
                body: None,
            })
        }
        // Muse subscription connections store the minted LLM|… Model API key;
        // the probe is the registry validateUrl with the museHeaders
        // x-api-version (muse.js).
        "muse" => Some(PreparedRequest {
            method: Method::GET,
            url: crate::oauth::muse::MODELS_URL.to_string(),
            headers: vec![
                (
                    "Authorization".to_string(),
                    format!("Bearer {access_token}"),
                ),
                ("x-api-version".to_string(), "1.0.0".to_string()),
            ],
            body: None,
        }),
        // Nous `/v1/models` is public; the saved-connection probe must be an
        // authenticated inference request (9router createNousApiKeyProbe).
        "nous" | "nous-research" => Some(PreparedRequest {
            method: Method::POST,
            url: crate::oauth::nous::CHAT_COMPLETIONS_URL.to_string(),
            headers: vec![
                (
                    "Authorization".to_string(),
                    format!("Bearer {access_token}"),
                ),
                ("Content-Type".to_string(), "application/json".to_string()),
            ],
            body: Some(PreparedBody::Json(json!({
                "model": crate::oauth::nous::VALIDATION_MODEL,
                "messages": [{"role": "user", "content": "ping"}],
                "max_tokens": 1,
                "stream": false,
            }))),
        }),
        _ => None,
    }
}

async fn execute_request(
    state: &AppState,
    provider_key: &str,
    effective_proxy: &EffectiveProxy,
    request: PreparedRequest,
) -> Result<reqwest::Response, String> {
    if effective_proxy.vercel_relay_url.is_some() {
        let client = Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .build()
            .map_err(|error| error.to_string())?;
        return execute_prepared_request(&client, effective_proxy, request).await;
    }

    let proxy_target = if effective_proxy.connection_proxy_enabled
        && !effective_proxy.connection_proxy_url.is_empty()
    {
        Some(crate::core::proxy::ProxyTarget {
            url: effective_proxy.connection_proxy_url.clone(),
            no_proxy: effective_proxy.connection_no_proxy.clone(),
            strict_proxy: false,
            pool_id: None,
            label: None,
            rtt_ms: None,
        })
    } else {
        None
    };

    let client = state
        .client_pool
        .get(provider_key, proxy_target.as_ref())
        .map_err(|error| error.to_string())?;

    execute_prepared_request(client.as_ref(), effective_proxy, request).await
}

async fn execute_simple_request(
    effective_proxy: &EffectiveProxy,
    request: PreparedRequest,
) -> Result<reqwest::Response, String> {
    let client = build_proxy_capable_client(effective_proxy)?;
    execute_prepared_request(&client, effective_proxy, request).await
}

fn build_proxy_capable_client(effective_proxy: &EffectiveProxy) -> Result<Client, String> {
    let mut builder = Client::builder().timeout(DEFAULT_TIMEOUT);
    if effective_proxy.connection_proxy_enabled && !effective_proxy.connection_proxy_url.is_empty()
    {
        let proxy = Proxy::all(&effective_proxy.connection_proxy_url)
            .map_err(|error| error.to_string())?
            .no_proxy(reqwest::NoProxy::from_string(
                &effective_proxy.connection_no_proxy,
            ));
        builder = builder.proxy(proxy);
    }
    builder.build().map_err(|error| error.to_string())
}

async fn execute_prepared_request(
    client: &Client,
    effective_proxy: &EffectiveProxy,
    request: PreparedRequest,
) -> Result<reqwest::Response, String> {
    let mut builder = if let Some(relay_url) = effective_proxy.vercel_relay_url.as_deref() {
        build_relay_request(client, relay_url, request)?
    } else {
        build_direct_request(client, request)
    };

    builder = builder.timeout(DEFAULT_TIMEOUT);
    builder.send().await.map_err(|error| error.to_string())
}

fn build_direct_request(client: &Client, request: PreparedRequest) -> RequestBuilder {
    let mut builder = client.request(request.method, request.url);
    for (name, value) in request.headers {
        builder = builder.header(name, value);
    }
    match request.body {
        Some(PreparedBody::Json(body)) => builder.json(&body),
        Some(PreparedBody::Form(body)) => builder.form(&body),
        None => builder,
    }
}

fn build_relay_request(
    client: &Client,
    relay_url: &str,
    request: PreparedRequest,
) -> Result<RequestBuilder, String> {
    let parsed = Url::parse(&request.url).map_err(|error| error.to_string())?;
    let target = parsed.origin().ascii_serialization();
    let relay_path = match parsed.query() {
        Some(query) => format!("{}?{query}", parsed.path()),
        None => parsed.path().to_string(),
    };

    let mut builder = client
        .request(request.method, relay_url)
        .header("x-relay-target", target)
        .header("x-relay-path", relay_path);
    for (name, value) in request.headers {
        builder = builder.header(name, value);
    }
    builder = match request.body {
        Some(PreparedBody::Json(body)) => builder.json(&body),
        Some(PreparedBody::Form(body)) => builder.form(&body),
        None => builder,
    };
    Ok(builder)
}

async fn test_proxy_url(proxy_url: &str) -> Result<(), String> {
    let proxy = Proxy::all(proxy_url).map_err(|error| format!("Invalid proxy URL: {error}"))?;
    let client = Client::builder()
        .proxy(proxy)
        .timeout(PROXY_TEST_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;

    let response = client
        .head("https://google.com/")
        .header("User-Agent", "OpenProxy")
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                "Proxy test timed out".to_string()
            } else {
                error.to_string()
            }
        })?;

    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!(
            "Proxy test failed with status {}",
            response.status().as_u16()
        ))
    }
}

fn resolve_effective_proxy(state: &AppState, connection: &ProviderConnection) -> EffectiveProxy {
    let snapshot = state.db.snapshot();
    let proxy_pool_id = provider_specific_string(connection, "proxyPoolId")
        .filter(|value| value != "__none__")
        .unwrap_or_default();

    if !proxy_pool_id.is_empty() {
        if let Some(proxy_pool) = snapshot
            .proxy_pools
            .iter()
            .find(|proxy_pool| proxy_pool.id == proxy_pool_id)
        {
            if proxy_pool.is_active.unwrap_or(false) {
                let proxy_url = proxy_pool.proxy_url.trim();
                if !proxy_url.is_empty() {
                    if proxy_pool.r#type == "vercel"
                        || proxy_pool.r#type == "cloudflare"
                        || proxy_pool.r#type == "deno"
                        || proxy_pool.r#type == "netlify"
                    {
                        return EffectiveProxy {
                            connection_proxy_enabled: false,
                            connection_proxy_url: String::new(),
                            connection_no_proxy: proxy_pool.no_proxy.trim().to_string(),
                            vercel_relay_url: Some(proxy_url.to_string()),
                        };
                    }

                    return EffectiveProxy {
                        connection_proxy_enabled: true,
                        connection_proxy_url: proxy_url.to_string(),
                        connection_no_proxy: proxy_pool.no_proxy.trim().to_string(),
                        vercel_relay_url: None,
                    };
                }
            }
        }
    }

    let connection_proxy_enabled = connection
        .provider_specific_data
        .get("connectionProxyEnabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let connection_proxy_url =
        provider_specific_string(connection, "connectionProxyUrl").unwrap_or_default();
    let connection_no_proxy =
        provider_specific_string(connection, "connectionNoProxy").unwrap_or_default();

    EffectiveProxy {
        connection_proxy_enabled,
        connection_proxy_url,
        connection_no_proxy,
        vercel_relay_url: None,
    }
}

fn authorization_headers(connection: &ProviderConnection) -> Vec<(String, String)> {
    vec![
        (
            "Authorization".to_string(),
            format!("Bearer {}", connection.api_key.clone().unwrap_or_default()),
        ),
        ("content-type".to_string(), "application/json".to_string()),
    ]
}

fn provider_specific_string(connection: &ProviderConnection, key: &str) -> Option<String> {
    connection
        .provider_specific_data
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn connection_value(connection: &ProviderConnection, key: &str) -> Option<String> {
    provider_specific_string(connection, key).or_else(|| {
        connection
            .extra
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

fn is_openai_compatible_provider(provider: &str) -> bool {
    provider.starts_with("openai-compatible-")
}

fn is_anthropic_compatible_provider(provider: &str) -> bool {
    provider.starts_with("anthropic-compatible-")
}

/// 9router normalizes the operator's base URL by dropping a trailing slash and
/// a trailing `/messages` (an operator who pasted the full messages URL), then
/// appends `/v1/messages` (testUtils.js:493-495).
fn anthropic_compatible_messages_url(base_url: &str) -> String {
    let mut normalized = base_url.trim().trim_end_matches('/').to_string();
    if normalized.ends_with("/messages") {
        normalized.truncate(normalized.len() - "/messages".len());
    }
    format!("{normalized}/v1/messages")
}

fn anthropic_compatible_messages_request(
    connection: &ProviderConnection,
    base_url: &str,
    api_key: &str,
) -> PreparedRequest {
    let model = connection
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .unwrap_or("claude-3-haiku-20240307")
        .to_string();
    PreparedRequest {
        method: Method::POST,
        url: anthropic_compatible_messages_url(base_url),
        headers: vec![
            ("x-api-key".to_string(), api_key.to_string()),
            ("anthropic-version".to_string(), "2023-06-01".to_string()),
            ("content-type".to_string(), "application/json".to_string()),
            ("Authorization".to_string(), format!("Bearer {api_key}")),
        ],
        body: Some(PreparedBody::Json(json!({
            "model": model,
            "max_tokens": 1,
            "messages": [{ "role": "user", "content": "test" }]
        }))),
    }
}

/// 9router rejects only 401/403 here (testUtils.js:513-515): a 400 or 529 from
/// an overloaded endpoint still proves the key was accepted, and the probe must
/// not report a working credential as broken.
fn anthropic_compatible_is_valid(status: u16) -> bool {
    status != 401 && status != 403
}

fn default_catalog_model(provider: &str) -> String {
    let catalog = provider_catalog();
    let alias = catalog
        .static_alias_for_provider(provider)
        .unwrap_or(provider);
    catalog
        .models_for_alias(alias)
        .and_then(|models| models.iter().find(|model| model.kind == "llm"))
        .or_else(|| {
            catalog
                .models_for_alias(alias)
                .and_then(|models| models.first())
        })
        .map(|model| model.id.clone())
        .unwrap_or_else(|| "gpt-4o-mini".to_string())
}

fn is_token_expired(connection: &ProviderConnection) -> bool {
    let Some(expires_at) = connection.expires_at.as_deref() else {
        return false;
    };

    chrono::DateTime::parse_from_rfc3339(expires_at)
        .map(|expires_at| {
            expires_at.timestamp() <= Utc::now().timestamp() + TOKEN_EXPIRY_BUFFER_SECS
        })
        .unwrap_or(false)
}

fn is_refreshable_provider(provider: &str) -> bool {
    // kimi has no refresh transport here — and none in 9router either. It is
    // listed as refreshable so an expired kimi token takes the refresh branch
    // and reports the distinct "Token expired and refresh failed" instead of
    // the bare "Token expired" (testUtils.js:77-78).
    matches!(
        provider,
        "claude"
            | "codex"
            | "gemini-cli"
            | "antigravity"
            | "kiro"
            | "cline"
            | "kimi"
            | "kimi-coding"
            | "nous"
            | "nous-research"
    )
}

fn is_check_expiry_provider(provider: &str) -> bool {
    matches!(provider, "claude" | "kiro" | "kimi-coding" | "kimi")
}

fn cline_headers(token: &str, extra_headers: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut headers = vec![
        ("HTTP-Referer".to_string(), "https://cline.bot".to_string()),
        ("X-Title".to_string(), "Cline".to_string()),
        (
            "User-Agent".to_string(),
            format!("OpenProxy/{}", env!("CARGO_PKG_VERSION")),
        ),
        ("X-PLATFORM".to_string(), std::env::consts::OS.to_string()),
        ("X-PLATFORM-VERSION".to_string(), "rust".to_string()),
        ("X-CLIENT-TYPE".to_string(), "openproxy".to_string()),
        (
            "X-CLIENT-VERSION".to_string(),
            env!("CARGO_PKG_VERSION").to_string(),
        ),
        (
            "X-CORE-VERSION".to_string(),
            env!("CARGO_PKG_VERSION").to_string(),
        ),
        ("X-IS-MULTIROOT".to_string(), "false".to_string()),
    ];
    if !token.trim().is_empty() {
        headers.push((
            "Authorization".to_string(),
            format!("Bearer {}", cline_access_token(token)),
        ));
    }
    headers.extend(extra_headers);
    headers
}

/// 9router parity (open-sse/shared/clineAuth.js getClineAccessToken, v0.5.75
/// incl. commit f6e7cabe): only WorkOS JWTs (`eyJ…`) get the `workos:` prefix.
/// ClinePass API keys (e.g. `clp_…`) are sent verbatim — prefixing them makes
/// api.cline.bot reject the request with HTTP 401. An existing `workos:`
/// prefix is never doubled.
fn cline_access_token(token: &str) -> String {
    crate::core::auth::cline_auth::get_cline_access_token(token)
}

fn compatible_result(
    response: Result<reqwest::Response, String>,
    error_message: &str,
) -> ConnectionTestResult {
    match response {
        Ok(response) => ConnectionTestResult {
            valid: response.status().is_success(),
            error: if response.status().is_success() {
                None
            } else {
                Some(error_message.to_string())
            },
            refreshed: false,
            new_tokens: None,
            soft_error: None,
        },
        Err(error) => invalid(&error),
    }
}

fn invalid(error: &str) -> ConnectionTestResult {
    ConnectionTestResult {
        valid: false,
        error: Some(error.to_string()),
        refreshed: false,
        new_tokens: None,
        soft_error: None,
    }
}

/// The base URL a generic `{base}/models` probe should use.
///
/// Prefers what the connection itself is configured with, then the provider's
/// registry entry. Never guesses a host: a provider with neither is left
/// unsupported rather than dialled at a URL invented here.
fn generic_probe_base_url(connection: &ProviderConnection) -> Option<String> {
    if let Some(base) = connection
        .provider_specific_data
        .get("baseUrl")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
    {
        return Some(base.trim_end_matches('/').to_string());
    }
    crate::core::executor::provider_config_base_url(&connection.provider)
        .filter(|base| !base.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::{
        anthropic_compatible_is_valid, anthropic_compatible_messages_request,
        anthropic_compatible_messages_url, build_direct_request, cloud_code_assist_probe_request,
        cloud_code_assist_user_agent, is_check_expiry_provider, is_refreshable_provider,
        oauth_probe_request, ollama_probe_client, ollama_probe_request,
        parse_provider_error_message, probe_accept_statuses, probe_soft_fail_message,
        test_oauth_connection, test_result_persistence, ConnectionTestResult, PreparedBody,
    };
    use crate::server::state::AppState;
    use crate::types::ProviderConnection;
    use axum::http::Method;
    use chrono::{Duration as ChronoDuration, Utc};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    const GROK_SPENDING_LIMIT: &str = "Connected, but Grok Build credits are exhausted (spending limit). Add credits or upgrade SuperGrok.";

    fn test_result(
        valid: bool,
        error: Option<&str>,
        soft_error: Option<&str>,
    ) -> ConnectionTestResult {
        ConnectionTestResult {
            valid,
            error: error.map(str::to_string),
            refreshed: false,
            new_tokens: None,
            soft_error: soft_error.map(str::to_string),
        }
    }

    /// Regression (audit finding #59, 9router parity): the API-key probe path
    /// used "valid unless the status is 401/403", the INVERSE of 9router's
    /// `res.ok || acceptStatuses.includes(status)`. A 500 from an upstream
    /// outage therefore recorded a successful test and persisted a green
    /// "active" badge to SQLite, so the dashboard claimed a working provider
    /// that could not answer.
    #[test]
    fn only_success_and_explicit_accept_statuses_count_as_valid() {
        // 5xx is not success, and no provider allowlists it.
        for provider in ["openai", "anthropic", "gemini", "codex", "grok-cli"] {
            for code in [500u16, 502, 503, 504] {
                assert!(
                    !probe_accept_statuses(provider).contains(&code),
                    "{provider} must not allowlist {code}"
                );
            }
        }
        // 9router declares exactly these two allowlists.
        assert_eq!(probe_accept_statuses("codex"), &[400]);
        assert_eq!(probe_accept_statuses("grok-cli"), &[402]);
        assert_eq!(probe_accept_statuses("gb"), &[402]);
        assert_eq!(probe_accept_statuses("grok-build"), &[402]);
        assert!(probe_accept_statuses("openai").is_empty());
        assert!(probe_accept_statuses("").is_empty());
    }

    #[test]
    fn grok_spending_limit_is_connected_with_a_warning() {
        assert!(probe_soft_fail_message("grok-cli", 402).is_some());
        assert!(probe_soft_fail_message("gb", 402).is_some());
        // 402 on an unrelated provider is a hard failure, not a soft one.
        assert!(probe_soft_fail_message("openai", 402).is_none());
        assert!(probe_soft_fail_message("grok-cli", 500).is_none());
        // codex accepts 400 silently, with no soft message.
        assert!(probe_soft_fail_message("codex", 400).is_none());
    }

    // The persistence half of the soft-accept rule. `probe_soft_fail_message`
    // already produced the warning; `persist_test_result` threw it away, so a
    // Grok connection out of credits was stored as a clean "active" row with no
    // trace of why nothing was routing.

    #[test]
    fn soft_success_keeps_test_status_active_and_records_the_warning() {
        let result = test_result(true, None, Some(GROK_SPENDING_LIMIT));
        let (last_error, last_error_at, test_status) =
            test_result_persistence(&result, "2026-01-01T00:00:00+00:00");

        assert_eq!(test_status, "active");
        assert_eq!(last_error.as_deref(), Some(GROK_SPENDING_LIMIT));
        assert_eq!(last_error_at.as_deref(), Some("2026-01-01T00:00:00+00:00"));
    }

    #[test]
    fn clean_success_records_no_error() {
        let result = test_result(true, None, None);
        let (last_error, last_error_at, test_status) =
            test_result_persistence(&result, "2026-01-01T00:00:00+00:00");

        assert_eq!(test_status, "active");
        assert_eq!(last_error, None);
        // 9router only stamps lastErrorAt when there is a warning to date.
        assert_eq!(last_error_at, None);
    }

    #[test]
    fn hard_failure_still_records_the_error() {
        let result = test_result(false, Some("Token invalid or revoked"), None);
        let (last_error, last_error_at, test_status) =
            test_result_persistence(&result, "2026-01-01T00:00:00+00:00");

        assert_eq!(test_status, "error");
        assert_eq!(last_error.as_deref(), Some("Token invalid or revoked"));
        assert_eq!(last_error_at.as_deref(), Some("2026-01-01T00:00:00+00:00"));
    }

    // -----------------------------------------------------------------------
    // audit finding N1 — the ollama arm must not inherit the connection proxy.
    // -----------------------------------------------------------------------

    fn ollama_connection() -> ProviderConnection {
        let mut provider_specific_data: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        provider_specific_data.insert(
            "connectionProxyEnabled".to_string(),
            serde_json::Value::Bool(true),
        );
        provider_specific_data.insert(
            "connectionProxyUrl".to_string(),
            serde_json::Value::String("http://127.0.0.1:9".to_string()),
        );
        ProviderConnection {
            id: "conn-ollama".to_string(),
            provider: "ollama".to_string(),
            api_key: Some("sk-ollama".to_string()),
            use_connection_proxy: Some(true),
            provider_specific_data,
            ..Default::default()
        }
    }

    /// 9router's `ollama` arm (testUtils.js:691-693) is the one API-key probe
    /// that calls bare `fetch` instead of `fetchWithConnectionProxy`. Routing
    /// it through `execute_request` sent it through the operator's connection
    /// proxy (and the Vercel relay), so a key that 9router called valid failed
    /// here whenever the proxy was misconfigured.
    #[test]
    fn ollama_probe_is_a_bare_get_that_ignores_the_connection_proxy() {
        let request = ollama_probe_request(&ollama_connection());

        assert_eq!(request.url, "https://ollama.com/api/tags");
        assert_eq!(request.method, Method::GET);
        assert_eq!(
            request.headers,
            vec![("Authorization".to_string(), "Bearer sk-ollama".to_string())]
        );
        assert!(request.body.is_none());
    }

    /// The same arm inherits no abort signal either: `fetchWithConnectionProxy`
    /// is what bolts on the 15 s `AbortSignal.timeout`, and the ollama arm
    /// skips it. `tests/connection_test_usage_parity.rs` pins the routing that
    /// keeps this arm off the shared `execute_request` path.
    #[test]
    fn the_ollama_probe_gets_its_own_unproxied_client() {
        // A request through the bare client reaches the origin; the same
        // request through the shared client pool is the one that picks up
        // `resolve_effective_proxy` and `DEFAULT_TIMEOUT`.
        let connection = ollama_connection();
        assert_eq!(connection.use_connection_proxy, Some(true));
        let request = ollama_probe_request(&connection);
        assert!(build_direct_request(&ollama_probe_client(), request)
            .build()
            .is_ok());
    }

    // -----------------------------------------------------------------------
    // audit finding N3 — anthropic-compatible probes POST /v1/messages.
    // -----------------------------------------------------------------------

    #[test]
    fn anthropic_compatible_probes_v1_messages() {
        assert_eq!(
            anthropic_compatible_messages_url("https://api.example.com"),
            "https://api.example.com/v1/messages"
        );
        // A pasted messages URL is stripped back to the base before /v1 is
        // re-appended, so the operator does not get a doubled segment.
        assert_eq!(
            anthropic_compatible_messages_url("https://api.example.com/"),
            "https://api.example.com/v1/messages"
        );
        assert_eq!(
            anthropic_compatible_messages_url("https://api.example.com/messages"),
            "https://api.example.com/v1/messages"
        );
    }

    /// The old probe was a strict 2xx GET on `/models`, so an endpoint that
    /// answers 404 for the wrong path reported "Invalid API key or base URL"
    /// against a perfectly good credential.
    #[test]
    fn anthropic_compatible_probe_sends_the_key_against_v1_messages() {
        let connection = ProviderConnection {
            default_model: Some("claude-sonnet-4".to_string()),
            ..Default::default()
        };
        let request = anthropic_compatible_messages_request(
            &connection,
            "https://api.example.com",
            "sk-ant-test",
        );

        assert_eq!(request.method, Method::POST);
        assert_eq!(request.url, "https://api.example.com/v1/messages");
        let names: Vec<&str> = request
            .headers
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        for header in [
            "x-api-key",
            "anthropic-version",
            "content-type",
            "Authorization",
        ] {
            assert!(names.contains(&header), "missing {header} in {names:?}");
        }
        let Some(PreparedBody::Json(body)) = &request.body else {
            panic!("the probe must send a JSON body");
        };
        assert_eq!(body["model"], "claude-sonnet-4");
        assert_eq!(body["messages"][0]["content"], "test");
    }

    /// 9router rejects only 401/403 (testUtils.js:513-515). A strict-2xx rule
    /// turned an overloaded 529 — which still proves the key was accepted — into
    /// a "broken credential" the operator then has to chase.
    #[test]
    fn anthropic_compatible_only_rejects_401_and_403() {
        for status in [401u16, 403] {
            assert!(
                !anthropic_compatible_is_valid(status),
                "{status} must read as a rejected key"
            );
        }
        for status in [200u16, 400, 404, 429, 500, 529] {
            assert!(
                anthropic_compatible_is_valid(status),
                "{status} must not be read as a rejected key"
            );
        }
    }

    // -----------------------------------------------------------------------
    // audit finding N7 — gemini family probes Cloud Code Assist.
    // -----------------------------------------------------------------------

    #[test]
    fn gemini_family_probes_cloud_code_assist() {
        for provider in ["gemini-cli", "antigravity"] {
            let request = cloud_code_assist_probe_request(provider, "ya29.token");
            assert_eq!(
                request.url, "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
                "{provider} must probe the service, not the identity endpoint"
            );
            assert_eq!(request.method, Method::POST, "{provider}");
            let Some(PreparedBody::Json(body)) = &request.body else {
                panic!("{provider} must send a JSON body");
            };
            assert_eq!(body["metadata"]["pluginType"], "GEMINI");
            assert_eq!(body["metadata"]["ideType"], "IDE_UNSPECIFIED");
        }

        // Quota is metered per client, so the two must not share a UA.
        assert_ne!(
            cloud_code_assist_user_agent("gemini-cli"),
            cloud_code_assist_user_agent("antigravity")
        );
        assert!(cloud_code_assist_user_agent("gemini-cli").contains("gemini-cli/"));
        assert!(cloud_code_assist_user_agent("antigravity").contains("antigravity/"));
    }

    /// The identity endpoint only proves the token parses. Leaving the old arm
    /// in the generic table would let it drift back into being the probe.
    #[test]
    fn oauth_probe_request_no_longer_carries_the_google_identity_endpoint() {
        for provider in ["gemini-cli", "antigravity"] {
            assert!(
                oauth_probe_request(provider, "ya29.token").is_none(),
                "{provider} is dispatched to Cloud Code Assist before the generic table"
            );
        }
        assert!(!super::CLOUD_CODE_ASSIST_TEST_URL.contains("userinfo"));
    }

    #[test]
    fn provider_error_messages_come_from_the_body_when_present() {
        assert_eq!(
            parse_provider_error_message(
                r#"{"error":{"message":"Code Assist is not enabled for this account"}}"#,
                "API returned 403"
            ),
            "Code Assist is not enabled for this account"
        );
        assert_eq!(
            parse_provider_error_message(r#"{"message":"quota exhausted"}"#, "API returned 429"),
            "quota exhausted"
        );
        // Nothing usable in the body falls through to the body text, then the
        // status-derived fallback.
        assert_eq!(
            parse_provider_error_message("upstream down", "API returned 502"),
            "upstream down"
        );
        assert_eq!(
            parse_provider_error_message("   ", "API returned 502"),
            "API returned 502"
        );
        assert_eq!(
            parse_provider_error_message("not json", "API returned 502"),
            "not json"
        );
    }

    // -----------------------------------------------------------------------
    // audit finding N9 — kimi is refreshable AND checks expiry.
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn expired_kimi_with_a_refresh_token_reports_refresh_failed() {
        for provider in ["kimi", "kimi-coding"] {
            assert!(
                is_refreshable_provider(provider),
                "{provider} must be refreshable"
            );
            assert!(
                is_check_expiry_provider(provider),
                "{provider} must check expiry"
            );
        }

        let state = test_state().await;
        let expired = (Utc::now() - ChronoDuration::minutes(5)).to_rfc3339();

        // kimi has no refresh transport, so the attempt fails — and because
        // kimi checks expiry the operator is told the refresh failed rather
        // than being left with a bare "Token expired".
        let with_refresh = ProviderConnection {
            id: "conn-kimi".to_string(),
            provider: "kimi".to_string(),
            auth_type: "oauth".to_string(),
            access_token: Some("expired".to_string()),
            refresh_token: Some("refresh".to_string()),
            expires_at: Some(expired.clone()),
            ..Default::default()
        };
        let result =
            test_oauth_connection(&state, &with_refresh, &super::EffectiveProxy::default()).await;
        assert!(!result.valid);
        assert_eq!(
            result.error.as_deref(),
            Some("Token expired and refresh failed")
        );

        // With no refresh token there is nothing to attempt, so it stays the
        // plain expiry message.
        let without_refresh = ProviderConnection {
            refresh_token: None,
            ..with_refresh.clone()
        };
        let result =
            test_oauth_connection(&state, &without_refresh, &super::EffectiveProxy::default())
                .await;
        assert!(!result.valid);
        assert_eq!(result.error.as_deref(), Some("Token expired"));
    }

    async fn test_state() -> AppState {
        let temp = tempfile::tempdir().expect("tempdir");
        let db = Arc::new(crate::db::Db::load_from(temp.path()).await.expect("db"));
        AppState::new(db)
    }
}

/// openproxy-l0r0 finding 3: grok-cli, qoder and kimchi OAuth connections used
/// to have no probe arm, so every test of one returned
/// invalid("Provider test not supported") and persisted testStatus "error"
/// regardless of whether the token was valid. The negative case already
/// existed by default, which is exactly why this went unnoticed — only the
/// positive arm was missing.
#[cfg(test)]
mod oauth_probe_coverage {
    use super::{classify_oauth_probe, oauth_probe_request, uses_token_exists_shortcut};

    /// The gate compared against the bare id `"codebuddy"`, which matches no
    /// provider in the registry (`codebuddy-cn` / `codebuddy-intl`). Both
    /// CodeBuddy variants therefore fell through to
    /// `invalid("Provider test not supported")` and persisted
    /// `testStatus: "error"` no matter what the token held.
    #[test]
    fn codebuddy_uses_the_token_exists_shortcut() {
        assert!(uses_token_exists_shortcut("codebuddy-cn"));
        assert!(uses_token_exists_shortcut("cursor"));
        assert!(!uses_token_exists_shortcut("codebuddy"));
        assert!(!uses_token_exists_shortcut("openai"));
    }

    /// 9router `classifyOAuthProbeResult` (testUtils.js:137-159): an
    /// out-of-credits Grok account has a working token, so it must stay active
    /// with a warning rather than being marked broken.
    #[test]
    fn grok_cli_402_is_a_soft_success_with_a_warning() {
        let (valid, warning, error) = classify_oauth_probe("grok-cli", 402);
        assert!(valid, "an out-of-credits Grok account must stay active");
        assert!(
            warning
                .as_deref()
                .unwrap_or_default()
                .contains("spending limit"),
            "the operator needs the reason, got {warning:?}"
        );
        assert!(error.is_none());

        let (valid, warning, error) = classify_oauth_probe("grok-cli", 200);
        assert!(valid && warning.is_none() && error.is_none());

        let (valid, _, error) = classify_oauth_probe("grok-cli", 401);
        assert!(!valid);
        assert_eq!(error.as_deref(), Some("Token invalid or revoked"));

        let (valid, _, error) = classify_oauth_probe("grok-cli", 403);
        assert!(!valid);
        assert_eq!(error.as_deref(), Some("Access denied"));

        // 402 is a soft success only where the provider declares it.
        let (valid, _, error) = classify_oauth_probe("openai", 402);
        assert!(!valid);
        assert_eq!(error.as_deref(), Some("API returned 402"));

        // A 500 from an upstream outage is never a pass.
        let (valid, _, error) = classify_oauth_probe("grok-cli", 500);
        assert!(!valid);
        assert_eq!(error.as_deref(), Some("API returned 500"));
    }

    /// Codex accepts a 400 unconditionally (`acceptStatuses: [400]`) and has no
    /// `softFailMessage` for it — the 400 proves auth and nothing more, so it
    /// is a silent success rather than a warning.
    #[test]
    fn codex_400_is_a_silent_success() {
        let (valid, warning, error) = classify_oauth_probe("codex", 400);
        assert!(valid);
        assert!(warning.is_none());
        assert!(error.is_none());
    }

    #[test]
    fn the_three_missing_providers_now_have_a_probe() {
        for provider in ["grok-cli", "qoder", "kimchi"] {
            let probe = oauth_probe_request(provider, "test-token")
                .unwrap_or_else(|| panic!("{provider} still has no probe arm"));
            assert_eq!(probe.method, reqwest::Method::GET, "{provider}");
            assert!(
                probe.url.starts_with("https://"),
                "{provider} probe must not be relative: {}",
                probe.url
            );
            assert!(
                probe
                    .headers
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case("authorization")),
                "{provider} probe must send the credential"
            );
        }
    }

    /// Qoder serves two hosts and picks between them by token prefix, so the
    /// probe must follow the executor rather than hardcode one.
    #[test]
    fn qoder_probe_follows_the_executors_host_choice() {
        let plain = oauth_probe_request("qoder", "sk-plain").unwrap();
        let session = oauth_probe_request("qoder", "jt-session").unwrap();
        assert_ne!(
            plain.url, session.url,
            "the qoder probe ignores the token-prefix host choice"
        );
    }
}
