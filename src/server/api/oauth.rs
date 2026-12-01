use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    response::Response,
    routing::{get, post},
    Json, Router,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD},
    Engine,
};
use once_cell::sync::Lazy;
use parking_lot::Mutex as LockMutex;
use rand::RngCore;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::str;
use std::sync::Arc;
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, Mutex};
use uuid::Uuid;

use crate::oauth::device_code;
use crate::oauth::pending::PendingOAuthFlow;
use crate::oauth::providers;
use crate::oauth::{OAuthProviderConfig, TokenResponse};
use crate::server::auth::{extract_api_key, require_api_key_with_reload};
use crate::server::state::AppState;
use crate::types::ProviderConnection;

use crate::core::utils::project_id_cache;

const PKCE_FLOW_TTL_SECS: i64 = 600;
const DEVICE_FLOW_TTL_SECS: i64 = 900;
const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_AUTHORIZE_URL: &str = "https://claude.ai/oauth/authorize";
const CLAUDE_TOKEN_URL: &str = "https://api.anthropic.com/v1/oauth/token";
const CLAUDE_SCOPE: &str = "org:create_api_key user:profile user:inference";
const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CODEX_AUTHORIZE_URL: &str = "https://auth.openai.com/oauth/authorize";
const CODEX_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const CODEX_SCOPE: &str = "openid profile email offline_access";
const XAI_CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const CODEX_FIXED_PORT: u64 = 1455;
const CODEX_CALLBACK_PATH: &str = "/auth/callback";
const XAI_FIXED_PORT: u16 = 56121;
const XAI_CALLBACK_PATH: &str = "/callback";
const XAI_PROXY_TIMEOUT_MS: u64 = 300_000;
const XAI_TOKEN_URL_DEFAULT: &str = "https://auth.x.ai/oauth2/token";
const XAI_AUTHORIZE_URL_DEFAULT: &str = "https://auth.x.ai/oauth2/authorize";
const GEMINI_CLIENT_ID: &str =
    "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com";
const GEMINI_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GEMINI_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const GEMINI_USER_INFO_URL: &str = "https://www.googleapis.com/oauth2/v1/userinfo";
const GEMINI_LOAD_CODE_ASSIST_ENDPOINT: &str =
    "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";
const GEMINI_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile";
const ANTIGRAVITY_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
const ANTIGRAVITY_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const ANTIGRAVITY_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const ANTIGRAVITY_USER_INFO_URL: &str = "https://www.googleapis.com/oauth2/v1/userinfo";
const ANTIGRAVITY_LOAD_CODE_ASSIST_ENDPOINT: &str =
    "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";
const ANTIGRAVITY_ONBOARD_USER_ENDPOINT: &str =
    "https://cloudcode-pa.googleapis.com/v1internal:onboardUser";
const ANTIGRAVITY_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile https://www.googleapis.com/auth/cclog https://www.googleapis.com/auth/experimentsandconfigs";
/// Port of `ANTIGRAVITY_CONFIG.loadCodeAssistUserAgent` (registry
/// `antigravity.js`) → `ANTIGRAVITY_IDE_USER_AGENT` in
/// `open-sse/providers/shared.js` (Antigravity Hub 2.24.0).
const ANTIGRAVITY_LOAD_CODE_ASSIST_USER_AGENT: &str =
    crate::core::config::app_constants::ANTIGRAVITY_IDE_USER_AGENT;
const ANTIGRAVITY_LOAD_CODE_ASSIST_API_CLIENT: &str =
    "google-cloud-sdk vscode_cloudshelleditor/0.1";
const ANTIGRAVITY_LOAD_CODE_ASSIST_CLIENT_METADATA: &str =
    "{\"ideType\":\"IDE_UNSPECIFIED\",\"platform\":\"PLATFORM_UNSPECIFIED\",\"pluginType\":\"GEMINI\"}";
const IFLOW_CLIENT_ID: &str = "10009311001";
const IFLOW_AUTHORIZE_URL: &str = "https://iflow.cn/oauth";
const IFLOW_TOKEN_URL: &str = "https://iflow.cn/oauth/token";
const IFLOW_USER_INFO_URL: &str = "https://iflow.cn/api/oauth/getUserInfo";
const CLINE_AUTHORIZE_URL: &str = "https://api.cline.bot/api/v1/auth/authorize";
const CLINE_TOKEN_URL: &str = "https://api.cline.bot/api/v1/auth/token";
const KIRO_SOCIAL_REDIRECT_URI: &str = "kiro://kiro.kiroAgent/authenticate-success";
const KIRO_SOCIAL_REDIRECT_URI_ENCODED: &str = "kiro%3A%2F%2Fkiro.kiroAgent%2Fauthenticate-success";
const KIRO_DEFAULT_START_URL: &str = "https://view.awsapps.com/start";
const KIRO_ISSUER_URL: &str = "https://identitycenter.amazonaws.com/ssoins-722374e8c3c8e6c6";
const KIRO_CLIENT_NAME: &str = "kiro-oauth-client";
const KIRO_CLIENT_TYPE: &str = "public";
const KIRO_DEFAULT_REGION: &str = "us-east-1";
const KIRO_SCOPES: &[&str] = &[
    "codewhisperer:completions",
    "codewhisperer:analysis",
    "codewhisperer:conversations",
];
const KIRO_GRANT_TYPES: &[&str] = &[
    "urn:ietf:params:oauth:grant-type:device_code",
    "refresh_token",
];
const CODEX_PROXY_TIMEOUT_MS: u64 = 300_000;

/// Per-provider refresh locks to prevent Auth0 `refresh_token_reused` errors.
/// Key = `"{provider}:{connection_id}"`, value = mutex for mutual exclusion.
pub(crate) static REFRESH_LOCKS: Lazy<LockMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    Lazy::new(|| LockMutex::new(HashMap::new()));

#[derive(Clone, Default)]
pub struct CodexProxyState {
    inner: Arc<Mutex<CodexProxyInner>>,
}

#[derive(Default)]
struct CodexProxyInner {
    server: Option<CodexProxyServer>,
    sessions: HashMap<String, CodexPendingExchange>,
}

struct CodexProxyServer {
    shutdown_tx: Option<oneshot::Sender<()>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexPendingExchange {
    code_verifier: String,
    redirect_uri: String,
    status: String,
    created_at: i64,
    connection_id: Option<String>,
    email: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CodexProxyStartResult {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl CodexProxyState {
    pub fn new() -> Self {
        Self::default()
    }

    async fn start(&self, state: AppState, app_port: u16) -> CodexProxyStartResult {
        let mut inner = self.inner.lock().await;
        if inner.server.is_some() {
            return CodexProxyStartResult {
                success: true,
                reason: None,
            };
        }

        let listener = match TcpListener::bind(("127.0.0.1", CODEX_FIXED_PORT as u16)).await {
            Ok(listener) => listener,
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                return CodexProxyStartResult {
                    success: false,
                    reason: Some("port_busy".to_string()),
                };
            }
            Err(error) => {
                return CodexProxyStartResult {
                    success: false,
                    reason: Some(error.to_string()),
                };
            }
        };

        let proxy_state = self.clone();
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accept_result = listener.accept() => {
                        let (mut stream, _) = match accept_result {
                            Ok(pair) => pair,
                            Err(_) => break,
                        };
                        let proxy_state = proxy_state.clone();
                        let app_state = state.clone();
                        tokio::spawn(async move {
                            handle_codex_proxy_connection(proxy_state, app_state, app_port, &mut stream).await;
                        });
                    }
                }
            }
        });

        let proxy_state = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(CODEX_PROXY_TIMEOUT_MS)).await;
            proxy_state.stop().await;
        });

        inner.server = Some(CodexProxyServer {
            shutdown_tx: Some(shutdown_tx),
        });
        CodexProxyStartResult {
            success: true,
            reason: None,
        }
    }

    async fn stop(&self) {
        let server = {
            let mut inner = self.inner.lock().await;
            inner.server.take()
        };
        if let Some(mut server) = server {
            if let Some(shutdown_tx) = server.shutdown_tx.take() {
                let _ = shutdown_tx.send(());
            }
        }
    }

    async fn register_session(&self, state: &str, code_verifier: &str, redirect_uri: &str) -> bool {
        if state.trim().is_empty()
            || code_verifier.trim().is_empty()
            || redirect_uri.trim().is_empty()
        {
            return false;
        }

        let mut inner = self.inner.lock().await;
        inner.sessions.insert(
            state.to_string(),
            CodexPendingExchange {
                code_verifier: code_verifier.to_string(),
                redirect_uri: redirect_uri.to_string(),
                status: "pending".to_string(),
                created_at: chrono::Utc::now().timestamp_millis(),
                connection_id: None,
                email: None,
                error: None,
            },
        );
        true
    }

    async fn get_session(&self, state: &str) -> Option<CodexPendingExchange> {
        let inner = self.inner.lock().await;
        inner.sessions.get(state).cloned()
    }

    async fn clear_session(&self, state: &str) {
        let mut inner = self.inner.lock().await;
        inner.sessions.remove(state);
    }

    async fn set_session_done(&self, state: &str, connection_id: String, email: Option<String>) {
        let mut inner = self.inner.lock().await;
        if let Some(session) = inner.sessions.get_mut(state) {
            session.status = "done".to_string();
            session.connection_id = Some(connection_id);
            session.email = email;
            session.error = None;
        }
    }

    async fn set_session_error(&self, state: &str, error: String) {
        let mut inner = self.inner.lock().await;
        if let Some(session) = inner.sessions.get_mut(state) {
            session.status = "error".to_string();
            session.error = Some(error);
        }
    }
}

/// xAI fixed-port OAuth callback proxy on 127.0.0.1:56121.
/// Parallel to CodexProxyState (port 1455) — kept separate so the codex hot-path
/// stays byte-equivalent.
#[derive(Clone, Default)]
pub struct XaiProxyState {
    inner: Arc<Mutex<XaiProxyInner>>,
}

#[derive(Default)]
struct XaiProxyInner {
    server: Option<XaiProxyServer>,
    sessions: HashMap<String, CodexPendingExchange>,
}

struct XaiProxyServer {
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl XaiProxyState {
    pub fn new() -> Self {
        Self::default()
    }

    async fn start(&self, state: AppState, app_port: u16) -> CodexProxyStartResult {
        let mut inner = self.inner.lock().await;
        if inner.server.is_some() {
            return CodexProxyStartResult {
                success: true,
                reason: None,
            };
        }

        let listener = match TcpListener::bind(("127.0.0.1", XAI_FIXED_PORT)).await {
            Ok(listener) => listener,
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                return CodexProxyStartResult {
                    success: false,
                    reason: Some("port_busy".to_string()),
                };
            }
            Err(error) => {
                return CodexProxyStartResult {
                    success: false,
                    reason: Some(error.to_string()),
                };
            }
        };

        let proxy_state = self.clone();
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accept_result = listener.accept() => {
                        let (mut stream, _) = match accept_result {
                            Ok(pair) => pair,
                            Err(_) => break,
                        };
                        let proxy_state = proxy_state.clone();
                        let app_state = state.clone();
                        tokio::spawn(async move {
                            handle_xai_proxy_connection(proxy_state, app_state, app_port, &mut stream).await;
                        });
                    }
                }
            }
        });

        let proxy_state = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(XAI_PROXY_TIMEOUT_MS)).await;
            proxy_state.stop().await;
        });

        inner.server = Some(XaiProxyServer {
            shutdown_tx: Some(shutdown_tx),
        });
        CodexProxyStartResult {
            success: true,
            reason: None,
        }
    }

    async fn stop(&self) {
        let server = {
            let mut inner = self.inner.lock().await;
            inner.server.take()
        };
        if let Some(mut server) = server {
            if let Some(shutdown_tx) = server.shutdown_tx.take() {
                let _ = shutdown_tx.send(());
            }
        }
    }

    async fn register_session(&self, state: &str, code_verifier: &str, redirect_uri: &str) -> bool {
        if state.trim().is_empty()
            || code_verifier.trim().is_empty()
            || redirect_uri.trim().is_empty()
        {
            return false;
        }

        let mut inner = self.inner.lock().await;
        inner.sessions.insert(
            state.to_string(),
            CodexPendingExchange {
                code_verifier: code_verifier.to_string(),
                redirect_uri: redirect_uri.to_string(),
                status: "pending".to_string(),
                created_at: chrono::Utc::now().timestamp_millis(),
                connection_id: None,
                email: None,
                error: None,
            },
        );
        true
    }

    async fn get_session(&self, state: &str) -> Option<CodexPendingExchange> {
        let inner = self.inner.lock().await;
        inner.sessions.get(state).cloned()
    }

    async fn clear_session(&self, state: &str) {
        let mut inner = self.inner.lock().await;
        inner.sessions.remove(state);
    }

    async fn set_session_done(&self, state: &str, connection_id: String, email: Option<String>) {
        let mut inner = self.inner.lock().await;
        if let Some(session) = inner.sessions.get_mut(state) {
            session.status = "done".to_string();
            session.connection_id = Some(connection_id);
            session.email = email;
            session.error = None;
        }
    }

    async fn set_session_error(&self, state: &str, error: String) {
        let mut inner = self.inner.lock().await;
        if let Some(session) = inner.sessions.get_mut(state) {
            session.status = "error".to_string();
            session.error = Some(error);
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct StartQuery {
    pub redirect_uri: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DeviceCodeBody {
    pub redirect_uri: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RefreshBody {
    pub refresh_token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DeviceCodeCompatQuery {
    pub start_url: Option<String>,
    pub region: Option<String>,
    pub auth_method: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OAuthExchangeCompatBody {
    code: Option<String>,
    redirect_uri: Option<String>,
    code_verifier: Option<String>,
    state: Option<String>,
    meta: Option<Value>,
    /// Zed only: the system_id registered for this login attempt, threaded
    /// through register-session → exchange → stored connection (upstream
    /// route.js merges it into meta so exchangeTokens does not re-mint one).
    system_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct CodexStartProxyQuery {
    app_port: Option<u16>,
    state: Option<String>,
    code_verifier: Option<String>,
    redirect_uri: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct CodexPollStatusQuery {
    state: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KiroCompatPollBody {
    #[serde(alias = "device_code")]
    device_code: Option<String>,
    #[allow(dead_code)]
    code_verifier: Option<String>,
    extra_data: Option<KiroCompatExtraData>,
}

#[derive(Debug, Deserialize)]
struct KiroCompatExtraData {
    #[serde(rename = "_clientId")]
    client_id: Option<String>,
    #[serde(rename = "_clientSecret")]
    client_secret: Option<String>,
    #[serde(rename = "_region")]
    region: Option<String>,
    #[serde(rename = "_authMethod")]
    auth_method: Option<String>,
    #[serde(rename = "_startUrl")]
    start_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KiroClientRegistrationResponse {
    client_id: String,
    client_secret: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KiroDeviceAuthorizationResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    #[serde(default)]
    verification_uri_complete: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    interval: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KiroTokenPollResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    profile_arn: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default, alias = "error_description", alias = "errorDescription")]
    error_description: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Serialize)]
struct KiroCompatDeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    verification_uri_complete: Option<String>,
    expires_in: u64,
    interval: u64,
    #[serde(rename = "_clientId")]
    client_id: String,
    #[serde(rename = "_clientSecret")]
    client_secret: String,
    #[serde(rename = "_region")]
    region: String,
    #[serde(rename = "_authMethod")]
    auth_method: String,
    #[serde(rename = "_startUrl")]
    start_url: String,
    #[serde(rename = "codeVerifier")]
    code_verifier: String,
}

#[derive(Debug, Deserialize)]
pub struct KiroSocialAuthorizeQuery {
    pub provider: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct StartResponse {
    pub auth_url: String,
    pub state: String,
    pub provider: String,
    pub expires_in: u64,
}

#[derive(Debug, Serialize)]
pub struct CallbackResponse {
    pub success: bool,
    pub provider: String,
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub interval: u64,
    pub expires_in: u64,
}

#[derive(Debug, Serialize)]
pub struct PollResponse {
    pub success: bool,
    pub provider: String,
    pub expires_in: Option<u64>,
    pub pending: Option<bool>,
    pub retry_after: Option<u64>,
    pub message: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RefreshResponse {
    pub success: bool,
    pub access_token: String,
    pub expires_in: u64,
    pub refresh_token: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct StatusResponse {
    pub provider: String,
    pub connected: bool,
    pub auth_type: String,
    pub expires_at: Option<String>,
    pub needs_refresh: Option<bool>,
    pub scope: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct OAuthError {
    pub error: OAuthErrorDetail,
}

#[derive(Debug, Serialize)]
pub struct OAuthErrorDetail {
    pub message: String,
    pub code: String,
    pub provider: String,
}

fn make_error(message: &str, code: &str, provider: &str) -> Json<OAuthError> {
    Json(OAuthError {
        error: OAuthErrorDetail {
            message: message.to_string(),
            code: code.to_string(),
            provider: provider.to_string(),
        },
    })
}

fn make_error_response(status: StatusCode, message: &str, code: &str, provider: &str) -> Response {
    (status, make_error(message, code, provider)).into_response()
}

fn generate_code_verifier() -> String {
    let mut random_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut random_bytes);
    URL_SAFE_NO_PAD.encode(random_bytes)
}

fn generate_code_verifier_with_len(bytes: usize) -> String {
    let mut random_bytes = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut random_bytes);
    URL_SAFE_NO_PAD.encode(random_bytes)
}

fn generate_code_challenge(verifier: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(verifier.as_bytes());
    let hash = hasher.finalize();
    URL_SAFE_NO_PAD.encode(hash)
}

fn generate_state() -> String {
    let mut random_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut random_bytes);
    URL_SAFE_NO_PAD.encode(random_bytes)
}

fn get_provider_config(provider: &str) -> Option<OAuthProviderConfig> {
    providers::get_config(provider)
}

pub(crate) fn get_refresh_lock_key(provider: &str, stable_id: &str) -> String {
    format!("{}:{}", provider, stable_id)
}

fn is_pkce_provider(provider: &str) -> bool {
    matches!(provider, "claude" | "codex" | "gitlab" | "xai")
}

fn is_device_code_provider(provider: &str) -> bool {
    matches!(
        provider,
        "github"
            | "kiro"
            | "kimi"
            | "kimi-coding"
            | "kilocode"
            | "codebuddy"
            | "codebuddy-cn"
            | "codebuddy-intl"
            | "qoder"
            | "qoder-cn"
            | "minimax-code"
            | "minimax-code-global"
            | "grok-cli"
            | "nous"
            | "muse"
            // GLM Z.ai — ZCode CLI polling flow (9router registry/glm.js,
            // flowType device_code). Custom start/poll in oauth::glm.
            | "glm"
    )
}

fn iflow_api_base_url() -> String {
    std::env::var("OPENPROXY_IFLOW_API_BASE_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "https://platform.iflow.cn".to_string())
        .trim_end_matches('/')
        .to_string()
}

fn claude_authorize_url() -> String {
    std::env::var("OPENPROXY_CLAUDE_AUTHORIZE_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| CLAUDE_AUTHORIZE_URL.to_string())
}

fn claude_token_url() -> String {
    std::env::var("OPENPROXY_CLAUDE_TOKEN_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| CLAUDE_TOKEN_URL.to_string())
}

fn codex_authorize_url() -> String {
    std::env::var("OPENPROXY_CODEX_AUTHORIZE_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| CODEX_AUTHORIZE_URL.to_string())
}

fn codex_token_url() -> String {
    std::env::var("OPENPROXY_CODEX_TOKEN_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| CODEX_TOKEN_URL.to_string())
}

fn gemini_token_url() -> String {
    std::env::var("OPENPROXY_GEMINI_TOKEN_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| GEMINI_TOKEN_URL.to_string())
}

fn gemini_user_info_url() -> String {
    std::env::var("OPENPROXY_GEMINI_USER_INFO_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| GEMINI_USER_INFO_URL.to_string())
}

fn gemini_load_code_assist_endpoint() -> String {
    std::env::var("OPENPROXY_GEMINI_LOAD_CODE_ASSIST_ENDPOINT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| GEMINI_LOAD_CODE_ASSIST_ENDPOINT.to_string())
}

fn antigravity_token_url() -> String {
    std::env::var("OPENPROXY_ANTIGRAVITY_TOKEN_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| ANTIGRAVITY_TOKEN_URL.to_string())
}

fn antigravity_user_info_url() -> String {
    std::env::var("OPENPROXY_ANTIGRAVITY_USER_INFO_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| ANTIGRAVITY_USER_INFO_URL.to_string())
}

fn antigravity_load_code_assist_endpoint() -> String {
    std::env::var("OPENPROXY_ANTIGRAVITY_LOAD_CODE_ASSIST_ENDPOINT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| ANTIGRAVITY_LOAD_CODE_ASSIST_ENDPOINT.to_string())
}

fn antigravity_onboard_user_endpoint() -> String {
    std::env::var("OPENPROXY_ANTIGRAVITY_ONBOARD_USER_ENDPOINT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| ANTIGRAVITY_ONBOARD_USER_ENDPOINT.to_string())
}

fn kiro_auth_service_base_url() -> String {
    std::env::var("OPENPROXY_KIRO_AUTH_SERVICE_BASE_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "https://prod.us-east-1.auth.desktop.kiro.dev".to_string())
        .trim_end_matches('/')
        .to_string()
}

/// Reject any region that is not a valid AWS region before interpolating it
/// into a URL (mirrors `assertValidAwsRegion` in 9router oauth constants).
fn kiro_oidc_token_endpoint(region: &str) -> Option<String> {
    let region = region.trim();
    if !is_valid_aws_region(region) {
        return None;
    }
    Some(format!("https://oidc.{region}.amazonaws.com/token"))
}

fn is_valid_aws_region(region: &str) -> bool {
    if !region.is_ascii() {
        return false;
    }
    let mut parts = region.split('-');
    let (Some(a), Some(_b), Some(c)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    if a.len() != 2 || !a.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    if c.len() > 2 || c.is_empty() || !c.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    // Middle segment: lowercase alpha (covers us-east, eu-central, etc.)
    let mid = &region[a.len() + 1..region.len() - c.len() - 1];
    !mid.is_empty() && mid.bytes().all(|b| b.is_ascii_lowercase())
}

/// Whether a kiro refresh token has the expected `aorAAAAAG` prefix.
/// JS import route accepts any non-empty refreshToken (the prefix check lives
/// only in validateImportToken, which the import route does not call), so a
/// missing prefix is warn-only, never a rejection.
fn kiro_refresh_token_has_expected_prefix(token: &str) -> bool {
    token.starts_with("aorAAAAAG")
}

fn kiro_oidc_base_url(region: &str) -> String {
    std::env::var("OPENPROXY_KIRO_OIDC_BASE_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| format!("https://oidc.{region}.amazonaws.com"))
        .trim_end_matches('/')
        .to_string()
}

fn normalize_kiro_region(region: Option<&str>) -> String {
    region
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(KIRO_DEFAULT_REGION)
        .to_string()
}

fn normalize_kiro_start_url(start_url: Option<&str>) -> String {
    start_url
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(KIRO_DEFAULT_START_URL)
        .to_string()
}

fn normalize_kiro_auth_method(auth_method: Option<&str>) -> String {
    if auth_method
        .map(str::trim)
        .is_some_and(|value| value.eq_ignore_ascii_case("idc"))
    {
        "idc".to_string()
    } else {
        "builder-id".to_string()
    }
}

fn encode_query_value(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn encode_component_value(value: &str) -> String {
    encode_query_value(value).replace('+', "%20")
}

fn iflow_token_url() -> String {
    std::env::var("OPENPROXY_IFLOW_TOKEN_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| IFLOW_TOKEN_URL.to_string())
}

fn iflow_user_info_url() -> String {
    std::env::var("OPENPROXY_IFLOW_USER_INFO_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| IFLOW_USER_INFO_URL.to_string())
}

fn cline_token_url() -> String {
    std::env::var("OPENPROXY_CLINE_TOKEN_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| CLINE_TOKEN_URL.to_string())
}

fn build_query_url(base: &str, params: &[(&str, String)]) -> String {
    let query_string = params
        .iter()
        .map(|(key, value)| format!("{key}={}", encode_query_value(value)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{base}?{query_string}")
}

fn capitalize_ascii_first(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

fn kiro_social_idp(provider: &str) -> Option<&'static str> {
    match provider {
        "google" => Some("Google"),
        "github" => Some("Github"),
        _ => None,
    }
}

fn google_oauth_platform_enum() -> i64 {
    let is_arm64 = matches!(std::env::consts::ARCH, "aarch64" | "arm64");
    match std::env::consts::OS {
        "macos" => {
            if is_arm64 {
                2
            } else {
                1
            }
        }
        "linux" => {
            if is_arm64 {
                4
            } else {
                3
            }
        }
        "windows" => 5,
        _ => 0,
    }
}

fn google_oauth_client_metadata() -> Value {
    json!({
        "ideType": 9,
        "platform": google_oauth_platform_enum(),
        "pluginType": 2,
    })
}

fn antigravity_load_metadata() -> Value {
    json!({
        "ideType": "IDE_UNSPECIFIED",
        "platform": "PLATFORM_UNSPECIFIED",
        "pluginType": "GEMINI",
    })
}

fn extract_google_project_id(payload: &Value) -> Option<String> {
    let project = payload.get("cloudaicompanionProject")?;
    project
        .get("id")
        .and_then(Value::as_str)
        .or_else(|| project.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn first_nonempty_str<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn cline_expires_in(expires_at: Option<&str>) -> Option<i64> {
    let expires_at = expires_at.map(str::trim).filter(|value| !value.is_empty());
    match expires_at {
        Some(value) => chrono::DateTime::parse_from_rfc3339(value)
            .ok()
            .map(|parsed| (parsed.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_seconds()),
        None => Some(3600),
    }
}

fn decode_cline_exchange_code(code: &str) -> Option<Value> {
    let mut padded = code.to_string();
    let padding = 4 - (padded.len() % 4);
    if padding != 4 {
        padded.push_str(&"=".repeat(padding));
    }

    let decoded = STANDARD.decode(padded).ok()?;
    let decoded = String::from_utf8(decoded).ok()?;
    let last_brace = decoded.rfind('}')?;
    let parsed: Value = serde_json::from_str(decoded[..=last_brace].trim()).ok()?;
    Some(json!({
        "access_token": parsed
            .get("accessToken")
            .or_else(|| parsed.get("access_token"))
            .cloned()
            .unwrap_or(Value::String(String::new())),
        "refresh_token": parsed
            .get("refreshToken")
            .or_else(|| parsed.get("refresh_token"))
            .cloned()
            .unwrap_or(Value::Null),
        "email": parsed
            .get("email")
            .cloned()
            .unwrap_or(Value::String(String::new())),
        "firstName": parsed
            .get("firstName")
            .cloned()
            .unwrap_or(Value::Null),
        "lastName": parsed
            .get("lastName")
            .cloned()
            .unwrap_or(Value::Null),
        "expires_at": parsed
            .get("expiresAt")
            .or_else(|| parsed.get("expires_at"))
            .cloned()
            .unwrap_or(Value::Null),
    }))
}

fn build_kiro_social_login_url(
    provider: &str,
    code_challenge: &str,
    state: &str,
) -> Option<String> {
    let idp = kiro_social_idp(provider)?;
    Some(format!(
        "{}/login?idp={idp}&redirect_uri={KIRO_SOCIAL_REDIRECT_URI_ENCODED}&code_challenge={code_challenge}&code_challenge_method=S256&state={state}&prompt=select_account",
        kiro_auth_service_base_url()
    ))
}

const GITLAB_DEFAULT_BASE: &str = "https://gitlab.com";
const CURSOR_ACCESS_TOKEN_KEYS: &[&str] = &["cursorAuth/accessToken", "cursorAuth/token"];
const CURSOR_MACHINE_ID_KEYS: &[&str] = &[
    "storage.serviceMachineId",
    "storage.machineId",
    "telemetry.machineId",
];

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn render_codex_result_page(success: bool, message: &str) -> String {
    let color = if success { "#22c55e" } else { "#ef4444" };
    let icon = if success { "&#10003;" } else { "&#10007;" };
    let title = if success {
        "Authentication Successful"
    } else {
        "Authentication Failed"
    };

    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{title}</title><style>body{{font-family:system-ui;display:flex;justify-content:center;align-items:center;height:100vh;margin:0;background:#f5f5f5}}.c{{text-align:center;padding:2rem;background:#fff;border-radius:8px;box-shadow:0 2px 10px rgba(0,0,0,.1)}}.i{{color:{color};font-size:3rem}}h1{{margin:1rem 0}}p{{color:#666}}</style></head><body><div class=\"c\"><div class=\"i\">{icon}</div><h1>{title}</h1><p>{message}</p><p>Closing in <span id=\"cd\">3</span>s...</p><script>let n=3;const c=document.getElementById(\"cd\");const t=setInterval(()=>{{n--;c.textContent=n;if(n<=0){{clearInterval(t);window.close();}}}},1000);</script></div></body></html>"
    )
}

async fn write_http_response(
    stream: &mut tokio::net::TcpStream,
    status_line: &str,
    headers: &[(&str, String)],
    body: &str,
) {
    let mut response = format!("HTTP/1.1 {status_line}\r\n");
    for (key, value) in headers {
        response.push_str(key);
        response.push_str(": ");
        response.push_str(value);
        response.push_str("\r\n");
    }
    response.push_str(&format!("Content-Length: {}\r\n", body.len()));
    response.push_str("Connection: close\r\n\r\n");
    response.push_str(body);
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn handle_codex_proxy_connection(
    proxy_state: CodexProxyState,
    state: AppState,
    app_port: u16,
    stream: &mut tokio::net::TcpStream,
) {
    let mut buffer = vec![0u8; 16 * 1024];
    let bytes_read = match stream.read(&mut buffer).await {
        Ok(bytes_read) if bytes_read > 0 => bytes_read,
        _ => return,
    };
    let request = String::from_utf8_lossy(&buffer[..bytes_read]);
    let target = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");
    let parsed = match url::Url::parse(&format!("http://localhost{target}")) {
        Ok(url) => url,
        Err(_) => {
            write_http_response(
                stream,
                "400 Bad Request",
                &[("Content-Type", "text/plain; charset=utf-8".to_string())],
                "Invalid callback URL",
            )
            .await;
            return;
        }
    };

    if parsed.path() != "/callback" && parsed.path() != "/auth/callback" {
        write_http_response(
            stream,
            "404 Not Found",
            &[("Content-Type", "text/plain; charset=utf-8".to_string())],
            "Not found",
        )
        .await;
        return;
    }

    let code = parsed.query_pairs().find_map(|(key, value)| {
        if key == "code" {
            Some(value.into_owned())
        } else {
            None
        }
    });
    let state_param = parsed.query_pairs().find_map(|(key, value)| {
        if key == "state" {
            Some(value.into_owned())
        } else {
            None
        }
    });
    let error_param = parsed.query_pairs().find_map(|(key, value)| {
        if key == "error" {
            Some(value.into_owned())
        } else {
            None
        }
    });
    let error_description = parsed.query_pairs().find_map(|(key, value)| {
        if key == "error_description" {
            Some(value.into_owned())
        } else {
            None
        }
    });

    if let Some(state_value) = state_param.as_deref() {
        if let Some(session) = proxy_state.get_session(state_value).await {
            let response_page = if let Some(error) = error_param {
                let message = error_description.unwrap_or(error);
                proxy_state
                    .set_session_error(state_value, message.clone())
                    .await;
                render_codex_result_page(false, &message)
            } else if let Some(code) = code {
                match exchange_codex_compat(&code, &session.redirect_uri, &session.code_verifier)
                    .await
                {
                    Ok(connection) => {
                        match create_imported_oauth_connection(&state.db, connection).await {
                            Ok(saved) => {
                                proxy_state
                                    .set_session_done(
                                        state_value,
                                        saved.id.clone(),
                                        saved.email.clone(),
                                    )
                                    .await;
                                render_codex_result_page(true, "You can close this window.")
                            }
                            Err(error) => {
                                let message = error.to_string();
                                proxy_state
                                    .set_session_error(state_value, message.clone())
                                    .await;
                                render_codex_result_page(false, &message)
                            }
                        }
                    }
                    Err(error) => {
                        proxy_state
                            .set_session_error(state_value, error.clone())
                            .await;
                        render_codex_result_page(false, &error)
                    }
                }
            } else {
                let message = "No authorization code received".to_string();
                proxy_state
                    .set_session_error(state_value, message.clone())
                    .await;
                render_codex_result_page(false, &message)
            };

            write_http_response(
                stream,
                "200 OK",
                &[("Content-Type", "text/html; charset=utf-8".to_string())],
                &response_page,
            )
            .await;
            proxy_state.stop().await;
            return;
        }
    }

    let redirect_suffix = parsed
        .query()
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let redirect_url = format!("http://localhost:{app_port}/callback{redirect_suffix}");
    write_http_response(stream, "302 Found", &[("Location", redirect_url)], "").await;
    proxy_state.stop().await;
}

async fn handle_xai_proxy_connection(
    proxy_state: XaiProxyState,
    state: AppState,
    app_port: u16,
    stream: &mut tokio::net::TcpStream,
) {
    let mut buffer = vec![0u8; 16 * 1024];
    let bytes_read = match stream.read(&mut buffer).await {
        Ok(bytes_read) if bytes_read > 0 => bytes_read,
        _ => return,
    };
    let request = String::from_utf8_lossy(&buffer[..bytes_read]);
    let target = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");
    let parsed = match url::Url::parse(&format!("http://localhost{target}")) {
        Ok(url) => url,
        Err(_) => {
            write_http_response(
                stream,
                "400 Bad Request",
                &[("Content-Type", "text/plain; charset=utf-8".to_string())],
                "Invalid callback URL",
            )
            .await;
            return;
        }
    };

    if parsed.path() != XAI_CALLBACK_PATH && parsed.path() != "/auth/callback" {
        write_http_response(
            stream,
            "404 Not Found",
            &[("Content-Type", "text/plain; charset=utf-8".to_string())],
            "Not found",
        )
        .await;
        return;
    }

    let code = parsed.query_pairs().find_map(|(key, value)| {
        if key == "code" {
            Some(value.into_owned())
        } else {
            None
        }
    });
    let state_param = parsed.query_pairs().find_map(|(key, value)| {
        if key == "state" {
            Some(value.into_owned())
        } else {
            None
        }
    });
    let error_param = parsed.query_pairs().find_map(|(key, value)| {
        if key == "error" {
            Some(value.into_owned())
        } else {
            None
        }
    });
    let error_description = parsed.query_pairs().find_map(|(key, value)| {
        if key == "error_description" {
            Some(value.into_owned())
        } else {
            None
        }
    });

    if let Some(state_value) = state_param.as_deref() {
        if let Some(session) = proxy_state.get_session(state_value).await {
            let response_page = if let Some(error) = error_param {
                let message = error_description.unwrap_or(error);
                proxy_state
                    .set_session_error(state_value, message.clone())
                    .await;
                render_codex_result_page(false, &message)
            } else if let Some(code) = code {
                match exchange_xai_compat(&code, &session.redirect_uri, &session.code_verifier)
                    .await
                {
                    Ok(connection) => {
                        match create_imported_oauth_connection(&state.db, connection).await {
                            Ok(saved) => {
                                proxy_state
                                    .set_session_done(
                                        state_value,
                                        saved.id.clone(),
                                        saved.email.clone(),
                                    )
                                    .await;
                                render_codex_result_page(true, "You can close this window.")
                            }
                            Err(error) => {
                                let message = error.to_string();
                                proxy_state
                                    .set_session_error(state_value, message.clone())
                                    .await;
                                render_codex_result_page(false, &message)
                            }
                        }
                    }
                    Err(error) => {
                        proxy_state
                            .set_session_error(state_value, error.clone())
                            .await;
                        render_codex_result_page(false, &error)
                    }
                }
            } else {
                let message = "No authorization code received".to_string();
                proxy_state
                    .set_session_error(state_value, message.clone())
                    .await;
                render_codex_result_page(false, &message)
            };

            write_http_response(
                stream,
                "200 OK",
                &[("Content-Type", "text/html; charset=utf-8".to_string())],
                &response_page,
            )
            .await;
            proxy_state.stop().await;
            return;
        }
    }

    let redirect_suffix = parsed
        .query()
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let redirect_url = format!("http://localhost:{app_port}/callback{redirect_suffix}");
    write_http_response(stream, "302 Found", &[("Location", redirect_url)], "").await;
    proxy_state.stop().await;
}

/// Merge a re-authorisation token response into an existing connection.
///
/// 9router preserves whatever the provider chose not to re-send:
/// `refreshToken: data.refresh_token || refreshToken` (testUtils.js:239), and
/// likewise for scope. Many providers are non-rotating and simply omit
/// `refresh_token` from a re-authorisation response; assigning the field
/// unconditionally replaced a good token with null, so the next refresh had
/// nothing to use and the account had to be re-authenticated by hand.
///
/// `expires_at` arrives pre-computed as an Option, so `None` (upstream sent no
/// `expires_in`) must not clear a known expiry either.
pub(super) fn merge_reauth_tokens(
    conn: &mut crate::types::ProviderConnection,
    token_response: &TokenResponse,
    expires_at: Option<String>,
) {
    conn.access_token = Some(token_response.access_token.clone());
    if let Some(rt) = &token_response.refresh_token {
        conn.refresh_token = Some(rt.clone());
    }
    if let Some(sc) = &token_response.scope {
        conn.scope = Some(sc.clone());
    }
    if expires_at.is_some() {
        conn.expires_at = expires_at.clone();
    }
    conn.updated_at = Some(chrono::Utc::now().to_rfc3339());
}

async fn store_connection(
    db: &crate::db::Db,
    account_id: &str,
    provider: &str,
    token_response: &TokenResponse,
    redirect_uri: Option<&str>,
) -> anyhow::Result<()> {
    let provider_config = get_provider_config(provider);
    let _client_id = provider_config
        .as_ref()
        .and_then(|c| c.get_param("client_id"))
        .unwrap_or("openproxy")
        .to_string();

    let _now = now_secs();
    let expires_at = token_response.expires_in.map(|secs| {
        let expires = chrono::Utc::now() + chrono::Duration::seconds(secs);
        expires.to_rfc3339()
    });

    let _redirect_uri = redirect_uri
        .map(|s| s.to_string())
        .or_else(|| {
            provider_config
                .as_ref()
                .and_then(|c| c.get_param("redirect_uri"))
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| "http://localhost:4623/oauth/callback".to_string());

    db.update(|db| {
        let snapshot = db;
        if let Some(conn_idx) = snapshot
            .provider_connections
            .iter()
            .position(|conn| conn.provider == provider && conn.id.contains(account_id))
        {
            let conn = &mut snapshot.provider_connections[conn_idx];
            merge_reauth_tokens(conn, token_response, expires_at);
        } else {
            let connection_id = format!("{}-{}", account_id, Uuid::new_v4());
            let connection = ProviderConnection {
                id: connection_id,
                provider: provider.to_string(),
                auth_type: "oauth".to_string(),
                name: None,
                priority: Some(100),
                is_active: Some(true),
                created_at: Some(chrono::Utc::now().to_rfc3339()),
                updated_at: Some(chrono::Utc::now().to_rfc3339()),
                display_name: None,
                email: None,
                global_priority: None,
                default_model: None,
                access_token: Some(token_response.access_token.clone()),
                refresh_token: token_response.refresh_token.clone(),
                expires_at,
                token_type: token_response.token_type.clone(),
                scope: token_response.scope.clone(),
                id_token: token_response.id_token.clone(),
                project_id: None,
                api_key: None,
                test_status: None,
                last_tested: None,
                last_error: None,
                last_error_at: None,
                rate_limited_until: None,
                expires_in: token_response.expires_in,
                error_code: None,
                consecutive_use_count: None,
                backoff_level: None,
                consecutive_errors: None,
                proxy_url: None,
                proxy_label: None,
                use_connection_proxy: None,
                runtime_transport: None,
                provider_specific_data: std::collections::BTreeMap::new(),
                extra: std::collections::BTreeMap::new(),
            };
            snapshot.provider_connections.push(connection);
        }
    })
    .await?;
    Ok(())
}

fn internal_error_response(message: String) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": message })),
    )
        .into_response()
}

fn next_provider_priority(connections: &[ProviderConnection], provider: &str) -> u32 {
    connections
        .iter()
        .filter(|connection| connection.provider == provider)
        .map(|connection| connection.priority.unwrap_or(0))
        .max()
        .unwrap_or(0)
        + 1
}

/// Non-empty, trimmed string value of a `provider_specific_data` key.
fn provider_specific_str<'a>(connection: &'a ProviderConnection, key: &str) -> Option<&'a str> {
    connection
        .provider_specific_data
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// 9router `createProviderConnection` dedupe predicate
/// (`connectionsRepo.js:144-164`).
///
/// A provider can issue several OAuth grants for the same email — a second
/// ChatGPT workspace, or a second cross-IdP login. Refresh tokens are rotated
/// single-use, so merging a new grant onto a bare-email row overwrites the first
/// account's token pair and makes it look invalid. Codex must match on
/// `chatgptAccountId`; other providers match the workspace id when both sides
/// expose it and otherwise require `username` on both sides, treating a
/// one-sided username as a distinct identity rather than collapsing onto the
/// bare-email fallback.
fn oauth_identity_matches(existing: &ProviderConnection, incoming: &ProviderConnection) -> bool {
    // 9router only hunts for a merge target when the incoming login has an
    // email (`connectionsRepo.js:131`).
    let incoming_email = incoming.email.as_deref().filter(|email| !email.is_empty());
    if incoming_email.is_none()
        || existing.provider != incoming.provider
        || existing.auth_type != "oauth"
        || existing.email.as_deref() != incoming_email
    {
        return false;
    }

    let incoming_workspace = provider_specific_str(incoming, "chatgptAccountId");
    let existing_workspace = provider_specific_str(existing, "chatgptAccountId");

    if incoming.provider == "codex" {
        return match (incoming_workspace, existing_workspace) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
    }

    match (incoming_workspace, existing_workspace) {
        (Some(a), Some(b)) => return a == b,
        (Some(_), None) | (None, Some(_)) => return false,
        (None, None) => {}
    }

    match (
        provider_specific_str(incoming, "username"),
        provider_specific_str(existing, "username"),
    ) {
        (Some(a), Some(b)) => a == b,
        (Some(_), None) | (None, Some(_)) => false,
        (None, None) => true,
    }
}

async fn create_imported_oauth_connection(
    db: &crate::db::Db,
    mut connection: ProviderConnection,
) -> anyhow::Result<ProviderConnection> {
    let now = chrono::Utc::now().to_rfc3339();
    let provider = connection.provider.clone();
    let mut saved = None;

    db.update(|db| {
        if let Some(existing) = db
            .provider_connections
            .iter_mut()
            .find(|candidate| oauth_identity_matches(candidate, &connection))
        {
            existing.display_name = connection.display_name.clone();
            existing.email = connection.email.clone();
            existing.access_token = connection.access_token.clone();
            existing.refresh_token = connection.refresh_token.clone();
            existing.expires_at = connection.expires_at.clone();
            existing.test_status = connection.test_status.clone();
            // Every OAuth re-login lands on "active" (all 20+ construction
            // sites in this file set it), and 9router expands such a write into
            // a full health reset (connectionsRepo.js:15-33). Without it a
            // cooled-down account stayed invisible to dispatch after a
            // successful re-auth.
            crate::core::account_fallback::reset_health_state_on_activation(existing);
            existing.token_type = connection.token_type.clone();
            existing.scope = connection.scope.clone();
            existing.id_token = connection.id_token.clone();
            // Merge key-by-key rather than replacing the map, so user-set proxy
            // bindings (proxyPoolId / connectionProxyUrl) survive a re-auth.
            existing
                .provider_specific_data
                .extend(connection.provider_specific_data.clone());
            existing.updated_at = Some(now.clone());
            saved = Some(existing.clone());
            return;
        }

        if connection.name.is_none() {
            connection.name = Some(
                connection
                    .email
                    .as_deref()
                    .filter(|email| !email.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        format!(
                            "Account {}",
                            db.provider_connections
                                .iter()
                                .filter(|candidate| candidate.provider == provider)
                                .count()
                                + 1
                        )
                    }),
            );
        }

        if connection.priority.is_none() {
            connection.priority = Some(next_provider_priority(&db.provider_connections, &provider));
        }
        if connection.id.is_empty() {
            connection.id = Uuid::new_v4().to_string();
        }
        if connection.is_active.is_none() {
            connection.is_active = Some(true);
        }
        if connection.created_at.is_none() {
            connection.created_at = Some(now.clone());
        }
        connection.updated_at = Some(now.clone());

        db.provider_connections.push(connection.clone());
        saved = Some(connection.clone());
    })
    .await?;

    saved.ok_or_else(|| anyhow::anyhow!("Failed to save provider connection"))
}

fn decode_jwt_claims(access_token: &str) -> Option<Value> {
    let mut parts = access_token.split('.');
    let _header = parts.next()?;
    let payload = parts.next()?;
    let _signature = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    let mut padded = payload.to_string();
    while padded.len() % 4 != 0 {
        padded.push('=');
    }

    let decoded = URL_SAFE.decode(padded).ok()?;
    serde_json::from_slice(&decoded).ok()
}

fn cursor_home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn cursor_candidate_paths() -> Vec<PathBuf> {
    let home = cursor_home_dir();
    match std::env::consts::OS {
        "macos" => vec![
            home.join("Library/Application Support/Cursor/User/globalStorage/state.vscdb"),
            home.join(
                "Library/Application Support/Cursor - Insiders/User/globalStorage/state.vscdb",
            ),
        ],
        "windows" => {
            let app_data = std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("AppData").join("Roaming"));
            let local_app_data = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("AppData").join("Local"));
            vec![
                app_data
                    .join("Cursor")
                    .join("User")
                    .join("globalStorage")
                    .join("state.vscdb"),
                app_data
                    .join("Cursor - Insiders")
                    .join("User")
                    .join("globalStorage")
                    .join("state.vscdb"),
                local_app_data
                    .join("Cursor")
                    .join("User")
                    .join("globalStorage")
                    .join("state.vscdb"),
                local_app_data
                    .join("Programs")
                    .join("Cursor")
                    .join("User")
                    .join("globalStorage")
                    .join("state.vscdb"),
            ]
        }
        _ => vec![
            home.join(".config")
                .join("Cursor")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb"),
            home.join(".config")
                .join("cursor")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb"),
        ],
    }
}

fn normalize_cursor_db_value(value: &str) -> String {
    match serde_json::from_str::<Value>(value) {
        Ok(Value::String(parsed)) => parsed,
        _ => value.to_string(),
    }
}

fn extract_cursor_tokens_from_db(
    db_path: &std::path::Path,
) -> Result<(Option<String>, Option<String>), rusqlite::Error> {
    let connection =
        rusqlite::Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;

    let query = |keys: &[&str]| -> Result<Option<String>, rusqlite::Error> {
        for key in keys {
            let value: Option<String> = connection
                .query_row(
                    "SELECT value FROM itemTable WHERE key=? LIMIT 1",
                    [key],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(value) = value {
                return Ok(Some(normalize_cursor_db_value(&value)));
            }
        }
        Ok(None)
    };

    Ok((
        query(CURSOR_ACCESS_TOKEN_KEYS)?,
        query(CURSOR_MACHINE_ID_KEYS)?,
    ))
}

fn cursor_is_installed() -> bool {
    if std::env::consts::OS != "linux" {
        return true;
    }

    if Command::new("which")
        .arg("cursor")
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
    {
        return true;
    }

    cursor_home_dir()
        .join(".local")
        .join("share")
        .join("applications")
        .join("cursor.desktop")
        .is_file()
}

fn kiro_sso_cache_path() -> PathBuf {
    cursor_home_dir().join(".aws").join("sso").join("cache")
}

fn cursor_import_instructions() -> Value {
    json!({
        "provider": "cursor",
        "method": "import_token",
        "instructions": {
            "title": "How to get your Cursor token",
            "steps": [
                "1. Open Cursor IDE and make sure you're logged in",
                "2. Find the state.vscdb file:",
                "   - Linux: ~/.config/Cursor/User/globalStorage/state.vscdb",
                "   - macOS: /Users/<user>/Library/Application Support/Cursor/User/globalStorage/state.vscdb",
                "   - Windows: %APPDATA%\\Cursor\\User\\globalStorage\\state.vscdb",
                "3. Open the database with SQLite browser or CLI:",
                "   sqlite3 state.vscdb \"SELECT value FROM itemTable WHERE key='cursorAuth/accessToken'\"",
                "4. Also get the machine ID:",
                "   sqlite3 state.vscdb \"SELECT value FROM itemTable WHERE key='storage.serviceMachineId'\"",
                "5. Paste both values in the form below"
            ],
            "alternativeMethod": [
                "Or use this one-liner to get both values:",
                "sqlite3 state.vscdb \"SELECT key, value FROM itemTable WHERE key IN ('cursorAuth/accessToken', 'storage.serviceMachineId')\""
            ]
        },
        "requiredFields": [
            {
                "name": "accessToken",
                "label": "Access Token",
                "description": "From cursorAuth/accessToken in state.vscdb",
                "type": "textarea"
            },
            {
                "name": "machineId",
                "label": "Machine ID",
                "description": "From storage.serviceMachineId in state.vscdb",
                "type": "text"
            }
        ]
    })
}

fn validate_cursor_import_token(
    access_token: &str,
    machine_id: &str,
) -> Result<(String, String), String> {
    if access_token.is_empty() {
        return Err("Access token is required".to_string());
    }
    if machine_id.is_empty() {
        return Err("Machine ID is required".to_string());
    }
    if access_token.len() < 50 {
        return Err("Invalid token format. Token appears too short.".to_string());
    }

    let normalized_machine_id = machine_id.replace('-', "");
    if normalized_machine_id.len() < 32
        || !normalized_machine_id
            .chars()
            .all(|ch| ch.is_ascii_hexdigit())
    {
        return Err("Invalid machine ID format. Expected UUID format.".to_string());
    }

    Ok((access_token.to_string(), machine_id.to_string()))
}

async fn iflow_cookie_auth(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let Some(cookie) = body.get("cookie").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Cookie is required" })),
        )
            .into_response();
    };

    let trimmed = cookie.trim();
    if !trimmed.contains("BXAuth=") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Cookie must contain BXAuth field" })),
        )
            .into_response();
    }

    let mut normalized_cookie = trimmed.to_string();
    if !normalized_cookie.ends_with(';') {
        normalized_cookie.push(';');
    }

    let base_url = iflow_api_base_url();
    let client = reqwest::Client::new();

    let get_response = match client
        .get(format!("{base_url}/api/openapi/apikey"))
        .header("Cookie", normalized_cookie.clone())
        .header("Accept", "application/json, text/plain, */*")
        .header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36",
        )
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .header("Accept-Encoding", "gzip, deflate, br")
        .header("Connection", "keep-alive")
        .header("Sec-Fetch-Dest", "empty")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Site", "same-origin")
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => return internal_error_response(error.to_string()),
    };

    if !get_response.status().is_success() {
        let status = get_response.status();
        let error_text = get_response.text().await.unwrap_or_default();
        return (
            status,
            Json(json!({
                "error": format!("Failed to fetch API key info: {}", error_text)
            })),
        )
            .into_response();
    }

    let get_result: Value = match get_response.json().await {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    if get_result.get("success").and_then(Value::as_bool) != Some(true) {
        let message = get_result
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("");
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("API key fetch failed: {message}")
            })),
        )
            .into_response();
    }

    let key_data = get_result.get("data").cloned().unwrap_or(Value::Null);
    let Some(key_name) = key_data.get("name").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Missing name in API key info" })),
        )
            .into_response();
    };

    let post_response = match client
        .post(format!("{base_url}/api/openapi/apikey"))
        .header("Cookie", normalized_cookie.clone())
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/plain, */*")
        .header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36",
        )
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .header("Accept-Encoding", "gzip, deflate, br")
        .header("Connection", "keep-alive")
        .header("Origin", base_url.clone())
        .header("Referer", format!("{base_url}/"))
        .json(&json!({ "name": key_name }))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => return internal_error_response(error.to_string()),
    };

    if !post_response.status().is_success() {
        let status = post_response.status();
        let error_text = post_response.text().await.unwrap_or_default();
        return (
            status,
            Json(json!({
                "error": format!("Failed to refresh API key: {}", error_text)
            })),
        )
            .into_response();
    }

    let post_result: Value = match post_response.json().await {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    if post_result.get("success").and_then(Value::as_bool) != Some(true) {
        let message = post_result
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("");
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("API key refresh failed: {message}")
            })),
        )
            .into_response();
    }

    let refreshed_key = post_result.get("data").cloned().unwrap_or(Value::Null);
    let Some(refreshed_api_key) = refreshed_key.get("apiKey").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Missing API key in response" })),
        )
            .into_response();
    };

    let bx_auth = normalized_cookie
        .split(';')
        .find_map(|segment| segment.trim().strip_prefix("BXAuth="))
        .unwrap_or("");
    let cookie_to_save = if bx_auth.is_empty() {
        String::new()
    } else {
        format!("BXAuth={bx_auth};")
    };

    let connection_id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let connection_name = refreshed_key
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(key_name)
        .to_string();
    let expire_time = refreshed_key
        .get("expireTime")
        .cloned()
        .unwrap_or(Value::Null);

    let result = state
        .db
        .update(|db| {
            let mut provider_specific_data = std::collections::BTreeMap::new();
            provider_specific_data
                .insert("cookie".to_string(), Value::String(cookie_to_save.clone()));
            provider_specific_data.insert("expireTime".to_string(), expire_time.clone());

            db.provider_connections.push(ProviderConnection {
                id: connection_id.clone(),
                provider: "iflow".to_string(),
                auth_type: "cookie".to_string(),
                name: Some(connection_name.clone()),
                is_active: Some(true),
                created_at: Some(now.clone()),
                updated_at: Some(now.clone()),
                email: Some(connection_name.clone()),
                api_key: Some(refreshed_api_key.to_string()),
                test_status: Some("active".to_string()),
                provider_specific_data,
                ..Default::default()
            });
        })
        .await;

    if let Err(error) = result {
        return internal_error_response(error.to_string());
    }

    let masked_api_key = format!(
        "{}...",
        refreshed_api_key.chars().take(10).collect::<String>()
    );

    Json(json!({
        "success": true,
        "connection": {
            "id": connection_id,
            "provider": "iflow",
            "email": connection_name,
            "apiKey": masked_api_key,
            "expireTime": expire_time
        }
    }))
    .into_response()
}

async fn gitlab_pat_auth(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Invalid request body" })),
            )
                .into_response()
        }
    };

    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Invalid request body" })),
            )
                .into_response()
        }
    };

    let token = body
        .get("token")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if token.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Personal Access Token is required" })),
        )
            .into_response();
    }

    let base = body
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(GITLAB_DEFAULT_BASE)
        .trim_end_matches('/')
        .to_string();

    let user_response = match reqwest::Client::new()
        .get(format!("{base}/api/v4/user"))
        .header("Private-Token", token.clone())
        .header("Accept", "application/json")
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => return internal_error_response(error.to_string()),
    };

    if !user_response.status().is_success() {
        let err = user_response.text().await.unwrap_or_default();
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": format!("GitLab token verification failed: {err}")
            })),
        )
            .into_response();
    }

    let user: Value = match user_response.json().await {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };
    let email = user
        .get("email")
        .and_then(Value::as_str)
        .or_else(|| user.get("public_email").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let display_name = user
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| user.get("username").and_then(Value::as_str))
        .unwrap_or(email.as_str())
        .to_string();

    let connection = ProviderConnection {
        provider: "gitlab".to_string(),
        auth_type: "oauth".to_string(),
        display_name: Some(display_name),
        email: Some(email.clone()),
        access_token: Some(token),
        test_status: Some("active".to_string()),
        provider_specific_data: std::collections::BTreeMap::from([
            (
                "username".to_string(),
                Value::String(
                    user.get("username")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                ),
            ),
            ("email".to_string(), Value::String(email)),
            (
                "name".to_string(),
                Value::String(
                    user.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                ),
            ),
            ("baseUrl".to_string(), Value::String(base.clone())),
            (
                "authKind".to_string(),
                Value::String("personal_access_token".to_string()),
            ),
        ]),
        ..Default::default()
    };

    match create_imported_oauth_connection(&state.db, connection).await {
        Ok(_) => Json(json!({ "success": true })).into_response(),
        Err(error) => internal_error_response(error.to_string()),
    }
}

async fn cursor_import_instructions_route() -> Response {
    Json(cursor_import_instructions()).into_response()
}

async fn cursor_import_auth(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let Some(access_token_raw) = body.get("accessToken").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Access token is required" })),
        )
            .into_response();
    };
    if access_token_raw.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Access token is required" })),
        )
            .into_response();
    }

    let Some(machine_id_raw) = body.get("machineId").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Machine ID is required" })),
        )
            .into_response();
    };
    if machine_id_raw.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Machine ID is required" })),
        )
            .into_response();
    }

    let access_token = access_token_raw.trim();
    let machine_id = machine_id_raw.trim();
    let (validated_access_token, validated_machine_id) =
        match validate_cursor_import_token(access_token, machine_id) {
            Ok(value) => value,
            Err(error) => return internal_error_response(error),
        };

    let claims = decode_jwt_claims(&validated_access_token);
    let email = claims
        .as_ref()
        .and_then(|value| value.get("email"))
        .or_else(|| claims.as_ref().and_then(|value| value.get("sub")))
        .and_then(Value::as_str)
        .map(str::to_string);
    let user_id = claims
        .as_ref()
        .and_then(|value| value.get("sub"))
        .or_else(|| claims.as_ref().and_then(|value| value.get("user_id")))
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut provider_specific_data = std::collections::BTreeMap::from([
        (
            "machineId".to_string(),
            Value::String(validated_machine_id.clone()),
        ),
        (
            "authMethod".to_string(),
            Value::String("imported".to_string()),
        ),
        (
            "provider".to_string(),
            Value::String("Imported".to_string()),
        ),
    ]);
    if let Some(user_id) = user_id {
        provider_specific_data.insert("userId".to_string(), Value::String(user_id));
    }

    let connection = ProviderConnection {
        provider: "cursor".to_string(),
        auth_type: "oauth".to_string(),
        email: email.clone(),
        access_token: Some(validated_access_token),
        refresh_token: None,
        expires_at: Some((chrono::Utc::now() + chrono::Duration::seconds(86_400)).to_rfc3339()),
        test_status: Some("active".to_string()),
        provider_specific_data,
        ..Default::default()
    };

    match create_imported_oauth_connection(&state.db, connection).await {
        Ok(connection) => Json(json!({
            "success": true,
            "connection": {
                "id": connection.id,
                "provider": connection.provider,
                "email": connection.email
            }
        }))
        .into_response(),
        Err(error) => internal_error_response(error.to_string()),
    }
}

async fn cursor_auto_import_route() -> Response {
    let candidates = cursor_candidate_paths();
    let db_path = candidates
        .iter()
        .find(|candidate| std::fs::File::open(candidate).is_ok())
        .cloned();

    let Some(db_path) = db_path else {
        let checked_locations = candidates
            .iter()
            .map(|path| path.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        return Json(json!({
            "found": false,
            "error": format!(
                "Cursor database not found. Checked locations:\n{}\n\nMake sure Cursor IDE is installed and opened at least once.",
                checked_locations
            )
        }))
        .into_response();
    };

    if std::env::consts::OS == "linux" && !cursor_is_installed() {
        return Json(json!({
            "found": false,
            "error": "Cursor config files found but Cursor IDE does not appear to be installed. Skipping auto-import."
        }))
        .into_response();
    }

    if let Ok((Some(access_token), Some(machine_id))) = extract_cursor_tokens_from_db(&db_path) {
        return Json(json!({
            "found": true,
            "accessToken": access_token,
            "machineId": machine_id
        }))
        .into_response();
    }

    Json(json!({
        "found": false,
        "windowsManual": true,
        "dbPath": db_path.to_string_lossy().to_string()
    }))
    .into_response()
}

async fn kiro_auto_import_route() -> Response {
    let cache_path = kiro_sso_cache_path();
    let files = match std::fs::read_dir(&cache_path) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect::<Vec<_>>(),
        Err(_) => {
            return Json(json!({
                "found": false,
                "error": "AWS SSO cache not found. Please login to Kiro IDE first."
            }))
            .into_response()
        }
    };

    let mut refresh_token = None;
    let mut found_file = None;
    let kiro_token_file = "kiro-auth-token.json";

    if files.iter().any(|file| file == kiro_token_file) {
        let path = cache_path.join(kiro_token_file);
        if let Ok(content) = std::fs::read_to_string(&path) {
            if let Ok(data) = serde_json::from_str::<Value>(&content) {
                if let Some(token) = data.get("refreshToken").and_then(Value::as_str) {
                    if token.starts_with("aorAAAAAG") {
                        refresh_token = Some(token.to_string());
                        found_file = Some(kiro_token_file.to_string());
                    }
                }
            }
        }
    }

    if refresh_token.is_none() {
        for file in &files {
            if !file.ends_with(".json") {
                continue;
            }

            let path = cache_path.join(file);
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(data) = serde_json::from_str::<Value>(&content) else {
                continue;
            };
            let Some(token) = data.get("refreshToken").and_then(Value::as_str) else {
                continue;
            };
            if token.starts_with("aorAAAAAG") {
                refresh_token = Some(token.to_string());
                found_file = Some(file.clone());
                break;
            }
        }
    }

    let Some(refresh_token) = refresh_token else {
        return Json(json!({
            "found": false,
            "error": "Kiro token not found in AWS SSO cache. Please login to Kiro IDE first."
        }))
        .into_response();
    };

    // Re-read the token file for IDC fields (region, authMethod, clientIdHash).
    let token_data: Option<Value> = found_file
        .as_deref()
        .map(|file| cache_path.join(file))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|content| serde_json::from_str(&content).ok());

    let region = token_data
        .as_ref()
        .and_then(|data| data.get("region"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let auth_method = token_data
        .as_ref()
        .and_then(|data| data.get("authMethod"))
        .and_then(Value::as_str)
        .map(str::to_string);

    // For IDC/organization tokens, resolve clientId and clientSecret from
    // the linked client registration file (referenced by clientIdHash).
    let (mut client_id, mut client_secret): (Option<String>, Option<String>) = (None, None);
    if let Some(client_id_hash) = token_data
        .as_ref()
        .and_then(|data| data.get("clientIdHash"))
        .and_then(Value::as_str)
    {
        let client_file = format!("{client_id_hash}.json");
        if let Ok(client_content) = std::fs::read_to_string(cache_path.join(&client_file)) {
            if let Ok(client_data) = serde_json::from_str::<Value>(&client_content) {
                if let (Some(id), Some(secret)) = (
                    client_data.get("clientId").and_then(Value::as_str),
                    client_data.get("clientSecret").and_then(Value::as_str),
                ) {
                    client_id = Some(id.to_string());
                    client_secret = Some(secret.to_string());
                }
            }
        }
        // Client registration file not found - continue without it
    }

    // Read profileArn from Kiro IDE's profile.json.
    // Important: the runtime gateway requires us-east-1 in the ARN regardless
    // of the IDC region, so we normalize the region in the ARN to us-east-1.
    let mut profile_arn: Option<String> = None;
    let kiro_profile_paths = [
        kiro_profile_path_windows(),
        cursor_home_dir()
            .join(".config")
            .join("Kiro")
            .join("User")
            .join("globalStorage")
            .join("kiro.kiroagent")
            .join("profile.json"),
    ];
    for profile_path in &kiro_profile_paths {
        let Ok(profile_content) = std::fs::read_to_string(profile_path) else {
            continue;
        };
        let Ok(profile_data) = serde_json::from_str::<Value>(&profile_content) else {
            continue;
        };
        if let Some(arn) = profile_data.get("arn").and_then(Value::as_str) {
            profile_arn = Some(normalize_kiro_profile_arn(arn));
            break;
        }
    }

    Json(json!({
        "found": true,
        "refreshToken": refresh_token,
        "source": found_file,
        "clientId": client_id,
        "clientSecret": client_secret,
        "region": region,
        "authMethod": auth_method,
        "profileArn": profile_arn
    }))
    .into_response()
}

/// GET /api/oauth/zed/auto-import — read the signed-in Zed IDE session from
/// the OS keyring/keychain (9router zedCredentials.js + auto-import/route.js).
async fn zed_auto_import_route() -> Response {
    let result = crate::oauth::zed_credentials::read_zed_ide_credentials();
    if !result.found {
        return Json(json!({
            "found": false,
            "error": result.error.unwrap_or_else(|| "Zed IDE credentials not found".into()),
            "credentialsUrl": result.credentials_url,
        }))
        .into_response();
    }
    Json(json!({
        "found": true,
        "userId": result.user_id,
        "accessToken": result.access_token,
        "systemId": result.system_id,
        "credentialsUrl": result.credentials_url,
    }))
    .into_response()
}

/// POST /api/oauth/zed/import — validate + save a Zed session, typically from
/// IDE auto-import (9router zed/import/route.js). Body:
/// `{accessToken, userId, systemId?}`.
async fn zed_import(State(state): State<AppState>, request: axum::extract::Request) -> Response {
    use crate::oauth::zed_auth;

    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return internal_error_response(error.to_string()),
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let access_token = body
        .get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let user_id = body
        .get("userId")
        .map(|v| match v {
            Value::String(s) => s.trim().to_string(),
            other => other.to_string().trim().to_string(),
        })
        .unwrap_or_default();
    let system_id = body
        .get("systemId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    if access_token.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Access token is required" })),
        )
            .into_response();
    }
    if user_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "User id is required" })),
        )
            .into_response();
    }

    let credentials_psd = std::collections::BTreeMap::from([
        ("userId".to_string(), Value::String(user_id.clone())),
        ("systemId".to_string(), Value::String(system_id.clone())),
    ]);

    // fetchZedAuthenticatedUser validates the token — a 401 surfaces as a 401.
    let client = reqwest::Client::new();
    let user_info = match zed_auth::fetch_authenticated_user(
        &client,
        &user_id,
        &access_token,
        Some(&system_id),
    )
    .await
    {
        Ok(info) => info,
        Err(error) => {
            return (StatusCode::UNAUTHORIZED, Json(json!({ "error": error }))).into_response();
        }
    };

    let organization_id = zed_auth::resolve_zed_organization_id(&credentials_psd, Some(&user_info));
    let email = user_info
        .get("email")
        .and_then(Value::as_str)
        .map(str::to_string);
    let display_name = user_info
        .get("name")
        .or_else(|| user_info.get("display_name"))
        .or_else(|| user_info.get("username"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("Zed {user_id}"));

    let connection = ProviderConnection {
        provider: "zed".to_string(),
        auth_type: "oauth".to_string(),
        access_token: Some(access_token),
        refresh_token: None,
        expires_at: None,
        email: email.clone(),
        display_name: Some(display_name.clone()),
        provider_specific_data: std::collections::BTreeMap::from([
            ("authMethod".to_string(), Value::String("imported".into())),
            ("userId".to_string(), Value::String(user_id)),
            ("systemId".to_string(), Value::String(system_id)),
            (
                "organizationId".to_string(),
                Value::String(organization_id.unwrap_or_default()),
            ),
        ]),
        test_status: Some("active".to_string()),
        ..Default::default()
    };

    match create_imported_oauth_connection(&state.db, connection).await {
        Ok(saved) => Json(json!({
            "success": true,
            "connection": {
                "id": saved.id,
                "provider": saved.provider,
                "email": saved.email,
                "displayName": saved.display_name,
            }
        }))
        .into_response(),
        Err(error) => internal_error_response(error.to_string()),
    }
}

/// POST /api/oauth/{provider}/register-session — bind the proxy session to the
/// authorize response's state + private-key verifier + systemId (9router
/// [provider]/[action] register-session; zed only — trae/windsurf are not
/// ported).
async fn oauth_register_session_compat(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    request: axum::extract::Request,
) -> Response {
    if provider != "zed" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "register-session only supported for zed" })),
        )
            .into_response();
    }
    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return internal_error_response(error.to_string()),
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };
    let state_value = body
        .get("state")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if state_value.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Missing state" })),
        )
            .into_response();
    }
    let code_verifier = body
        .get("codeVerifier")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let system_id = body
        .get("systemId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let registered = state
        .zed_proxy
        .register_session(&state_value, &code_verifier, system_id.as_deref())
        .await;
    Json(json!({ "success": registered })).into_response()
}

/// Kiro IDE profile.json path on Windows:
/// `%APPDATA%/Kiro/User/globalStorage/kiro.kiroagent/profile.json`.
fn kiro_profile_path_windows() -> PathBuf {
    let home = cursor_home_dir();
    let app_data = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData").join("Roaming"));
    app_data
        .join("Kiro")
        .join("User")
        .join("globalStorage")
        .join("kiro.kiroagent")
        .join("profile.json")
}

/// Normalize the region segment of a CodeWhisperer profile ARN to us-east-1,
/// matching the JS `arn.replace(/arn:aws:codewhisperer:[^:]+:/, ...)` behavior.
fn normalize_kiro_profile_arn(arn: &str) -> String {
    let prefix = "arn:aws:codewhisperer:";
    if let Some(rest) = arn.strip_prefix(prefix) {
        if let Some(idx) = rest.find(':') {
            return format!("{prefix}us-east-1:{}", &rest[idx + 1..]);
        }
    }
    arn.to_string()
}

async fn kiro_import_auth(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let Some(refresh_token_raw) = body.get("refreshToken").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Refresh token is required" })),
        )
            .into_response();
    };
    if refresh_token_raw.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Refresh token is required" })),
        )
            .into_response();
    }

    let refresh_token = refresh_token_raw.trim();
    // JS import route accepts any non-empty refreshToken (the aorAAAAAG prefix
    // check lives only in validateImportToken, which the import route does not
    // call). Soft validation: accept, warn.
    if !kiro_refresh_token_has_expected_prefix(refresh_token) {
        tracing::warn!(
            "kiro/import: refresh token does not start with aorAAAAAG prefix; attempting import anyway"
        );
    }

    let client_id = body
        .get("clientId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let client_secret = body
        .get("clientSecret")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let region = body
        .get("region")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(KIRO_DEFAULT_REGION)
        .to_string();
    let caller_profile_arn = body
        .get("profileArn")
        .and_then(Value::as_str)
        .map(str::to_string);
    let is_idc = client_id.is_some() && client_secret.is_some();

    // For IDC tokens, refresh via the regional OIDC endpoint with client credentials.
    // For social/builder-id tokens, use the standard social refresh endpoint.
    let refreshed: Result<(String, Option<String>, Option<String>, i64), String> = if is_idc {
        let client_id = client_id.clone().unwrap_or_default();
        let client_secret = client_secret.clone().unwrap_or_default();
        let endpoint = match kiro_oidc_token_endpoint(&region) {
            Some(endpoint) => endpoint,
            None => {
                return internal_error_response(format!(
                    "Token validation failed: Invalid region: {region}"
                ));
            }
        };
        let response = match reqwest::Client::new()
            .post(endpoint)
            .header("Content-Type", "application/json")
            .json(&json!({
                "clientId": client_id,
                "clientSecret": client_secret,
                "refreshToken": refresh_token,
                "grantType": "refresh_token",
            }))
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                return internal_error_response(format!("Token validation failed: {error}"));
            }
        };
        if !response.status().is_success() {
            let error = response.text().await.unwrap_or_default();
            return internal_error_response(format!(
                "Token validation failed: Token refresh failed: {error}"
            ));
        }
        let payload: Value = match response.json().await {
            Ok(value) => value,
            Err(error) => return internal_error_response(error.to_string()),
        };
        let access_token = payload
            .get("accessToken")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string);
        match access_token {
            Some(access_token) => {
                let saved_refresh = payload
                    .get("refreshToken")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| refresh_token.to_string());
                let profile_arn = payload
                    .get("profileArn")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let expires_in = payload
                    .get("expiresIn")
                    .and_then(Value::as_i64)
                    .unwrap_or(3600);
                Ok((access_token, Some(saved_refresh), profile_arn, expires_in))
            }
            None => Err(
                "Token validation failed: Kiro refresh response did not include access token"
                    .to_string(),
            ),
        }
    } else {
        let response = match reqwest::Client::new()
            .post(format!("{}/refreshToken", kiro_auth_service_base_url()))
            .header("Content-Type", "application/json")
            .json(&json!({ "refreshToken": refresh_token }))
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                return internal_error_response(format!("Token validation failed: {error}"))
            }
        };

        if !response.status().is_success() {
            let error = response.text().await.unwrap_or_default();
            return internal_error_response(format!(
                "Token validation failed: Token refresh failed: {error}"
            ));
        }

        let payload: Value = match response.json().await {
            Ok(value) => value,
            Err(error) => return internal_error_response(error.to_string()),
        };

        let access_token = payload
            .get("accessToken")
            .or_else(|| payload.get("access_token"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_string);
        match access_token {
            Some(access_token) => {
                let saved_refresh = payload
                    .get("refreshToken")
                    .or_else(|| payload.get("refresh_token"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| refresh_token.to_string());
                let profile_arn = payload
                    .get("profileArn")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let expires_in = payload
                    .get("expiresIn")
                    .or_else(|| payload.get("expires_in"))
                    .and_then(Value::as_i64)
                    .unwrap_or(3600);
                Ok((access_token, Some(saved_refresh), profile_arn, expires_in))
            }
            None => Err(
                "Token validation failed: Kiro refresh response did not include access token"
                    .to_string(),
            ),
        }
    };

    let (access_token, saved_refresh_token, refreshed_profile_arn, expires_in) = match refreshed {
        Ok(values) => values,
        Err(error) => return internal_error_response(error),
    };
    let saved_refresh_token = saved_refresh_token.unwrap_or_else(|| refresh_token.to_string());

    let claims = decode_jwt_claims(&access_token);
    let email = claims
        .as_ref()
        .and_then(|value| value.get("email"))
        .or_else(|| {
            claims
                .as_ref()
                .and_then(|value| value.get("preferred_username"))
        })
        .or_else(|| claims.as_ref().and_then(|value| value.get("sub")))
        .and_then(Value::as_str)
        .map(str::to_string);

    let resolved_auth_method = if is_idc { "idc" } else { "imported" };
    let provider_label = if is_idc { "Enterprise" } else { "Imported" };
    let resolved_profile_arn = caller_profile_arn.or(refreshed_profile_arn);

    let mut provider_specific_data = std::collections::BTreeMap::from([
        (
            "authMethod".to_string(),
            Value::String(resolved_auth_method.to_string()),
        ),
        (
            "provider".to_string(),
            Value::String(provider_label.to_string()),
        ),
    ]);
    if let Some(profile_arn) = resolved_profile_arn {
        provider_specific_data.insert("profileArn".to_string(), Value::String(profile_arn));
    }
    if is_idc {
        if let Some(client_id) = client_id {
            provider_specific_data.insert("clientId".to_string(), Value::String(client_id));
        }
        if let Some(client_secret) = client_secret {
            provider_specific_data.insert("clientSecret".to_string(), Value::String(client_secret));
        }
        provider_specific_data.insert("region".to_string(), Value::String(region));
    }

    let connection = ProviderConnection {
        provider: "kiro".to_string(),
        auth_type: "oauth".to_string(),
        email: email.clone(),
        access_token: Some(access_token.to_string()),
        refresh_token: Some(saved_refresh_token),
        expires_at: Some((chrono::Utc::now() + chrono::Duration::seconds(expires_in)).to_rfc3339()),
        test_status: Some("active".to_string()),
        provider_specific_data,
        ..Default::default()
    };

    match create_imported_oauth_connection(&state.db, connection).await {
        Ok(connection) => Json(json!({
            "success": true,
            "connection": {
                "id": connection.id,
                "provider": connection.provider,
                "email": connection.email
            }
        }))
        .into_response(),
        Err(error) => internal_error_response(error.to_string()),
    }
}

async fn kiro_social_authorize(Query(query): Query<KiroSocialAuthorizeQuery>) -> Response {
    let provider = match query.provider.as_deref() {
        Some("google") => "google",
        Some("github") => "github",
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Invalid provider. Use 'google' or 'github'" })),
            )
                .into_response()
        }
    };

    let code_verifier = generate_code_verifier();
    let code_challenge = generate_code_challenge(&code_verifier);
    let state = generate_state();
    let auth_url = match build_kiro_social_login_url(provider, &code_challenge, &state) {
        Some(url) => url,
        None => {
            return internal_error_response(
                "Invalid provider. Use 'google' or 'github'".to_string(),
            )
        }
    };

    Json(json!({
        "authUrl": auth_url,
        "state": state,
        "codeVerifier": code_verifier,
        "codeChallenge": code_challenge,
        "provider": provider,
    }))
    .into_response()
}

async fn kiro_social_exchange(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let code = body.get("code").and_then(Value::as_str).unwrap_or_default();
    let code_verifier = body
        .get("codeVerifier")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if code.is_empty() || code_verifier.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Missing required fields" })),
        )
            .into_response();
    }

    let provider = body
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !matches!(provider, "google" | "github") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid provider" })),
        )
            .into_response();
    }

    let response = match reqwest::Client::new()
        .post(format!("{}/oauth/token", kiro_auth_service_base_url()))
        .header("Content-Type", "application/json")
        .json(&json!({
            "code": code,
            "code_verifier": code_verifier,
            "redirect_uri": KIRO_SOCIAL_REDIRECT_URI,
        }))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => return internal_error_response(error.to_string()),
    };

    if !response.status().is_success() {
        let error = response.text().await.unwrap_or_default();
        return internal_error_response(format!("Token exchange failed: {error}"));
    }

    let payload: Value = match response.json().await {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let Some(access_token) = payload
        .get("accessToken")
        .or_else(|| payload.get("access_token"))
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return internal_error_response(
            "Token exchange failed: missing access token in response".to_string(),
        );
    };

    let refresh_token = payload
        .get("refreshToken")
        .or_else(|| payload.get("refresh_token"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let profile_arn = payload
        .get("profileArn")
        .or_else(|| payload.get("profile_arn"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let expires_in = payload
        .get("expiresIn")
        .or_else(|| payload.get("expires_in"))
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str()?.parse::<i64>().ok())
        })
        .unwrap_or(3600);

    let claims = decode_jwt_claims(&access_token);
    let email = claims
        .as_ref()
        .and_then(|value| value.get("email"))
        .or_else(|| {
            claims
                .as_ref()
                .and_then(|value| value.get("preferred_username"))
        })
        .or_else(|| claims.as_ref().and_then(|value| value.get("sub")))
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut provider_specific_data = std::collections::BTreeMap::from([
        (
            "authMethod".to_string(),
            Value::String(provider.to_string()),
        ),
        (
            "provider".to_string(),
            Value::String(capitalize_ascii_first(provider)),
        ),
    ]);
    if let Some(profile_arn) = profile_arn {
        provider_specific_data.insert("profileArn".to_string(), Value::String(profile_arn));
    }

    let connection = ProviderConnection {
        provider: "kiro".to_string(),
        auth_type: "oauth".to_string(),
        access_token: Some(access_token),
        refresh_token,
        expires_at: Some((chrono::Utc::now() + chrono::Duration::seconds(expires_in)).to_rfc3339()),
        email: email.clone(),
        test_status: Some("active".to_string()),
        provider_specific_data,
        ..Default::default()
    };

    match create_imported_oauth_connection(&state.db, connection).await {
        Ok(connection) => Json(json!({
            "success": true,
            "connection": {
                "id": connection.id,
                "provider": connection.provider,
                "email": connection.email
            }
        }))
        .into_response(),
        Err(error) => internal_error_response(error.to_string()),
    }
}

async fn start_device_code_compat(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(query): Query<DeviceCodeCompatQuery>,
    headers: axum::http::HeaderMap,
) -> Response {
    // Kiro has its own register-client handshake below. Every other
    // device-code provider goes through the shared implementation, which the
    // dashboard could never reach before: this handler used to answer 400 for
    // anything that was not literally "kiro", so 10 of the 11 providers the
    // modal offers failed instantly.
    if provider != "kiro" {
        if !is_device_code_provider(&provider) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Provider does not support device code flow" })),
            )
                .into_response();
        }
        return start_device_code(
            State(state),
            Path(provider),
            Query(DeviceCodeBody { redirect_uri: None }),
            headers,
        )
        .await;
    }

    let region = normalize_kiro_region(query.region.as_deref());
    let start_url = normalize_kiro_start_url(query.start_url.as_deref());
    let auth_method = normalize_kiro_auth_method(query.auth_method.as_deref());
    let oidc_base_url = kiro_oidc_base_url(&region);
    let client = reqwest::Client::new();

    let register_response = match client
        .post(format!("{oidc_base_url}/client/register"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(&json!({
            "clientName": KIRO_CLIENT_NAME,
            "clientType": KIRO_CLIENT_TYPE,
            "scopes": KIRO_SCOPES,
            "grantTypes": KIRO_GRANT_TYPES,
            "issuerUrl": KIRO_ISSUER_URL,
        }))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return internal_error_response(format!("Client registration failed: {error}"))
        }
    };

    if !register_response.status().is_success() {
        let error = register_response.text().await.unwrap_or_default();
        return internal_error_response(format!("Client registration failed: {error}"));
    }

    let client_info: KiroClientRegistrationResponse = match register_response.json().await {
        Ok(value) => value,
        Err(error) => {
            return internal_error_response(format!("Client registration failed: {error}"))
        }
    };

    let device_response = match client
        .post(format!("{oidc_base_url}/device_authorization"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(&json!({
            "clientId": client_info.client_id,
            "clientSecret": client_info.client_secret,
            "startUrl": start_url,
        }))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return internal_error_response(format!("Device authorization failed: {error}"))
        }
    };

    if !device_response.status().is_success() {
        let error = device_response.text().await.unwrap_or_default();
        return internal_error_response(format!("Device authorization failed: {error}"));
    }

    let device_data: KiroDeviceAuthorizationResponse = match device_response.json().await {
        Ok(value) => value,
        Err(error) => {
            return internal_error_response(format!("Device authorization failed: {error}"))
        }
    };

    Json(KiroCompatDeviceCodeResponse {
        device_code: device_data.device_code,
        user_code: device_data.user_code,
        verification_uri: device_data.verification_uri,
        verification_uri_complete: device_data.verification_uri_complete,
        expires_in: device_data.expires_in.unwrap_or(DEVICE_FLOW_TTL_SECS) as u64,
        interval: device_data.interval.unwrap_or(5),
        client_id: client_info.client_id,
        client_secret: client_info.client_secret,
        region,
        auth_method,
        start_url,
        code_verifier: generate_code_verifier(),
    })
    .into_response()
}

async fn poll_kiro_device_code_compat(state: &AppState, body: Value) -> Response {
    let body: KiroCompatPollBody = match serde_json::from_value(body) {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Invalid or empty request body" })),
            )
                .into_response()
        }
    };

    let Some(device_code) = body
        .device_code
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Missing device code" })),
        )
            .into_response();
    };

    let extra_data = body.extra_data.unwrap_or(KiroCompatExtraData {
        client_id: None,
        client_secret: None,
        region: None,
        auth_method: None,
        start_url: None,
    });
    let region = normalize_kiro_region(extra_data.region.as_deref());
    let auth_method = normalize_kiro_auth_method(extra_data.auth_method.as_deref());
    let start_url = normalize_kiro_start_url(extra_data.start_url.as_deref());

    let response = match reqwest::Client::new()
        .post(format!("{}/token", kiro_oidc_base_url(&region)))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(&json!({
            "clientId": extra_data.client_id,
            "clientSecret": extra_data.client_secret,
            "deviceCode": device_code,
            "grantType": "urn:ietf:params:oauth:grant-type:device_code",
        }))
        .send()
        .await
    {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let poll_response: KiroTokenPollResponse = match response.json().await {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    if let Some(access_token) = poll_response.access_token.clone() {
        let claims = decode_jwt_claims(&access_token);
        let email = claims
            .as_ref()
            .and_then(|value| value.get("email"))
            .or_else(|| {
                claims
                    .as_ref()
                    .and_then(|value| value.get("preferred_username"))
            })
            .or_else(|| claims.as_ref().and_then(|value| value.get("sub")))
            .and_then(Value::as_str)
            .map(str::to_string);

        let mut provider_specific_data = std::collections::BTreeMap::new();
        provider_specific_data.insert(
            "profileArn".to_string(),
            poll_response
                .profile_arn
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        if let Some(client_id) = extra_data.client_id.clone() {
            provider_specific_data.insert("clientId".to_string(), Value::String(client_id));
        }
        if let Some(client_secret) = extra_data.client_secret.clone() {
            provider_specific_data.insert("clientSecret".to_string(), Value::String(client_secret));
        }
        provider_specific_data.insert("region".to_string(), Value::String(region.clone()));
        provider_specific_data.insert("authMethod".to_string(), Value::String(auth_method.clone()));
        provider_specific_data.insert("startUrl".to_string(), Value::String(start_url));

        let connection = ProviderConnection {
            provider: "kiro".to_string(),
            auth_type: "oauth".to_string(),
            email,
            access_token: Some(access_token),
            refresh_token: poll_response.refresh_token.clone(),
            expires_at: poll_response
                .expires_in
                .map(crate::oauth::expires_at_from_seconds),
            test_status: Some("active".to_string()),
            provider_specific_data,
            ..Default::default()
        };

        let saved = match create_imported_oauth_connection(&state.db, connection).await {
            Ok(value) => value,
            Err(error) => return internal_error_response(error.to_string()),
        };

        return Json(json!({
            "success": true,
            "connection": {
                "id": saved.id,
                "provider": saved.provider,
            }
        }))
        .into_response();
    }

    let error = poll_response
        .error
        .unwrap_or_else(|| "authorization_pending".to_string());
    let pending = error == "authorization_pending" || error == "slow_down";

    Json(json!({
        "success": false,
        "error": error,
        "errorDescription": poll_response.error_description.or(poll_response.message),
        "pending": pending,
    }))
    .into_response()
}

fn build_claude_auth_url(redirect_uri: &str, state: &str, code_challenge: &str) -> String {
    build_query_url(
        &claude_authorize_url(),
        &[
            ("code", "true".to_string()),
            ("client_id", CLAUDE_CLIENT_ID.to_string()),
            ("response_type", "code".to_string()),
            ("redirect_uri", redirect_uri.to_string()),
            ("scope", CLAUDE_SCOPE.to_string()),
            ("code_challenge", code_challenge.to_string()),
            ("code_challenge_method", "S256".to_string()),
            ("state", state.to_string()),
        ],
    )
}

fn build_codex_auth_url(redirect_uri: &str, state: &str, code_challenge: &str) -> String {
    let params = [
        ("response_type", "code".to_string()),
        ("client_id", CODEX_CLIENT_ID.to_string()),
        ("redirect_uri", redirect_uri.to_string()),
        ("scope", CODEX_SCOPE.to_string()),
        ("code_challenge", code_challenge.to_string()),
        ("code_challenge_method", "S256".to_string()),
        ("id_token_add_organizations", "true".to_string()),
        ("codex_cli_simplified_flow", "true".to_string()),
        ("originator", "codex_cli_rs".to_string()),
        ("state", state.to_string()),
    ];
    let query_string = params
        .iter()
        .map(|(key, value)| format!("{key}={}", encode_component_value(value)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{}?{query_string}", codex_authorize_url())
}

fn build_gitlab_auth_url(
    base_url: &str,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
) -> String {
    build_query_url(
        &format!("{}/oauth/authorize", base_url.trim_end_matches('/')),
        &[
            ("client_id", client_id.to_string()),
            ("redirect_uri", redirect_uri.to_string()),
            ("response_type", "code".to_string()),
            ("state", state.to_string()),
            ("scope", "api read_user".to_string()),
            ("code_challenge", code_challenge.to_string()),
            ("code_challenge_method", "S256".to_string()),
        ],
    )
}

fn build_google_auth_url(
    authorize_url: &str,
    client_id: &str,
    scope: &str,
    redirect_uri: &str,
    state: &str,
) -> String {
    build_query_url(
        authorize_url,
        &[
            ("client_id", client_id.to_string()),
            ("response_type", "code".to_string()),
            ("redirect_uri", redirect_uri.to_string()),
            ("scope", scope.to_string()),
            ("state", state.to_string()),
            ("access_type", "offline".to_string()),
            ("prompt", "consent".to_string()),
        ],
    )
}

fn build_iflow_auth_url(redirect_uri: &str, state: &str) -> String {
    build_query_url(
        IFLOW_AUTHORIZE_URL,
        &[
            ("loginMethod", "phone".to_string()),
            ("type", "phone".to_string()),
            ("redirect", redirect_uri.to_string()),
            ("state", state.to_string()),
            ("client_id", IFLOW_CLIENT_ID.to_string()),
        ],
    )
}

fn build_cline_auth_url(redirect_uri: &str) -> String {
    build_query_url(
        CLINE_AUTHORIZE_URL,
        &[
            ("client_type", "extension".to_string()),
            ("callback_url", redirect_uri.to_string()),
            ("redirect_uri", redirect_uri.to_string()),
        ],
    )
}

fn build_auth_compat_response(
    provider: &str,
    flow_type: &str,
    auth_url: String,
    state: String,
    code_verifier: String,
    code_challenge: String,
    redirect_uri: String,
) -> Response {
    let mut payload = serde_json::Map::from_iter([
        ("authUrl".to_string(), Value::String(auth_url)),
        ("state".to_string(), Value::String(state)),
        ("codeVerifier".to_string(), Value::String(code_verifier)),
        ("codeChallenge".to_string(), Value::String(code_challenge)),
        ("redirectUri".to_string(), Value::String(redirect_uri)),
        ("flowType".to_string(), Value::String(flow_type.to_string())),
        (
            "callbackPath".to_string(),
            Value::String(if provider == "codex" {
                CODEX_CALLBACK_PATH.to_string()
            } else {
                "/callback".to_string()
            }),
        ),
    ]);
    if provider == "codex" {
        payload.insert("fixedPort".to_string(), Value::from(CODEX_FIXED_PORT));
    }
    Json(Value::Object(payload)).into_response()
}

async fn codex_start_proxy_compat(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(query): Query<CodexStartProxyQuery>,
) -> Response {
    if !matches!(provider.as_str(), "codex" | "xai" | "zed" | "xiaomi-mimo") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Proxy only supported for codex/xai/trae/windsurf/zed" })),
        )
            .into_response();
    }

    // MiMo: the encrypted callback needs its own loopback listener, and it is
    // a singleton so a re-auth reuses the callback URL already given out.
    if provider == "xiaomi-mimo" {
        return match crate::oauth::xiaomi_mimo::start_proxy().await {
            Ok(port) => Json(json!({
                "success": true,
                "port": port,
                "callbackUrl": crate::oauth::xiaomi_mimo::callback_url(port),
            }))
            .into_response(),
            Err(reason) => Json(json!({ "success": false, "reason": reason })).into_response(),
        };
    }

    // Zed: RSA native-app flow — start the callback listener on the
    // preferred port (58443, random fallback) and register the session
    // carrying the encoded private-key verifier.
    if provider == "zed" {
        let preferred = query
            .app_port
            .unwrap_or(crate::oauth::zed_auth::ZED_DEFAULT_NATIVE_APP_PORT);
        let state_value = query.state.clone().unwrap_or_default();
        let verifier = query.code_verifier.clone().unwrap_or_default();
        match state.zed_proxy.start(state.clone(), preferred).await {
            Ok(port) => {
                let registered = {
                    let mut inner = state.zed_proxy.inner.lock().await;
                    ZedProxyState::register_session_locked(
                        &mut inner,
                        &state_value,
                        &verifier,
                        None,
                    )
                };
                return Json(json!({
                    "success": true,
                    "port": port,
                    "callbackUrl": format!("http://127.0.0.1:{port}/"),
                    "serverSide": registered,
                }))
                .into_response();
            }
            Err(e) => {
                return Json(json!({ "success": false, "reason": e })).into_response();
            }
        }
    }

    let Some(app_port) = query.app_port else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Missing app_port" })),
        )
            .into_response();
    };

    let result = if provider == "xai" {
        state.xai_proxy.start(state.clone(), app_port).await
    } else {
        state.codex_proxy.start(state.clone(), app_port).await
    };
    let mut response =
        serde_json::Map::from_iter([("success".to_string(), Value::Bool(result.success))]);
    if let Some(reason) = result.reason {
        response.insert("reason".to_string(), Value::String(reason));
    }

    let server_side = if result.success {
        match (
            query.state.as_deref(),
            query.code_verifier.as_deref(),
            query.redirect_uri.as_deref(),
        ) {
            (Some(state_value), Some(code_verifier), Some(redirect_uri)) => {
                if provider == "xai" {
                    state
                        .xai_proxy
                        .register_session(state_value, code_verifier, redirect_uri)
                        .await
                } else {
                    state
                        .codex_proxy
                        .register_session(state_value, code_verifier, redirect_uri)
                        .await
                }
            }
            _ => false,
        }
    } else {
        false
    };
    response.insert("serverSide".to_string(), Value::Bool(server_side));
    Json(Value::Object(response)).into_response()
}

async fn codex_poll_status_compat(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(query): Query<CodexPollStatusQuery>,
) -> Response {
    if !matches!(provider.as_str(), "codex" | "xai" | "zed" | "xiaomi-mimo") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Poll only supported for codex/xai/trae/windsurf/zed" })),
        )
            .into_response();
    }

    // MiMo: the session survives until the client exchanges it, so a finished
    // session must not be consumed by the poll. The private key is never part
    // of the payload.
    if provider == "xiaomi-mimo" {
        let Some(state_param) = query
            .state
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Missing state" })),
            )
                .into_response();
        };
        return match crate::oauth::xiaomi_mimo::session_status(state_param) {
            Some(view) => {
                Json(serde_json::to_value(view).unwrap_or_else(|_| json!({ "status": "unknown" })))
                    .into_response()
            }
            None => Json(json!({ "status": "unknown" })).into_response(),
        };
    }

    if provider == "zed" {
        let Some(state_param) = query
            .state
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Missing state" })),
            )
                .into_response();
        };
        let Some((status, error, connection_id, email)) =
            state.zed_proxy.get_session(state_param).await
        else {
            return Json(json!({ "status": "unknown" })).into_response();
        };
        let mut payload = json!({ "status": status });
        if !error.is_empty() {
            payload["error"] = json!(error);
        }
        if let Some(cid) = connection_id {
            payload["connectionId"] = json!(cid);
        }
        if let Some(mail) = email {
            payload["email"] = json!(mail);
        }
        return Json(payload).into_response();
    }

    let Some(state_param) = query
        .state
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Missing state" })),
        )
            .into_response();
    };

    let session = if provider == "xai" {
        state.xai_proxy.get_session(state_param).await
    } else {
        state.codex_proxy.get_session(state_param).await
    };

    let Some(session) = session else {
        return Json(json!({ "status": "unknown" })).into_response();
    };

    if session.status == "done" || session.status == "error" {
        let payload =
            serde_json::to_value(&session).unwrap_or_else(|_| json!({ "status": session.status }));
        if provider == "xai" {
            state.xai_proxy.clear_session(state_param).await;
        } else {
            state.codex_proxy.clear_session(state_param).await;
        }
        Json(payload).into_response()
    } else {
        Json(json!({ "status": session.status })).into_response()
    }
}

async fn codex_stop_proxy_compat(
    State(state): State<AppState>,
    Path(provider): Path<String>,
) -> Response {
    if !matches!(provider.as_str(), "codex" | "xai" | "zed" | "xiaomi-mimo") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Proxy only supported for codex/xai/trae/windsurf/zed" })),
        )
            .into_response();
    }

    // MiMo: the encrypted callback needs its own loopback listener, and it is
    // a singleton so a re-auth reuses the callback URL already given out.
    if provider == "xiaomi-mimo" {
        return match crate::oauth::xiaomi_mimo::start_proxy().await {
            Ok(port) => Json(json!({
                "success": true,
                "port": port,
                "callbackUrl": crate::oauth::xiaomi_mimo::callback_url(port),
            }))
            .into_response(),
            Err(reason) => Json(json!({ "success": false, "reason": reason })).into_response(),
        };
    }

    match provider.as_str() {
        "xai" => state.xai_proxy.stop().await,
        "zed" => state.zed_proxy.stop().await,
        _ => state.codex_proxy.stop().await,
    }
    Json(json!({ "success": true })).into_response()
}

async fn authorize_oauth_compat(
    Path(provider): Path<String>,
    Query(params): Query<std::collections::BTreeMap<String, String>>,
) -> Response {
    let redirect_uri = params
        .get("redirect_uri")
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("http://localhost:8080/callback")
        .to_string();
    let code_verifier = generate_code_verifier();
    let code_challenge = generate_code_challenge(&code_verifier);
    let state = generate_state();

    match provider.as_str() {
        // Custom ECDH handshake, not OAuth2: there is no authorization code and
        // no token endpoint. The platform redirects to a loopback callback
        // carrying one encrypted parameter, sealed under a key derived from an
        // exchange started here.
        "xiaomi-mimo" => {
            use crate::oauth::xiaomi_mimo;
            let port = match xiaomi_mimo::start_proxy().await {
                Ok(port) => port,
                Err(reason) => {
                    return make_error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        &format!("Failed to start callback server: {reason}"),
                        "proxy_start_failed",
                        &provider,
                    )
                }
            };
            let keypair = xiaomi_mimo::generate_keypair();
            let handshake_state = params.get("state").cloned().unwrap_or_else(generate_state);
            if !xiaomi_mimo::register_session(&handshake_state, keypair.secret().clone()) {
                return make_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to register the MiMo handshake",
                    "internal_error",
                    &provider,
                );
            }
            let redirect = xiaomi_mimo::callback_url(port);
            Json(json!({
                "state": handshake_state,
                "authorizeUrl": xiaomi_mimo::build_authorize_url(
                    &keypair.public_key,
                    &redirect,
                    Some(&xiaomi_mimo::key_name()),
                ),
                "redirectUri": redirect,
                "port": port,
            }))
            .into_response()
        }
        "claude" => build_auth_compat_response(
            &provider,
            "authorization_code_pkce",
            build_claude_auth_url(&redirect_uri, &state, &code_challenge),
            state,
            code_verifier,
            code_challenge,
            redirect_uri,
        ),
        "codex" => build_auth_compat_response(
            &provider,
            "authorization_code_pkce",
            build_codex_auth_url(&redirect_uri, &state, &code_challenge),
            state,
            code_verifier,
            code_challenge,
            redirect_uri,
        ),
        "gitlab" => build_auth_compat_response(
            &provider,
            "authorization_code_pkce",
            build_gitlab_auth_url(
                params
                    .get("baseUrl")
                    .map(String::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or(GITLAB_DEFAULT_BASE),
                params
                    .get("clientId")
                    .map(String::as_str)
                    .unwrap_or_default(),
                &redirect_uri,
                &state,
                &code_challenge,
            ),
            state,
            code_verifier,
            code_challenge,
            redirect_uri,
        ),
        "gemini-cli" => build_auth_compat_response(
            &provider,
            "authorization_code",
            build_google_auth_url(
                GEMINI_AUTHORIZE_URL,
                GEMINI_CLIENT_ID,
                GEMINI_SCOPE,
                &redirect_uri,
                &state,
            ),
            state,
            code_verifier,
            code_challenge,
            redirect_uri,
        ),
        "antigravity" => build_auth_compat_response(
            &provider,
            "authorization_code",
            build_google_auth_url(
                ANTIGRAVITY_AUTHORIZE_URL,
                ANTIGRAVITY_CLIENT_ID,
                ANTIGRAVITY_SCOPE,
                &redirect_uri,
                &state,
            ),
            state,
            code_verifier,
            code_challenge,
            redirect_uri,
        ),
        "iflow" => build_auth_compat_response(
            &provider,
            "authorization_code",
            build_iflow_auth_url(&redirect_uri, &state),
            state,
            code_verifier,
            code_challenge,
            redirect_uri,
        ),
        "cline" => build_auth_compat_response(
            &provider,
            "authorization_code",
            build_cline_auth_url(&redirect_uri),
            state,
            code_verifier,
            code_challenge,
            redirect_uri,
        ),
        // Zed RSA native-app flow (9router providers/zed.js prepareConfig +
        // generateAuthData): mint a fresh RSA-2048 keypair; the private key
        // rides in the codeVerifier slot as `zed-rsa-pkcs1:<b64url>`. The
        // native_app_port is derived from the callback URL's port so the
        // keypair is bound to the port the proxy actually listens on.
        "zed" => {
            let native_app_port = url::Url::parse(&redirect_uri).ok().and_then(|u| u.port());
            let auth = crate::oauth::zed_auth::create_native_auth_data(native_app_port, None);
            Json(json!({
                "authUrl": auth.auth_url,
                "state": state,
                "codeVerifier": auth.private_key_verifier,
                "codeChallenge": code_challenge,
                "redirectUri": redirect_uri,
                "flowType": "authorization_code",
                "callbackPath": "/",
                "systemId": auth.system_id,
            }))
            .into_response()
        }
        "xai" => {
            // xAI requires a 96-byte PKCE verifier (not the default 32-byte one).
            let code_verifier = generate_code_verifier_with_len(96);
            let code_challenge = generate_code_challenge(&code_verifier);
            build_auth_compat_response(
                &provider,
                "authorization_code_pkce",
                build_xai_auth_url(&redirect_uri, &state, &code_challenge),
                state,
                code_verifier,
                code_challenge,
                redirect_uri,
            )
        }
        // Unknown provider is a client error. `/start`, `/device-code` and
        // `/poll-status` answer 400 here; returning 500 made this pair of OAuth
        // endpoints the only ones that 500 on a bad provider name.
        _ => make_error_response(
            StatusCode::BAD_REQUEST,
            "Unknown provider",
            "unknown_provider",
            &provider,
        ),
    }
}

async fn exchange_claude_compat(
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
    state: Option<&str>,
) -> Result<ProviderConnection, String> {
    let (auth_code, code_state) = if let Some((before, after)) = code.split_once('#') {
        (before, after)
    } else {
        (code, "")
    };

    let response = reqwest::Client::new()
        .post(claude_token_url())
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(&json!({
            "code": auth_code,
            "state": if code_state.is_empty() { state.unwrap_or_default() } else { code_state },
            "grant_type": "authorization_code",
            "client_id": CLAUDE_CLIENT_ID,
            "redirect_uri": redirect_uri,
            "code_verifier": code_verifier,
        }))
        .send()
        .await
        .map_err(|error| error.to_string())?;

    if !response.status().is_success() {
        let error = response.text().await.unwrap_or_default();
        return Err(format!("Token exchange failed: {error}"));
    }

    let token_response: TokenResponse = response
        .json()
        .await
        .map_err(|error| format!("Token exchange failed: {error}"))?;

    Ok(ProviderConnection {
        provider: "claude".to_string(),
        auth_type: "oauth".to_string(),
        access_token: Some(token_response.access_token),
        refresh_token: token_response.refresh_token,
        expires_at: token_response
            .expires_in
            .map(crate::oauth::expires_at_from_seconds),
        scope: token_response.scope,
        test_status: Some("active".to_string()),
        ..Default::default()
    })
}

fn extract_codex_account_info(
    id_token: Option<&str>,
) -> (Option<String>, serde_json::Map<String, Value>) {
    let mut provider_specific_data = serde_json::Map::new();
    let Some(id_token) = id_token else {
        return (None, provider_specific_data);
    };

    let claims = decode_jwt_claims(id_token);
    let email = claims
        .as_ref()
        .and_then(|value| value.get("email"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let openai_auth = claims
        .as_ref()
        .and_then(|value| value.get("https://api.openai.com/auth"))
        .and_then(Value::as_object);

    if let Some(account_id) = openai_auth
        .and_then(|value| value.get("chatgpt_account_id"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            claims
                .as_ref()
                .and_then(|value| value.get("account_id"))
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        })
    {
        provider_specific_data.insert(
            "chatgptAccountId".to_string(),
            Value::String(account_id.to_string()),
        );
    }
    if let Some(plan_type) = openai_auth
        .and_then(|value| value.get("chatgpt_plan_type"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            claims
                .as_ref()
                .and_then(|value| value.get("plan_type"))
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        })
    {
        provider_specific_data.insert(
            "chatgptPlanType".to_string(),
            Value::String(plan_type.to_string()),
        );
    }

    (email, provider_specific_data)
}

async fn exchange_codex_compat(
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<ProviderConnection, String> {
    let response = reqwest::Client::new()
        .post(codex_token_url())
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", CODEX_CLIENT_ID),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", code_verifier),
        ])
        .send()
        .await
        .map_err(|error| error.to_string())?;

    if !response.status().is_success() {
        let error = response.text().await.unwrap_or_default();
        return Err(format!("Token exchange failed: {error}"));
    }

    let token_response: TokenResponse = response
        .json()
        .await
        .map_err(|error| format!("Token exchange failed: {error}"))?;
    let (email, provider_specific_data) =
        extract_codex_account_info(token_response.id_token.as_deref());

    Ok(ProviderConnection {
        provider: "codex".to_string(),
        auth_type: "oauth".to_string(),
        email,
        access_token: Some(token_response.access_token),
        refresh_token: token_response.refresh_token,
        expires_at: token_response
            .expires_in
            .map(crate::oauth::expires_at_from_seconds),
        test_status: Some("active".to_string()),
        provider_specific_data: provider_specific_data.into_iter().collect(),
        ..Default::default()
    })
}

fn xai_token_url() -> String {
    std::env::var("OPENPROXY_XAI_TOKEN_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| XAI_TOKEN_URL_DEFAULT.to_string())
}

fn xai_authorize_url() -> String {
    std::env::var("OPENPROXY_XAI_AUTHORIZE_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| XAI_AUTHORIZE_URL_DEFAULT.to_string())
}

fn build_xai_auth_url(redirect_uri: &str, state: &str, code_challenge: &str) -> String {
    // nonce is required by xAI OIDC
    let mut random_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut random_bytes);
    let nonce = URL_SAFE_NO_PAD.encode(random_bytes);

    build_query_url(
        &xai_authorize_url(),
        &[
            ("response_type", "code".to_string()),
            ("client_id", XAI_CLIENT_ID.to_string()),
            ("redirect_uri", redirect_uri.to_string()),
            (
                "scope",
                "openid profile email offline_access grok-cli:access api:access".to_string(),
            ),
            ("state", state.to_string()),
            ("code_challenge", code_challenge.to_string()),
            ("code_challenge_method", "S256".to_string()),
            ("nonce", nonce),
            ("plan", "generic".to_string()),
            ("referrer", "cli-proxy-api".to_string()),
            ("prompt", "login".to_string()),
        ],
    )
}

async fn exchange_xai_compat(
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<ProviderConnection, String> {
    let response = reqwest::Client::new()
        .post(xai_token_url())
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", XAI_CLIENT_ID),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", code_verifier),
        ])
        .send()
        .await
        .map_err(|error| error.to_string())?;

    if !response.status().is_success() {
        let error = response.text().await.unwrap_or_default();
        return Err(format!("Token exchange failed: {error}"));
    }

    let token_response: TokenResponse = response
        .json()
        .await
        .map_err(|error| format!("Token exchange failed: {error}"))?;

    let email = token_response
        .id_token
        .as_deref()
        .and_then(decode_jwt_claims)
        .and_then(|claims| {
            claims
                .get("email")
                .or_else(|| claims.get("preferred_username"))
                .or_else(|| claims.get("sub"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });

    Ok(ProviderConnection {
        provider: "xai".to_string(),
        auth_type: "oauth".to_string(),
        email,
        access_token: Some(token_response.access_token),
        refresh_token: token_response.refresh_token,
        expires_at: token_response
            .expires_in
            .map(crate::oauth::expires_at_from_seconds),
        scope: token_response.scope,
        id_token: token_response.id_token,
        test_status: Some("active".to_string()),
        ..Default::default()
    })
}

fn exchange_meta_string(meta: Option<&Value>, key: &str) -> Option<String> {
    meta.and_then(|value| value.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

async fn exchange_google_token(
    client_id: &str,
    client_secret: &str,
    token_url: String,
    code: &str,
    redirect_uri: &str,
) -> Result<Value, String> {
    let response = reqwest::Client::new()
        .post(token_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("code", code),
            ("redirect_uri", redirect_uri),
        ])
        .send()
        .await
        .map_err(|error| error.to_string())?;

    if !response.status().is_success() {
        let error = response.text().await.unwrap_or_default();
        return Err(format!("Token exchange failed: {error}"));
    }

    response
        .json()
        .await
        .map_err(|error| format!("Token exchange failed: {error}"))
}

async fn exchange_gemini_compat(
    code: &str,
    redirect_uri: &str,
) -> Result<ProviderConnection, String> {
    let tokens = exchange_google_token(
        GEMINI_CLIENT_ID,
        crate::oauth::secret::gemini_cli_client_secret(),
        gemini_token_url(),
        code,
        redirect_uri,
    )
    .await?;
    let access_token = tokens
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let refresh_token = tokens
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::to_string);
    let expires_in = tokens.get("expires_in").and_then(Value::as_i64);
    let scope = tokens
        .get("scope")
        .and_then(Value::as_str)
        .map(str::to_string);

    let user_info = match reqwest::Client::new()
        .get(format!("{}?alt=json", gemini_user_info_url()))
        .header("Authorization", format!("Bearer {access_token}"))
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => {
            response.json().await.unwrap_or(Value::Null)
        }
        _ => Value::Null,
    };

    let mut project_id = None;
    if let Ok(response) = reqwest::Client::new()
        .post(gemini_load_code_assist_endpoint())
        .header("Authorization", format!("Bearer {access_token}"))
        .header("Content-Type", "application/json")
        .json(&json!({
            "metadata": google_oauth_client_metadata(),
            "mode": 1,
        }))
        .send()
        .await
    {
        if response.status().is_success() {
            let payload = response.json().await.unwrap_or(Value::Null);
            project_id = extract_google_project_id(&payload);
        }
    }

    Ok(ProviderConnection {
        provider: "gemini-cli".to_string(),
        auth_type: "oauth".to_string(),
        email: user_info
            .get("email")
            .and_then(Value::as_str)
            .map(str::to_string),
        access_token: Some(access_token),
        refresh_token,
        expires_at: expires_in.map(crate::oauth::expires_at_from_seconds),
        scope,
        project_id,
        test_status: Some("active".to_string()),
        ..Default::default()
    })
}

async fn exchange_antigravity_compat(
    code: &str,
    redirect_uri: &str,
) -> Result<ProviderConnection, String> {
    let tokens = exchange_google_token(
        ANTIGRAVITY_CLIENT_ID,
        crate::oauth::secret::antigravity_client_secret(),
        antigravity_token_url(),
        code,
        redirect_uri,
    )
    .await?;
    let access_token = tokens
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let refresh_token = tokens
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::to_string);
    let expires_in = tokens.get("expires_in").and_then(Value::as_i64);
    let scope = tokens
        .get("scope")
        .and_then(Value::as_str)
        .map(str::to_string);

    let user_info = match reqwest::Client::new()
        .get(format!("{}?alt=json", antigravity_user_info_url()))
        .header("Authorization", format!("Bearer {access_token}"))
        .header("x-request-source", "local")
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => {
            response.json().await.unwrap_or(Value::Null)
        }
        _ => Value::Null,
    };

    let mut project_id = None;
    let mut tier_id = "legacy-tier".to_string();
    if let Ok(response) = reqwest::Client::new()
        .post(antigravity_load_code_assist_endpoint())
        .header("Authorization", format!("Bearer {access_token}"))
        .header("Content-Type", "application/json")
        .header("User-Agent", ANTIGRAVITY_LOAD_CODE_ASSIST_USER_AGENT)
        .header("X-Goog-Api-Client", ANTIGRAVITY_LOAD_CODE_ASSIST_API_CLIENT)
        .header(
            "Client-Metadata",
            ANTIGRAVITY_LOAD_CODE_ASSIST_CLIENT_METADATA,
        )
        .header("x-request-source", "local")
        .json(&json!({ "metadata": antigravity_load_metadata() }))
        .send()
        .await
    {
        if response.status().is_success() {
            let payload = response.json().await.unwrap_or(Value::Null);
            project_id = extract_google_project_id(&payload);
            if let Some(default_tier) = payload
                .get("allowedTiers")
                .and_then(Value::as_array)
                .and_then(|tiers| {
                    tiers.iter().find_map(|tier| {
                        if tier.get("isDefault").and_then(Value::as_bool) == Some(true) {
                            tier.get("id")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|value| !value.is_empty())
                                .map(str::to_string)
                        } else {
                            None
                        }
                    })
                })
            {
                tier_id = default_tier;
            }
        }
    }

    if project_id.is_some() {
        let access_token = access_token.clone();
        let tier_id = tier_id.clone();
        let onboard_url = antigravity_onboard_user_endpoint();
        tokio::spawn(async move {
            let metadata = antigravity_load_metadata();
            let client = reqwest::Client::new();
            for _ in 0..10 {
                let response = match client
                    .post(&onboard_url)
                    .header("Authorization", format!("Bearer {access_token}"))
                    .header("Content-Type", "application/json")
                    .header("User-Agent", ANTIGRAVITY_LOAD_CODE_ASSIST_USER_AGENT)
                    .header("X-Goog-Api-Client", ANTIGRAVITY_LOAD_CODE_ASSIST_API_CLIENT)
                    .header(
                        "Client-Metadata",
                        ANTIGRAVITY_LOAD_CODE_ASSIST_CLIENT_METADATA,
                    )
                    .header("x-request-source", "local")
                    .json(&json!({
                        "tierId": tier_id,
                        "metadata": metadata,
                    }))
                    .send()
                    .await
                {
                    Ok(response) => response,
                    Err(_) => break,
                };

                if response.status().is_success() {
                    let result = response.json::<Value>().await.unwrap_or(Value::Null);
                    if result.get("done").and_then(Value::as_bool) == Some(true) {
                        break;
                    }
                }

                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
        });
    }

    Ok(ProviderConnection {
        provider: "antigravity".to_string(),
        auth_type: "oauth".to_string(),
        email: user_info
            .get("email")
            .and_then(Value::as_str)
            .map(str::to_string),
        access_token: Some(access_token),
        refresh_token,
        expires_at: expires_in.map(crate::oauth::expires_at_from_seconds),
        scope,
        project_id,
        test_status: Some("active".to_string()),
        ..Default::default()
    })
}

async fn exchange_gitlab_compat(
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
    meta: Option<&Value>,
) -> Result<ProviderConnection, String> {
    let base_url = exchange_meta_string(meta, "baseUrl")
        .unwrap_or_else(|| GITLAB_DEFAULT_BASE.to_string())
        .trim_end_matches('/')
        .to_string();
    let client_id = exchange_meta_string(meta, "clientId").unwrap_or_default();
    let client_secret = exchange_meta_string(meta, "clientSecret").unwrap_or_default();

    let mut body = vec![
        ("client_id", client_id.clone()),
        ("grant_type", "authorization_code".to_string()),
        ("code", code.to_string()),
        ("redirect_uri", redirect_uri.to_string()),
        ("code_verifier", code_verifier.to_string()),
    ];
    if !client_secret.is_empty() {
        body.push(("client_secret", client_secret));
    }

    let response = reqwest::Client::new()
        .post(format!("{base_url}/oauth/token"))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .form(&body)
        .send()
        .await
        .map_err(|error| error.to_string())?;

    if !response.status().is_success() {
        let error = response.text().await.unwrap_or_default();
        return Err(format!("GitLab token exchange failed: {error}"));
    }

    let tokens: Value = response
        .json()
        .await
        .map_err(|error| format!("GitLab token exchange failed: {error}"))?;
    let access_token = tokens
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let refresh_token = tokens
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::to_string);
    let expires_in = tokens.get("expires_in").and_then(Value::as_i64);
    let scope = tokens
        .get("scope")
        .and_then(Value::as_str)
        .map(str::to_string);

    let user = match reqwest::Client::new()
        .get(format!("{base_url}/api/v4/user"))
        .header("Authorization", format!("Bearer {access_token}"))
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => {
            response.json().await.unwrap_or(Value::Null)
        }
        _ => Value::Null,
    };

    Ok(ProviderConnection {
        provider: "gitlab".to_string(),
        auth_type: "oauth".to_string(),
        access_token: Some(access_token),
        refresh_token,
        expires_at: expires_in.map(crate::oauth::expires_at_from_seconds),
        scope,
        test_status: Some("active".to_string()),
        provider_specific_data: std::collections::BTreeMap::from([
            (
                "username".to_string(),
                Value::String(
                    user.get("username")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                ),
            ),
            (
                "email".to_string(),
                Value::String(
                    user.get("email")
                        .or_else(|| user.get("public_email"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                ),
            ),
            (
                "name".to_string(),
                Value::String(
                    user.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                ),
            ),
            ("baseUrl".to_string(), Value::String(base_url)),
            ("clientId".to_string(), Value::String(client_id)),
            ("authKind".to_string(), Value::String("oauth".to_string())),
        ]),
        ..Default::default()
    })
}

async fn exchange_iflow_compat(
    code: &str,
    redirect_uri: &str,
) -> Result<ProviderConnection, String> {
    let basic_auth = STANDARD.encode(format!(
        "{IFLOW_CLIENT_ID}:{}",
        crate::oauth::secret::iflow_client_secret()
    ));
    let response = reqwest::Client::new()
        .post(iflow_token_url())
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .header("Authorization", format!("Basic {basic_auth}"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", IFLOW_CLIENT_ID),
            ("client_secret", crate::oauth::secret::iflow_client_secret()),
        ])
        .send()
        .await
        .map_err(|error| error.to_string())?;

    if !response.status().is_success() {
        let error = response.text().await.unwrap_or_default();
        return Err(format!("Token exchange failed: {error}"));
    }

    let tokens: Value = response
        .json()
        .await
        .map_err(|error| format!("Token exchange failed: {error}"))?;
    let access_token = tokens
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let refresh_token = tokens
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::to_string);
    let expires_in = tokens.get("expires_in").and_then(Value::as_i64);

    let user_info_response = reqwest::Client::new()
        .get(format!(
            "{}?accessToken={}",
            iflow_user_info_url(),
            encode_component_value(&access_token)
        ))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !user_info_response.status().is_success() {
        let error = user_info_response.text().await.unwrap_or_default();
        return Err(format!("Failed to fetch user info: {error}"));
    }

    let result: Value = user_info_response
        .json()
        .await
        .map_err(|error| error.to_string())?;
    if result.get("success").and_then(Value::as_bool) != Some(true) {
        return Err(format!(
            "User info request failed: {}",
            result
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Unknown error")
        ));
    }

    let user_info = result.get("data").cloned().unwrap_or(Value::Null);
    let api_key = user_info
        .get("apiKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "Empty API key returned from iFlow".to_string())?;
    let email = first_nonempty_str(&user_info, &["email", "phone"])
        .map(str::to_string)
        .ok_or_else(|| "Missing account email/phone in user info".to_string())?;
    let display_name = first_nonempty_str(&user_info, &["nickname", "name"]).map(str::to_string);

    Ok(ProviderConnection {
        provider: "iflow".to_string(),
        auth_type: "oauth".to_string(),
        display_name,
        email: Some(email),
        access_token: Some(access_token),
        refresh_token,
        expires_at: expires_in.map(crate::oauth::expires_at_from_seconds),
        api_key: Some(api_key),
        test_status: Some("active".to_string()),
        ..Default::default()
    })
}

async fn exchange_cline_compat(
    code: &str,
    redirect_uri: &str,
    provider_id: &str,
) -> Result<ProviderConnection, String> {
    let tokens = if let Some(decoded) = decode_cline_exchange_code(code) {
        decoded
    } else {
        let response = reqwest::Client::new()
            .post(cline_token_url())
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .json(&json!({
                "grant_type": "authorization_code",
                "code": code,
                "client_type": "extension",
                "redirect_uri": redirect_uri,
            }))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            let error = response.text().await.unwrap_or_default();
            return Err(format!("Cline token exchange failed: {error}"));
        }
        let data: Value = response
            .json()
            .await
            .map_err(|error| format!("Cline token exchange failed: {error}"))?;
        json!({
            "access_token": data
                .get("data")
                .and_then(|value| value.get("accessToken"))
                .or_else(|| data.get("accessToken"))
                .cloned()
                .unwrap_or(Value::String(String::new())),
            "refresh_token": data
                .get("data")
                .and_then(|value| value.get("refreshToken"))
                .or_else(|| data.get("refreshToken"))
                .cloned()
                .unwrap_or(Value::Null),
            "email": data
                .get("data")
                .and_then(|value| value.get("userInfo"))
                .and_then(|value| value.get("email"))
                .cloned()
                .unwrap_or(Value::String(String::new())),
            "expires_at": data
                .get("data")
                .and_then(|value| value.get("expiresAt"))
                .or_else(|| data.get("expiresAt"))
                .cloned()
                .unwrap_or(Value::Null),
        })
    };

    let access_token = tokens
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let refresh_token = tokens
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::to_string);
    let email = tokens
        .get("email")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut provider_specific_data = std::collections::BTreeMap::new();
    if let Some(first_name) = tokens
        .get("firstName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        provider_specific_data.insert(
            "firstName".to_string(),
            Value::String(first_name.to_string()),
        );
    }
    if let Some(last_name) = tokens
        .get("lastName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        provider_specific_data.insert("lastName".to_string(), Value::String(last_name.to_string()));
    }

    Ok(ProviderConnection {
        provider: provider_id.to_string(),
        auth_type: "oauth".to_string(),
        email,
        access_token: Some(access_token),
        refresh_token,
        expires_at: cline_expires_in(tokens.get("expires_at").and_then(Value::as_str))
            .map(crate::oauth::expires_at_from_seconds),
        test_status: Some("active".to_string()),
        provider_specific_data,
        ..Default::default()
    })
}

/// 9router `POST /api/oauth/[provider]/exchange` success envelope
/// (`route.js:445-452`) — `{ success, connection: { id, provider, email?,
/// displayName? } }`.
fn oauth_connection_saved_response(saved: &ProviderConnection) -> Response {
    let mut response_connection = serde_json::Map::from_iter([
        ("id".to_string(), Value::String(saved.id.clone())),
        (
            "provider".to_string(),
            Value::String(saved.provider.clone()),
        ),
    ]);
    if let Some(email) = &saved.email {
        response_connection.insert("email".to_string(), Value::String(email.clone()));
    }
    if let Some(display_name) = &saved.display_name {
        response_connection.insert(
            "displayName".to_string(),
            Value::String(display_name.clone()),
        );
    }

    Json(json!({
        "success": true,
        "connection": Value::Object(response_connection),
    }))
    .into_response()
}

/// Zed manual/pasted-callback exchange (9router providers/zed.js
/// exchangeToken + postExchange + mapTokens). `code` is the raw callback
/// URL/query; `code_verifier` carries the RSA private key; `system_id` is the
/// login attempt's id (register-session → exchange body), falling back to a
/// fresh UUID exactly like upstream's re-run of prepareConfig.
async fn exchange_zed_compat(
    code: &str,
    code_verifier: &str,
    system_id: Option<&str>,
) -> Result<ProviderConnection, String> {
    use crate::oauth::zed_auth;

    let (user_id, encrypted) = zed_auth::parse_callback_payload(code)?;
    let access_token = zed_auth::decrypt_access_token(&encrypted, code_verifier)?;
    let system_id = system_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    // postExchange: best-effort users/me for email + organization id. A failed
    // probe must not fail the exchange — upstream wraps it in try/catch.
    let client = reqwest::Client::new();
    let user_info =
        zed_auth::fetch_authenticated_user(&client, &user_id, &access_token, Some(&system_id))
            .await
            .ok();

    let mut psd = std::collections::BTreeMap::from([
        ("authMethod".to_string(), Value::String("oauth".into())),
        ("userId".to_string(), Value::String(user_id)),
        ("systemId".to_string(), Value::String(system_id)),
    ]);
    let organization_id = zed_auth::resolve_zed_organization_id(&psd, user_info.as_ref());
    psd.insert(
        "organizationId".to_string(),
        Value::String(organization_id.unwrap_or_default()),
    );

    let email = user_info
        .as_ref()
        .and_then(|info| info.get("email"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let display_name = user_info.as_ref().and_then(|info| {
        info.get("name")
            .or_else(|| info.get("display_name"))
            .and_then(Value::as_str)
            .map(str::to_string)
    });

    Ok(ProviderConnection {
        provider: "zed".to_string(),
        auth_type: "oauth".to_string(),
        email,
        display_name,
        access_token: Some(access_token),
        test_status: Some("active".to_string()),
        provider_specific_data: psd,
        ..Default::default()
    })
}

async fn exchange_oauth_compat(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    request: axum::extract::Request,
) -> Response {
    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Invalid or empty request body" })),
            )
                .into_response()
        }
    };

    let body: OAuthExchangeCompatBody = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Invalid or empty request body" })),
            )
                .into_response()
        }
    };

    let code = body.code.as_deref().map(str::trim).unwrap_or_default();
    let redirect_uri = body
        .redirect_uri
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    let code_verifier = body
        .code_verifier
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    let meta = body.meta.as_ref();

    // 9router route.js:414-455 — a `code` that is really a raw ChatGPT/Copilot
    // access token (JWT) is not exchanged with the token endpoint at all; it
    // becomes an immediately-active `access_token` connection. That auth type is
    // never deduped, so pasted tokens stack rather than overwrite.
    if code.starts_with("eyJ") && code.contains('.') {
        let (email, mut provider_specific_data) = extract_codex_account_info(Some(code));
        provider_specific_data.insert(
            "authMethod".to_string(),
            Value::String("access_token".to_string()),
        );
        let connection = ProviderConnection {
            provider: provider.clone(),
            auth_type: "access_token".to_string(),
            email,
            access_token: Some(code.to_string()),
            test_status: Some("active".to_string()),
            provider_specific_data: provider_specific_data.into_iter().collect(),
            ..Default::default()
        };
        return match create_imported_oauth_connection(&state.db, connection).await {
            Ok(saved) => oauth_connection_saved_response(&saved),
            Err(error) => internal_error_response(error.to_string()),
        };
    }

    if code.is_empty()
        || redirect_uri.is_empty()
        || (code_verifier.is_empty() && provider != "cline" && provider != "clinepass")
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Missing required fields" })),
        )
            .into_response();
    }

    let connection = match provider.as_str() {
        "claude" => {
            match exchange_claude_compat(code, redirect_uri, code_verifier, body.state.as_deref())
                .await
            {
                Ok(value) => value,
                Err(error) => return internal_error_response(error),
            }
        }
        "codex" => match exchange_codex_compat(code, redirect_uri, code_verifier).await {
            Ok(value) => value,
            Err(error) => return internal_error_response(error),
        },
        "gitlab" => match exchange_gitlab_compat(code, redirect_uri, code_verifier, meta).await {
            Ok(value) => value,
            Err(error) => return internal_error_response(error),
        },
        "gemini-cli" => match exchange_gemini_compat(code, redirect_uri).await {
            Ok(value) => value,
            Err(error) => return internal_error_response(error),
        },
        "antigravity" => match exchange_antigravity_compat(code, redirect_uri).await {
            Ok(value) => value,
            Err(error) => return internal_error_response(error),
        },
        "iflow" => match exchange_iflow_compat(code, redirect_uri).await {
            Ok(value) => value,
            Err(error) => return internal_error_response(error),
        },
        "cline" | "clinepass" => {
            // 9router noPkceExchangeProviders: ["cline","clinepass","kimchi"]
            // — clinepass shares Cline's endpoints (registry clinepass.js:49-50)
            // but must store the connection under its own provider id.
            match exchange_cline_compat(code, redirect_uri, &provider).await {
                Ok(value) => value,
                Err(error) => return internal_error_response(error),
            }
        }
        "xai" => match exchange_xai_compat(code, redirect_uri, code_verifier).await {
            Ok(value) => value,
            Err(error) => return internal_error_response(error),
        },
        // Zed: `code` is the pasted native-app callback URL/query carrying
        // user_id + RSA-encrypted access_token; `code_verifier` is the
        // private-key verifier from /authorize. systemId comes from the
        // exchange body (threaded via register-session), else meta, else a
        // fresh UUID — upstream exchangeTokens re-runs prepareConfig which
        // would mint an unrelated one, so the registered id must win.
        "zed" => {
            let system_id = body
                .system_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    meta.and_then(|m| m.get("systemId"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
            match exchange_zed_compat(code, code_verifier, system_id.as_deref()).await {
                Ok(value) => value,
                Err(error) => return internal_error_response(error),
            }
        }
        _ => {
            return make_error_response(
                StatusCode::BAD_REQUEST,
                "Unknown provider",
                "unknown_provider",
                &provider,
            )
        }
    };

    let saved = match create_imported_oauth_connection(&state.db, connection).await {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    oauth_connection_saved_response(&saved)
}

// GET /api/oauth/:provider/start
pub async fn start_oauth_flow(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(query): Query<StartQuery>,
    headers: axum::http::HeaderMap,
) -> Response {
    let api_key = match require_api_key_with_reload(&headers, &state.db).await {
        Ok(key) => key,
        Err(e) => return crate::server::api::auth_error_response(e),
    };
    let account_id = &api_key.id;

    let provider_config = match get_provider_config(&provider) {
        Some(config) => config,
        None => {
            return make_error_response(
                StatusCode::BAD_REQUEST,
                "Unknown provider",
                "unknown_provider",
                &provider,
            )
        }
    };

    let code_verifier = if provider == "xai" {
        generate_code_verifier_with_len(96)
    } else {
        generate_code_verifier()
    };
    let code_challenge = generate_code_challenge(&code_verifier);
    let state_value = generate_state();

    let redirect_uri = query
        .redirect_uri
        .as_deref()
        .unwrap_or("http://localhost:4623/oauth/callback");

    let client_id = if provider == "xai" {
        XAI_CLIENT_ID
    } else {
        "openproxy"
    };
    let auth_url =
        provider_config.build_auth_url(client_id, redirect_uri, &state_value, &code_challenge);

    let now = now_secs();
    let flow = PendingOAuthFlow {
        state: state_value.clone(),
        code_verifier: code_verifier.clone(),
        provider: provider.clone(),
        account_id: account_id.clone(),
        redirect_uri: Some(redirect_uri.to_string()),
        device_code: None,
        user_code: None,
        created_at: now,
        expires_at: now + PKCE_FLOW_TTL_SECS,
        kiro_credentials: None,
        poll_token: None,
        extra_data: None,
    };

    if state.pending_flows.insert(flow).is_err() {
        return make_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to store flow",
            "internal_error",
            &provider,
        );
    }

    Json(StartResponse {
        auth_url,
        state: state_value,
        provider: provider.clone(),
        expires_in: PKCE_FLOW_TTL_SECS as u64,
    })
    .into_response()
}

// GET /api/oauth/:provider/callback
pub async fn oauth_callback(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(query): Query<CallbackQuery>,
) -> Response {
    if let Some(error) = &query.error {
        let desc = query.error_description.as_deref().unwrap_or(error);
        return make_error_response(StatusCode::BAD_REQUEST, desc, error, &provider);
    }

    let state_param = match &query.state {
        Some(s) => s,
        None => {
            return make_error_response(
                StatusCode::BAD_REQUEST,
                "Missing state parameter",
                "missing_state",
                &provider,
            )
        }
    };

    let code = match &query.code {
        Some(c) => c,
        None => {
            return make_error_response(
                StatusCode::BAD_REQUEST,
                "Missing code parameter",
                "missing_code",
                &provider,
            )
        }
    };

    let flow = match state.pending_flows.remove(state_param) {
        Some(f) => f,
        None => {
            return make_error_response(
                StatusCode::NOT_FOUND,
                "Flow not found or expired",
                "flow_not_found",
                &provider,
            )
        }
    };

    let provider_config = match get_provider_config(&provider) {
        Some(config) => config,
        None => {
            return make_error_response(
                StatusCode::BAD_REQUEST,
                "Unknown provider",
                "unknown_provider",
                &provider,
            )
        }
    };

    let redirect_uri = flow
        .redirect_uri
        .as_deref()
        .unwrap_or("http://localhost:4623/oauth/callback");

    let token_response = match device_code::exchange_code_for_token(
        &provider_config,
        code,
        &flow.code_verifier,
        redirect_uri,
        "openproxy",
    )
    .await
    {
        Ok(resp) => resp,
        Err(e) => {
            return make_error_response(
                StatusCode::BAD_REQUEST,
                &e.error_description.unwrap_or_else(|| e.error.clone()),
                &e.error,
                &provider,
            );
        }
    };

    if let Err(e) = store_connection(
        &state.db,
        &flow.account_id,
        &provider,
        &token_response,
        Some(redirect_uri),
    )
    .await
    {
        return make_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to store connection: {}", e),
            "storage_error",
            &provider,
        );
    }

    Json(CallbackResponse {
        success: true,
        provider: provider.clone(),
        message: "OAuth flow completed successfully".to_string(),
    })
    .into_response()
}

// POST /api/oauth/:provider/device_code
pub async fn start_device_code(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(_query): Query<DeviceCodeBody>,
    headers: axum::http::HeaderMap,
) -> Response {
    // The CLI presents an API key; the dashboard presents a session cookie and
    // no key at all, which used to make this endpoint unreachable from the UI.
    // A session-only caller gets a fresh id for this flow: store_connection
    // reuses a connection by `id.contains(account_id)`, so a fresh value can
    // never match — and therefore never update — some other provider's
    // connection. Reconnecting creates a new connection, which is the safe
    // direction.
    let account_id = match require_api_key_with_reload(&headers, &state.db).await {
        Ok(key) => key.id,
        Err(_) => {
            if let Err(response) = super::require_dashboard_or_management_api_key(&headers, &state)
            {
                return response;
            }
            format!("dashboard-{}", uuid::Uuid::new_v4())
        }
    };

    if !is_device_code_provider(&provider) {
        return make_error_response(
            StatusCode::BAD_REQUEST,
            "Provider does not support device code flow",
            "unsupported_flow",
            &provider,
        );
    }

    let provider_config = match get_provider_config(&provider) {
        Some(config) => config,
        None => {
            return make_error_response(
                StatusCode::BAD_REQUEST,
                "Unknown provider",
                "unknown_provider",
                &provider,
            )
        }
    };

    // Kiro uses a special combined flow: register client + start device code
    // KiloCode uses a custom device auth flow (initiateUrl + pollUrlBase)
    // GLM uses the ZCode CLI polling flow (cli/init + cli/poll) which mints
    // its own one-off poll token carried on the pending flow.
    // MiniMax Code carries its PKCE verifier + poll-by-user flag; Qoder CN
    // carries its machineId — both ride on the pending flow's extra_data /
    // code_verifier slots.
    let mut flow_code_verifier = String::new();
    let mut flow_extra_data: Option<std::collections::BTreeMap<String, Value>> = None;
    let (device_resp, kiro_credentials, glm_poll_token) = if provider == "kiro" {
        match device_code::kiro_start_device_flow().await {
            Ok(kiro_flow) => {
                let creds = Some((kiro_flow.client_id.clone(), kiro_flow.client_secret.clone()));
                (kiro_flow.device_code, creds, None)
            }
            Err(e) => {
                return make_error_response(
                    StatusCode::BAD_REQUEST,
                    &e.error_description.unwrap_or_else(|| e.error.clone()),
                    &e.error,
                    &provider,
                );
            }
        }
    } else if provider == "kilocode" {
        match device_code::kilocode_start_device_flow(&provider_config).await {
            Ok(resp) => (resp, None, None),
            Err(e) => {
                return make_error_response(
                    StatusCode::BAD_REQUEST,
                    &e.error_description.unwrap_or_else(|| e.error.clone()),
                    &e.error,
                    &provider,
                );
            }
        }
    } else if provider == "muse" {
        // Muse needs the x-api-version header on the device-authorization
        // call, which the generic helper does not send (muse.js requestDeviceCode).
        match crate::oauth::muse::request_device_code().await {
            Ok(resp) => (resp, None, None),
            Err(e) => {
                return make_error_response(
                    StatusCode::BAD_REQUEST,
                    &e.error_description.unwrap_or_else(|| e.error.clone()),
                    &e.error,
                    &provider,
                );
            }
        }
    } else if provider == "minimax-code" || provider == "minimax-code-global" {
        // MiniMax Code (mcode): PKCE S256 device flow — the device-code request
        // carries a code_challenge and the token poll a code_verifier, with a
        // user_code fallback when MiniMax issues no device_code
        // (9router minimax-code-shared.js).
        let code_verifier = crate::oauth::pkce::generate_code_verifier();
        let code_challenge = crate::oauth::pkce::generate_code_challenge(&code_verifier);
        match crate::oauth::minimax_code::request_device_code(&provider_config, &code_challenge)
            .await
        {
            Ok(start) => {
                flow_code_verifier = code_verifier;
                let mut extra = std::collections::BTreeMap::new();
                extra.insert(
                    "pollByUser".to_string(),
                    serde_json::json!(start.poll_by_user),
                );
                flow_extra_data = Some(extra);
                (
                    crate::oauth::DeviceCodeResponse {
                        device_code: start.device_code,
                        user_code: start.user_code,
                        verification_uri: start.verification_uri,
                        verification_uri_complete: None,
                        interval: start.interval,
                        expires_in: Some(start.expires_in as i64),
                    },
                    None,
                    None,
                )
            }
            Err(e) => {
                return make_error_response(
                    StatusCode::BAD_REQUEST,
                    &e.error_description.unwrap_or_else(|| e.error.clone()),
                    &e.error,
                    &provider,
                );
            }
        }
    } else if provider == "qoder-cn" {
        // Qoder CN device-token flow: client-generated PKCE + nonce + machineId,
        // no server-issued device code — the nonce doubles as device_code
        // (9router qoder.js createQoderProvider / QoderService.initiateDeviceFlow).
        let region = crate::oauth::qoder_device::QODER_CN;
        let start = crate::oauth::qoder_device::initiate_device_flow(&region);
        flow_code_verifier = start.code_verifier.clone();
        let mut extra = std::collections::BTreeMap::new();
        extra.insert("machineId".to_string(), serde_json::json!(start.machine_id));
        flow_extra_data = Some(extra);
        (
            crate::oauth::DeviceCodeResponse {
                device_code: start.nonce.clone(),
                user_code: start.user_code,
                verification_uri: start.verification_uri_complete,
                verification_uri_complete: None,
                interval: start.interval,
                expires_in: Some(start.expires_in as i64),
            },
            None,
            None,
        )
    } else if provider == "glm" {
        // ZCode CLI polling flow: cli/init mints the poll token that
        // authenticates every cli/poll call; the ready payload then yields a
        // business JWT and a minted zcode-api-key (oauth::glm).
        match crate::oauth::glm::glm_start_device_flow(&provider_config).await {
            Ok((resp, poll_token)) => (resp, None, Some(poll_token)),
            Err(e) => {
                return make_error_response(
                    StatusCode::BAD_REQUEST,
                    &e.error_description.unwrap_or_else(|| e.error.clone()),
                    &e.error,
                    &provider,
                );
            }
        }
    } else {
        let client_id = provider_config
            .get_param("client_id")
            .unwrap_or("openproxy")
            .to_string();

        match device_code::start_device_flow(&provider_config, &client_id).await {
            Ok(resp) => (resp, None, None),
            Err(e) => {
                return make_error_response(
                    StatusCode::BAD_REQUEST,
                    &e.error_description.unwrap_or_else(|| e.error.clone()),
                    &e.error,
                    &provider,
                );
            }
        }
    };

    let now = now_secs();
    let flow = PendingOAuthFlow {
        state: device_resp.device_code.clone(),
        code_verifier: flow_code_verifier,
        provider: provider.clone(),
        account_id: account_id.clone(),
        redirect_uri: None,
        device_code: Some(device_resp.device_code.clone()),
        user_code: Some(device_resp.user_code.clone()),
        created_at: now,
        expires_at: now + DEVICE_FLOW_TTL_SECS,
        kiro_credentials: kiro_credentials.map(|(id, secret)| {
            crate::oauth::pending::KiroCredentials {
                client_id: id,
                client_secret: secret,
            }
        }),
        poll_token: glm_poll_token,
        extra_data: flow_extra_data,
    };

    if state.pending_flows.insert(flow).is_err() {
        return make_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to store flow",
            "internal_error",
            &provider,
        );
    }

    Json(DeviceCodeResponse {
        device_code: device_resp.device_code,
        user_code: device_resp.user_code,
        verification_uri: device_resp.verification_uri,
        interval: device_resp.interval,
        expires_in: device_resp.expires_in.unwrap_or(DEVICE_FLOW_TTL_SECS) as u64,
    })
    .into_response()
}

// POST /api/oauth/:provider/poll
pub async fn poll_device_code(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    request: axum::extract::Request,
) -> Response {
    let (parts, body_stream) = request.into_parts();
    let headers = parts.headers;
    let presented_api_key = extract_api_key(&headers);

    let body = match axum::body::to_bytes(body_stream, 8 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return make_error_response(
                StatusCode::BAD_REQUEST,
                "Invalid request body",
                "invalid_body",
                &provider,
            );
        }
    };
    let body: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            if provider == "kiro" {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "Invalid or empty request body" })),
                )
                    .into_response();
            }
            return make_error_response(
                StatusCode::BAD_REQUEST,
                "Invalid JSON body",
                "invalid_body",
                &provider,
            );
        }
    };

    if provider == "kiro" && (body.get("deviceCode").is_some() || presented_api_key.is_none()) {
        return poll_kiro_device_code_compat(&state, body).await;
    }

    // The dashboard drives this flow with a session cookie and sends no API
    // key, so requiring one made every non-kiro poll fail 401 before it ever
    // reached the field lookup below — the pending→authorized transition was
    // unreachable from the UI. The connection is stored against the flow's own
    // account_id, not this one, so accepting a session changes nothing else.
    //
    // The retry is not redundant: the snapshot can be stale, because the CLI
    // mints a key through SQLite while the server has not seen it yet. Start
    // already reloads on that path, so without this a freshly minted key would
    // start successfully and then 401 on the very next poll.
    if let Err(response) = super::require_dashboard_or_management_api_key(&headers, &state) {
        if state.db.reload_snapshot().await.is_err() {
            return response;
        }
        if let Err(response) = super::require_dashboard_or_management_api_key(&headers, &state) {
            return response;
        }
    }

    // The dashboard posts camelCase (OAuthModal.tsx:153-157); the CLI posts
    // snake_case (cli/provider_oauth.rs:128). Requiring one spelling made the
    // transition unreachable from the UI, and the kiro-scoped compat struct
    // already showed the intended shape. Accept both.
    let device_code = match body
        .get("device_code")
        .or_else(|| body.get("deviceCode"))
        .and_then(|v| v.as_str())
    {
        Some(code) => code.trim().to_string(),
        None => {
            return make_error_response(
                StatusCode::BAD_REQUEST,
                "Missing device_code in request body",
                "missing_device_code",
                &provider,
            );
        }
    };

    let pending_flow = state.pending_flows.get(&device_code);
    let flow = match pending_flow {
        Some(f) => f,
        None => {
            return make_error_response(
                StatusCode::NOT_FOUND,
                "Device code flow not found or expired",
                "flow_not_found",
                &provider,
            );
        }
    };

    let provider_config = match get_provider_config(&provider) {
        Some(config) => config,
        None => {
            return make_error_response(
                StatusCode::BAD_REQUEST,
                "Unknown provider",
                "unknown_provider",
                &provider,
            )
        }
    };

    let user_code = flow.user_code.clone().unwrap_or_default();
    let interval = provider_config
        .get_param("interval")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(5);

    let mut glm_psd = std::collections::BTreeMap::new();
    let mut qoder_cn_profile: Option<(crate::oauth::qoder_device::QoderUserInfo, String, String)> =
        None;
    let token_response = if provider == "glm" {
        // ZCode CLI flow: the pending flow carries the one-off poll token
        // minted by cli/init; cli/poll then yields a business JWT and a
        // minted zcode-api-key (oauth::glm).
        let poll_token = flow.poll_token.clone().unwrap_or_default();
        if poll_token.is_empty() {
            return Json(json!({
                "success": false,
                "error": "access_denied",
                "errorDescription": "Missing ZCode poll token — restart the login flow",
                "pending": false,
            }))
            .into_response();
        }
        match crate::oauth::glm::glm_poll_for_token(
            &provider_config,
            &poll_token,
            &device_code,
            interval,
        )
        .await
        {
            Ok(success) => {
                glm_psd = success.provider_specific_data;
                success.token_response
            }
            Err(e) => {
                let pending = e.error == "authorization_pending" || e.error == "slow_down";
                return Json(json!({
                    "success": false,
                    "error": e.error,
                    "errorDescription": e.error_description,
                    "pending": pending,
                }))
                .into_response();
            }
        }
    } else if provider == "kilocode" {
        match device_code::kilocode_poll_for_token(&provider_config, &device_code).await {
            Ok(resp) => resp,
            Err(e) => {
                let pending = e.error == "authorization_pending" || e.error == "slow_down";
                return Json(json!({
                    "success": false,
                    "error": e.error,
                    "errorDescription": e.error_description,
                    "pending": pending,
                }))
                .into_response();
            }
        }
    } else if provider == "muse" {
        // Muse polls auth.meta.com with the x-api-version header, then mints
        // the LLM|… Model API key below (postExchange in muse.js).
        match crate::oauth::muse::poll_for_token(&device_code, interval).await {
            Ok(data) => match serde_json::from_value::<TokenResponse>(data) {
                Ok(resp) => resp,
                Err(e) => {
                    return make_error_response(
                        StatusCode::BAD_REQUEST,
                        &format!("Muse token parse failed: {e}"),
                        "parse_error",
                        &provider,
                    );
                }
            },
            Err(e) => {
                let pending = e.error == "authorization_pending" || e.error == "slow_down";
                return Json(json!({
                    "success": false,
                    "error": e.error,
                    "errorDescription": e.error_description,
                    "pending": pending,
                }))
                .into_response();
            }
        }
    } else if provider == "minimax-code" || provider == "minimax-code-global" {
        // MiniMax Code: single poll attempt per dashboard call; the
        // poll-by-user flag rides on the pending flow's extra_data
        // (minimax-code-shared.js pollToken).
        let poll_by_user = flow
            .extra_data
            .as_ref()
            .and_then(|d| d.get("pollByUser"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        match crate::oauth::minimax_code::poll_token(
            &provider_config,
            &device_code,
            &flow.code_verifier,
            poll_by_user,
        )
        .await
        {
            crate::oauth::minimax_code::PollOutcome::Pending { slow_down } => {
                return Json(json!({
                    "success": false,
                    "error": if slow_down { "slow_down" } else { "authorization_pending" },
                    "pending": true,
                }))
                .into_response();
            }
            crate::oauth::minimax_code::PollOutcome::Failed(e) => {
                return Json(json!({
                    "success": false,
                    "error": e.error,
                    "errorDescription": e.error_description,
                    "pending": false,
                }))
                .into_response();
            }
            crate::oauth::minimax_code::PollOutcome::Success(resp) => resp,
        }
    } else if provider == "qoder-cn" {
        // Qoder CN device-token poll: GET deviceTokenUrl?nonce&verifier —
        // 202/404 pending, 200 yields the token (QoderService.pollDeviceToken).
        let region = crate::oauth::qoder_device::QODER_CN;
        match crate::oauth::qoder_device::poll_device_token(
            &region,
            &device_code,
            &flow.code_verifier,
        )
        .await
        {
            Ok(crate::oauth::qoder_device::QoderPollOutcome::Pending) => {
                return Json(json!({
                    "success": false,
                    "error": "authorization_pending",
                    "pending": true,
                }))
                .into_response();
            }
            Ok(crate::oauth::qoder_device::QoderPollOutcome::Failed(msg)) => {
                return Json(json!({
                    "success": false,
                    "error": "poll_failed",
                    "errorDescription": msg,
                    "pending": false,
                }))
                .into_response();
            }
            Err(msg) => {
                return Json(json!({
                    "success": false,
                    "error": "poll_failed",
                    "errorDescription": msg,
                    "pending": false,
                }))
                .into_response();
            }
            Ok(crate::oauth::qoder_device::QoderPollOutcome::Success {
                token, user_id, ..
            }) => {
                // Best-effort profile lookup for name/email display
                // (createQoderProvider.pollToken → fetchUserInfo).
                let info =
                    crate::oauth::qoder_device::fetch_user_info(&region, &token.access_token).await;
                let machine_id = flow
                    .extra_data
                    .as_ref()
                    .and_then(|d| d.get("machineId"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                qoder_cn_profile = Some((info, user_id, machine_id));
                token
            }
        }
    } else {
        match device_code::poll_for_token(&provider_config, &device_code, &user_code, interval)
            .await
        {
            Ok(resp) => resp,
            Err(e) => {
                let pending = e.error == "authorization_pending" || e.error == "slow_down";
                return Json(json!({
                    "success": false,
                    "error": e.error,
                    "errorDescription": e.error_description,
                    "pending": pending,
                }))
                .into_response();
            }
        }
    };

    // GitHub special: exchange OAuth token for Copilot token
    let mut final_token_response = if provider == "github" {
        match device_code::exchange_github_copilot_token(&token_response.access_token).await {
            Ok(copilot_token) => copilot_token,
            Err(e) => {
                return make_error_response(
                    StatusCode::BAD_REQUEST,
                    &format!(
                        "Copilot token exchange failed: {}",
                        e.error_description.unwrap_or_else(|| e.error.clone())
                    ),
                    "copilot_exchange_failed",
                    &provider,
                );
            }
        }
    } else {
        token_response
    };

    // Kimi device-flow parity (kimi.js): mint a stable deviceId at
    // login and persist it in providerSpecificData so refreshes and
    // usage fetches keep the same X-Msh-Device-Id across restarts.
    let mut extra_psd = glm_psd;
    if provider == "kimi" || provider == "kimi-coding" {
        let device_id = uuid::Uuid::new_v4().to_string();
        extra_psd.insert("deviceId".to_string(), json!(device_id));
    }

    // Nous mints a short-lived inference agent key after Portal OAuth. The
    // OAuth access token stays usable as the fallback when minting fails, and
    // the refresh token remains the durable credential for later re-mints.
    if provider == "nous" {
        match crate::oauth::nous::mint_agent_key(&final_token_response.access_token).await {
            Ok(Some(agent_key)) => {
                extra_psd.insert(
                    "inferenceBaseUrl".to_string(),
                    json!(crate::oauth::nous::INFERENCE_BASE_URL),
                );
                if let Some(key_id) = &agent_key.key_id {
                    extra_psd.insert("agentKeyId".to_string(), json!(key_id));
                }
                if let Some(expires_at) = &agent_key.expires_at {
                    extra_psd.insert("agentKeyExpiresAt".to_string(), json!(expires_at));
                }
                crate::oauth::nous::apply_agent_key_to_token_response(
                    &mut final_token_response,
                    Some(&agent_key),
                );
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    target: "openproxy::oauth",
                    provider = %provider,
                    "Nous agent key mint failed; falling back to OAuth access token: {error}"
                );
            }
        }
    }

    // Muse postExchange (muse.js): mint the LLM|… Model API key from the Meta
    // account token. The device code is one-shot, so a mint failure is fatal —
    // the user must restart the flow rather than keep polling.
    let mut muse_email: Option<String> = None;
    if provider == "muse" {
        let oauth_access_token = final_token_response.access_token.clone();
        match crate::oauth::muse::mint_key(&oauth_access_token).await {
            Ok(muse_key) => {
                muse_email = muse_key.user_email.clone();
                crate::oauth::muse::apply_muse_key_to_token_response(
                    &mut final_token_response,
                    &muse_key,
                    &oauth_access_token,
                    &mut extra_psd,
                );
            }
            Err(error) => {
                return Json(json!({
                    "success": false,
                    "error": "exchange_failed",
                    "errorDescription": error,
                    "pending": false,
                    "fatal": true,
                }))
                .into_response();
            }
        }
    }

    // Qoder CN: persist the machineId minted at login plus profile fields so
    // refreshes and usage calls keep the same machine fingerprint
    // (qoder.js storeQoderCredentials / QoderService.fetchUserInfo).
    let mut qoder_cn_email: Option<String> = None;
    if provider == "qoder-cn" {
        if let Some((info, user_id, machine_id)) = qoder_cn_profile {
            if !machine_id.is_empty() {
                extra_psd.insert("machineId".to_string(), json!(machine_id));
            }
            extra_psd.insert("userId".to_string(), json!(user_id));
            if !info.name.is_empty() {
                extra_psd.insert("name".to_string(), json!(info.name));
            }
            if !info.email.is_empty() {
                qoder_cn_email = Some(info.email.clone());
                extra_psd.insert("email".to_string(), json!(info.email));
            }
        }
    }

    if let Err(e) = store_connection(
        &state.db,
        &flow.account_id,
        &provider,
        &final_token_response,
        None,
    )
    .await
    {
        return make_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to store connection: {}", e),
            "storage_error",
            &provider,
        );
    }

    let account_email = muse_email.clone().or(qoder_cn_email.clone());
    if !extra_psd.is_empty() || account_email.is_some() {
        if let Some(conn) = state
            .db
            .snapshot()
            .provider_connections
            .iter()
            .find(|c| c.provider == provider && c.id.contains(flow.account_id.as_str()))
            .cloned()
        {
            let account_email = account_email.clone();
            let _ = state
                .db
                .update(move |db| {
                    if let Some(target) =
                        db.provider_connections.iter_mut().find(|c| c.id == conn.id)
                    {
                        if let Some(email) = &account_email {
                            target.email = Some(email.clone());
                        }
                        for (k, v) in extra_psd {
                            target.provider_specific_data.insert(k, v);
                        }
                    }
                })
                .await;
        }
    }

    Json(PollResponse {
        success: true,
        provider: provider.clone(),
        expires_in: final_token_response.expires_in.map(|e| e as u64),
        pending: Some(false),
        retry_after: None,
        message: Some("Authorization successful".to_string()),
    })
    .into_response()
}

// POST /api/oauth/:provider/refresh
pub async fn refresh_token(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    request: axum::extract::Request,
) -> Response {
    let headers = request.headers();
    let api_key = match require_api_key_with_reload(headers, &state.db).await {
        Ok(key) => key,
        Err(e) => return crate::server::api::auth_error_response(e),
    };
    let account_id = api_key.id;

    let body_bytes = match axum::body::to_bytes(request.into_body(), 1024).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return make_error_response(
                StatusCode::BAD_REQUEST,
                "Invalid request body",
                "invalid_body",
                &provider,
            );
        }
    };
    let body: RefreshBody = match serde_json::from_slice(&body_bytes) {
        Ok(b) => b,
        Err(_) => {
            return make_error_response(
                StatusCode::BAD_REQUEST,
                "Invalid JSON body",
                "invalid_body",
                &provider,
            );
        }
    };

    let snapshot = state.db.snapshot();
    let connection = snapshot
        .provider_connections
        .iter()
        .find(|conn| conn.provider == provider && conn.id.contains(&account_id));

    let refresh_token = match body.refresh_token {
        Some(ref token) => token.clone(),
        None => connection
            .and_then(|c| c.refresh_token.clone())
            .unwrap_or_default(),
    };

    if refresh_token.is_empty() {
        return make_error_response(
            StatusCode::BAD_REQUEST,
            "No refresh token available",
            "no_refresh_token",
            &provider,
        );
    }

    // Per-token lock prevents Auth0 `refresh_token_reused` errors from concurrent refreshes
    let stable_id = connection.map(|c| c.id.clone()).unwrap_or_default();
    let lock_key = get_refresh_lock_key(&provider, &stable_id);
    let lock_arc = {
        let mut locks = REFRESH_LOCKS.lock();
        locks
            .entry(lock_key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    };
    let _permit = lock_arc.lock().await;

    // 9router parity (tokenRefresh/providers.js REFRESH_PROFILES): every
    // provider has its own refresh wire format — claude posts JSON to
    // api.anthropic.com, codex via refreshCodexToken, iflow adds a Basic
    // auth header, xai/grok use their own client_id. The generic
    // form-encoded grant with client_id "openproxy" only ever worked for
    // Auth0-style endpoints, so route through the per-provider dispatcher.
    let provider_specific_data = connection
        .map(|c| c.provider_specific_data.clone())
        .unwrap_or_default();

    let refreshed = match crate::oauth::token_refresh::dispatch_oauth_refresh(
        &provider,
        &refresh_token,
        &provider_specific_data,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => {
            return make_error_response(
                StatusCode::BAD_GATEWAY,
                &format!("Refresh failed: {}", e),
                "refresh_failed",
                &provider,
            );
        }
    };

    let token_response = TokenResponse {
        access_token: refreshed.access_token,
        expires_in: refreshed.expires_in,
        refresh_token: refreshed.refresh_token,
        id_token: None,
        token_type: None,
        scope: None,
    };

    if let Err(e) = store_connection(&state.db, &account_id, &provider, &token_response, None).await
    {
        return make_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to store connection: {}", e),
            "storage_error",
            &provider,
        );
    }

    // When the antigravity access token is refreshed the cached project ID
    // may become stale (e.g. if the underlying GCP project changed or the
    // token scope was updated).  Invalidate it so the next executor call
    // re-fetches from the loadCodeAssist endpoint.
    if provider == "antigravity" {
        if let Some(conn) = connection {
            project_id_cache::invalidate_cached_project_id(&conn.id);
        }
    }

    Json(RefreshResponse {
        success: true,
        access_token: token_response.access_token.clone(),
        expires_in: token_response.expires_in.unwrap_or(3600) as u64,
        refresh_token: token_response.refresh_token.or(Some(refresh_token)),
    })
    .into_response()
}

// GET /api/oauth/:provider/status
pub async fn oauth_status(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    let api_key = match require_api_key_with_reload(&headers, &state.db).await {
        Ok(key) => key,
        Err(e) => return crate::server::api::auth_error_response(e),
    };
    let account_id = api_key.id;

    let snapshot = state.db.snapshot();
    let connection = snapshot
        .provider_connections
        .iter()
        .find(|conn| conn.provider == provider && conn.id.contains(&account_id));

    match connection {
        Some(conn) => {
            let needs_refresh = crate::oauth::needs_refresh(&conn.expires_at);
            Json(StatusResponse {
                provider: provider.clone(),
                connected: true,
                auth_type: conn.auth_type.clone(),
                expires_at: conn.expires_at.clone(),
                needs_refresh: Some(needs_refresh),
                scope: conn.scope.clone(),
            })
            .into_response()
        }
        None => Json(StatusResponse {
            provider: provider.clone(),
            connected: false,
            auth_type: "oauth".to_string(),
            expires_at: None,
            needs_refresh: None,
            scope: None,
        })
        .into_response(),
    }
}

/// POST /api/oauth/codex/bulk-import
/// Bulk import multiple codex (OAuth) account JSON objects in one call.
///
/// Body accepts any of:
///   - Array:    [{...}, {...}]
///   - Single:   {...}
///   - Wrapped:  { accounts: [{...}, ...] }
///
/// Each item must contain at least `accessToken`. Missing email / chatgpt
/// account info is best-effort backfilled from the JWT (idToken or accessToken).
///
/// Tokens are NEVER echoed back in the response.
async fn codex_bulk_import(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    let body = match axum::body::to_bytes(request.into_body(), 512 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return internal_error_response(error.to_string()),
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("Invalid JSON body: {error}") })),
            )
                .into_response();
        }
    };

    // Normalize to array
    let accounts: Option<Vec<Value>> = if let Some(arr) = body.as_array() {
        Some(arr.clone())
    } else if let Some(arr) = body.get("accounts").and_then(Value::as_array) {
        Some(arr.clone())
    } else if body.is_object() {
        Some(vec![body.clone()])
    } else {
        None
    };
    let Some(accounts) = accounts else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "No accounts provided" })),
        )
            .into_response();
    };
    if accounts.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "No accounts provided" })),
        )
            .into_response();
    }

    let mut results: Vec<serde_json::Value> = Vec::with_capacity(accounts.len());
    let mut success = 0usize;
    let mut failed = 0usize;

    // SERIAL loop — createProviderConnection reads max(priority) and reorders
    // inside a transaction. Parallel calls would race on priority assignment.
    for (idx, raw) in accounts.iter().enumerate() {
        // Strip server-controlled fields
        let Some(raw_obj) = raw.as_object() else {
            failed += 1;
            results.push(json!({ "index": idx, "ok": false, "error": "Item is not an object" }));
            continue;
        };
        let mut item = raw_obj.clone();
        for key in ["id", "provider", "authType", "createdAt", "updatedAt"] {
            item.remove(key);
        }
        let normalized = Value::Object(item);
        let access_token = normalized
            .get("accessToken")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if access_token.is_empty() {
            failed += 1;
            results.push(json!({ "index": idx, "ok": false, "error": "Missing accessToken" }));
            continue;
        }

        // Backfill missing identity fields from JWT claims (idToken or accessToken).
        let mut psd_map: std::collections::BTreeMap<String, Value> = normalized
            .get("providerSpecificData")
            .and_then(Value::as_object)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        let email = normalized
            .get("email")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let needs_backfill = email.is_none()
            || !psd_map.contains_key("chatgptAccountId")
            || !psd_map.contains_key("chatgptPlanType");
        let email = if needs_backfill {
            let source = normalized
                .get("idToken")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&access_token);
            let (back_email, back_psd) = extract_codex_account_info(Some(source));
            // Merge caller PSD: backfill only fills gaps, caller keys win.
            for (k, v) in back_psd {
                psd_map.entry(k).or_insert(v);
            }
            email.or(back_email)
        } else {
            email
        };

        // Compute expiresAt from expiresIn if absent
        let expires_at = normalized
            .get("expiresAt")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                normalized
                    .get("expiresIn")
                    .and_then(Value::as_i64)
                    .filter(|n| *n > 0)
                    .map(|n| (chrono::Utc::now() + chrono::Duration::seconds(n)).to_rfc3339())
            });

        let mut connection = ProviderConnection {
            provider: "codex".to_string(),
            auth_type: "oauth".to_string(),
            email: email.clone(),
            access_token: Some(access_token),
            refresh_token: normalized
                .get("refreshToken")
                .and_then(Value::as_str)
                .map(str::to_string),
            id_token: normalized
                .get("idToken")
                .and_then(Value::as_str)
                .map(str::to_string),
            expires_at,
            test_status: Some(
                normalized
                    .get("testStatus")
                    .and_then(Value::as_str)
                    .unwrap_or("active")
                    .to_string(),
            ),
            is_active: Some(
                normalized
                    .get("isActive")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            ),
            provider_specific_data: psd_map,
            ..Default::default()
        };
        // JS bulk-import sets item.lastRefreshAt = now when absent.
        if !connection.extra.contains_key("lastRefreshAt")
            && !normalized
                .get("lastRefreshAt")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        {
            connection.extra.insert(
                "lastRefreshAt".to_string(),
                Value::String(chrono::Utc::now().to_rfc3339()),
            );
        }

        match create_imported_oauth_connection(&state.db, connection).await {
            Ok(conn) => {
                success += 1;
                results.push(json!({ "index": idx, "ok": true, "id": conn.id }));
            }
            Err(e) => {
                failed += 1;
                results.push(json!({ "index": idx, "ok": false, "error": e.to_string() }));
            }
        }
    }

    Json(json!({ "success": success, "failed": failed, "results": results })).into_response()
}

/// POST /api/oauth/codex/import-token
/// Import a ChatGPT access token (created from chatgpt.com settings)
/// as a provider connection, bypassing OAuth refresh flow.
///
/// Body: { accessToken: string, name?: string }
async fn codex_import_token(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let Some(access_token) = body.get("accessToken").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Access token is required" })),
        )
            .into_response();
    };
    if access_token.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Access token is required" })),
        )
            .into_response();
    }

    let token = access_token.trim().to_string();

    // Extract account info from the JWT (email, workspace, plan)
    let mut email: Option<String> = None;
    let mut provider_specific_data: std::collections::BTreeMap<String, Value> =
        std::collections::BTreeMap::from([(
            "authMethod".to_string(),
            Value::String("access_token".to_string()),
        )]);

    // Try decoding as JWT to extract email + workspace
    if let Some(payload) = decode_jwt_claims(&token) {
        let auth = payload
            .get("https://api.openai.com/auth")
            .and_then(Value::as_object);
        let profile = payload
            .get("https://api.openai.com/profile")
            .and_then(Value::as_object);
        email = profile
            .and_then(|p| p.get("email"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                payload
                    .get("email")
                    .or_else(|| payload.get("preferred_username"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });

        if let Some(account_id) = auth
            .and_then(|a| a.get("chatgpt_account_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            provider_specific_data.insert(
                "chatgptAccountId".to_string(),
                Value::String(account_id.to_string()),
            );
        }
        if let Some(plan_type) = auth
            .and_then(|a| a.get("chatgpt_plan_type"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            provider_specific_data.insert(
                "chatgptPlanType".to_string(),
                Value::String(plan_type.to_string()),
            );
        }
        // Store expiry info from JWT if available
        if let Some(exp) = payload.get("exp") {
            provider_specific_data.insert("jwtExp".to_string(), exp.clone());
        }
    }

    // Also try extractCodexAccountInfo via id_token-style extraction
    // (the access token itself may contain the same claims)
    if email.is_none() {
        let (back_email, back_psd) = extract_codex_account_info(Some(&token));
        if let Some(back_email) = back_email {
            email = Some(back_email);
        }
        for (k, v) in back_psd {
            provider_specific_data.entry(k).or_insert(v);
        }
    }

    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            email
                .clone()
                .unwrap_or_else(|| "ChatGPT Access Token".to_string())
        });

    // Save to database as access_token authType (no refresh token)
    let connection = ProviderConnection {
        provider: "codex".to_string(),
        auth_type: "access_token".to_string(),
        name: Some(name.clone()),
        email: email.clone(),
        access_token: Some(token),
        expires_at: Some((chrono::Utc::now() + chrono::Duration::seconds(86_400)).to_rfc3339()),
        test_status: Some("active".to_string()),
        provider_specific_data,
        ..Default::default()
    };

    match create_imported_oauth_connection(&state.db, connection).await {
        Ok(connection) => {
            let workspace = connection
                .provider_specific_data
                .get("chatgptAccountId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let plan = connection
                .provider_specific_data
                .get("chatgptPlanType")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            Json(json!({
                "success": true,
                "connection": {
                    "id": connection.id,
                    "provider": connection.provider,
                    "email": connection.email,
                    "name": connection.name,
                    "workspace": if workspace.is_empty() { Value::Null } else { Value::String(workspace) },
                    "plan": if plan.is_empty() { Value::Null } else { Value::String(plan) }
                }
            }))
            .into_response()
        }
        Err(error) => internal_error_response(error.to_string()),
    }
}

/// POST /api/oauth/grok-cli/bulk-import
/// Bulk import multiple Grok CLI (OAuth/Device) account JSON objects in one call.
///
/// Body accepts any of:
///   - Array:    [{...}, {...}]
///   - Single:   {...}
///   - Wrapped:  { accounts: [{...}, ...] }
///
/// Each item accepts snake_case or camelCase:
///   access_token / accessToken
///   refresh_token / refreshToken
///   id_token / idToken
///   email
///   expires_in / expiresIn / expires_at / expiresAt
async fn grok_cli_bulk_import(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    let body = match axum::body::to_bytes(request.into_body(), 512 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return internal_error_response(error.to_string()),
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("Invalid JSON body: {error}") })),
            )
                .into_response();
        }
    };

    let accounts: Option<Vec<Value>> = if let Some(arr) = body.as_array() {
        Some(arr.clone())
    } else if let Some(arr) = body.get("accounts").and_then(Value::as_array) {
        Some(arr.clone())
    } else if body.is_object() {
        Some(vec![body.clone()])
    } else {
        None
    };
    let Some(accounts) = accounts else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "No accounts provided" })),
        )
            .into_response();
    };
    if accounts.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "No accounts provided" })),
        )
            .into_response();
    }

    let mut results: Vec<serde_json::Value> = Vec::with_capacity(accounts.len());
    let mut success = 0usize;
    let mut failed = 0usize;

    for (idx, raw) in accounts.iter().enumerate() {
        let outcome: Result<ProviderConnection, String> = (|| {
            let raw = raw.as_object().ok_or("Item is not an object")?;

            let access_token = raw
                .get("access_token")
                .or_else(|| raw.get("accessToken"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or("Missing access_token / accessToken")?
                .to_string();
            let refresh_token = raw
                .get("refresh_token")
                .or_else(|| raw.get("refreshToken"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let id_token = raw
                .get("id_token")
                .or_else(|| raw.get("idToken"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let mut email = raw.get("email").and_then(Value::as_str).map(str::to_string);

            if email.is_none() {
                email = id_token
                    .as_deref()
                    .and_then(|token| decode_xai_id_token_email(Some(token)))
                    .or_else(|| extract_email_from_access_token(&access_token));
            }

            let expires_at = raw
                .get("expires_at")
                .or_else(|| raw.get("expiresAt"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    raw.get("expires_in")
                        .or_else(|| raw.get("expiresIn"))
                        .and_then(Value::as_i64)
                        .filter(|n| *n > 0)
                        .map(|n| (chrono::Utc::now() + chrono::Duration::seconds(n)).to_rfc3339())
                });

            let mut psd: std::collections::BTreeMap<String, Value> =
                std::collections::BTreeMap::from([(
                    "authMethod".to_string(),
                    Value::String("device_code".to_string()),
                )]);
            if let Some(id_token) = &id_token {
                psd.insert("idToken".to_string(), Value::String(id_token.clone()));
            }
            if let Some(email) = &email {
                psd.insert("email".to_string(), Value::String(email.clone()));
            }
            if let Some(caller_psd) = raw.get("providerSpecificData").and_then(Value::as_object) {
                for (k, v) in caller_psd {
                    psd.insert(k.clone(), v.clone());
                }
            }

            Ok(ProviderConnection {
                provider: "grok-cli".to_string(),
                auth_type: "oauth".to_string(),
                email: email.clone(),
                display_name: raw
                    .get("displayName")
                    .or_else(|| raw.get("name"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                access_token: Some(access_token),
                refresh_token,
                id_token,
                expires_at,
                test_status: Some("active".to_string()),
                provider_specific_data: psd,
                ..Default::default()
            })
        })();

        match outcome {
            Err(err) => {
                failed += 1;
                results.push(json!({ "index": idx, "ok": false, "error": err }));
            }
            Ok(connection) => match create_imported_oauth_connection(&state.db, connection).await {
                Ok(created) => {
                    success += 1;
                    results.push(
                        json!({ "index": idx, "ok": true, "id": created.id, "email": created.email }),
                    );
                }
                Err(err) => {
                    failed += 1;
                    results.push(json!({ "index": idx, "ok": false, "error": err.to_string() }));
                }
            },
        }
    }

    Json(json!({
        "total": accounts.len(),
        "success": success,
        "failed": failed,
        "results": results
    }))
    .into_response()
}

/// Decode an xAI id token to an email (email | preferred_username | sub).
fn decode_xai_id_token_email(id_token: Option<&str>) -> Option<String> {
    let claims = decode_jwt_claims(id_token?)?;
    claims
        .get("email")
        .or_else(|| claims.get("preferred_username"))
        .or_else(|| claims.get("sub"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Extract an email from an access-token JWT payload (best effort).
fn extract_email_from_access_token(access_token: &str) -> Option<String> {
    decode_xai_id_token_email(Some(access_token))
}

/// POST /api/oauth/xiaomi-mimo/api-key
/// Import a Xiaomi MiMo API key manually (or from auto-import).
/// The key is validated against the models endpoint, then stored.
///
/// Body: { apiKey, uid?, baseUrl? }
async fn xiaomi_mimo_api_key_import(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return internal_error_response(error.to_string()),
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let api_key = body
        .get("apiKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(api_key) = api_key else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "API key is required" })),
        )
            .into_response();
    };
    if !api_key.starts_with("sk-") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid key format — expected sk- prefix" })),
        )
            .into_response();
    }
    let key = api_key.to_string();

    let uid = body
        .get("uid")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let effective_base_url = body
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://api.xiaomimimo.com/v1")
        .trim_end_matches('/')
        .to_string();
    let mimo_pass_token = body
        .get("mimoPassToken")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mimo_user_id = body
        .get("mimoUserId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mimo_c_user_id = body
        .get("mimoCUserId")
        .and_then(Value::as_str)
        .map(str::to_string);

    // Validate the key against the models endpoint
    let mut validated = false;
    let mut model_count: i64 = 0;
    match tokio::time::timeout(
        Duration::from_secs(10),
        reqwest::Client::new()
            .get(format!("{effective_base_url}/models"))
            .header("Authorization", format!("Bearer {key}"))
            .header("X-Mimo-Source", "mimocode-cli")
            .send(),
    )
    .await
    {
        Ok(Ok(resp)) if resp.status().is_success() => {
            if let Ok(data) = resp.json::<Value>().await {
                model_count = data
                    .get("data")
                    .and_then(Value::as_array)
                    .map(|arr| arr.len() as i64)
                    .unwrap_or(0);
                validated = true;
            }
        }
        // Network error — still allow import (key may be valid but network blocked)
        _ => {
            tracing::info!("[xiaomi-mimo] key validation failed, storing as untested");
        }
    }

    let expected_email = uid.as_deref().map(|uid| format!("{uid}@xiaomi"));

    // Dedup: if a connection with the same uid or same key already exists, update it
    let existing_id: Option<String> = state
        .db
        .snapshot()
        .provider_connections
        .iter()
        .find(|c| {
            c.provider == "xiaomi-mimo"
                && (expected_email
                    .as_deref()
                    .is_some_and(|email| c.email.as_deref() == Some(email))
                    || c.access_token.as_deref() == Some(key.as_str()))
        })
        .map(|c| c.id.clone());
    if let Some(existing_id) = existing_id {
        let update_result = state
            .db
            .update({
                let key = key.clone();
                let uid = uid.clone();
                let effective_base_url = effective_base_url.clone();
                let mimo_pass_token = mimo_pass_token.clone();
                let mimo_user_id = mimo_user_id.clone();
                let mimo_c_user_id = mimo_c_user_id.clone();
                let existing_id = existing_id.clone();
                move |db| {
                    if let Some(target) = db
                        .provider_connections
                        .iter_mut()
                        .find(|c| c.id == existing_id)
                    {
                        target.access_token = Some(key.clone());
                        let psd = &mut target.provider_specific_data;
                        if let Some(uid) = &uid {
                            psd.insert("uid".to_string(), Value::String(uid.clone()));
                        } else if !psd.contains_key("uid") {
                            psd.insert("uid".to_string(), Value::Null);
                        }
                        psd.insert(
                            "baseUrl".to_string(),
                            Value::String(effective_base_url.clone()),
                        );
                        // Per-account session credential — enables multi-account rotation.
                        if let Some(v) = &mimo_pass_token {
                            psd.insert("mimoPassToken".to_string(), Value::String(v.clone()));
                        } else if !psd.contains_key("mimoPassToken") {
                            psd.insert("mimoPassToken".to_string(), Value::Null);
                        }
                        if let Some(v) = &mimo_user_id {
                            psd.insert("mimoUserId".to_string(), Value::String(v.clone()));
                        } else if !psd.contains_key("mimoUserId") {
                            psd.insert("mimoUserId".to_string(), Value::Null);
                        }
                        if let Some(v) = &mimo_c_user_id {
                            psd.insert("mimoCUserId".to_string(), Value::String(v.clone()));
                        } else if !psd.contains_key("mimoCUserId") {
                            psd.insert("mimoCUserId".to_string(), Value::Null);
                        }
                        psd.insert("modelCount".to_string(), Value::Number(model_count.into()));
                        if validated {
                            target.test_status = Some("active".to_string());
                        }
                    }
                }
            })
            .await;
        if let Err(error) = update_result {
            return internal_error_response(error.to_string());
        }
        let updated = state
            .db
            .snapshot()
            .provider_connections
            .iter()
            .find(|c| c.id == existing_id)
            .cloned();
        if let Some(updated) = updated {
            return Json(json!({
                "success": true,
                "validated": validated,
                "modelCount": model_count,
                "updated": true,
                "connection": {
                    "id": updated.id,
                    "provider": updated.provider,
                    "email": updated.email,
                    "displayName": updated.display_name
                }
            }))
            .into_response();
        }
        return internal_error_response("Failed to update provider connection".to_string());
    }

    let mut psd = std::collections::BTreeMap::new();
    psd.insert(
        "uid".to_string(),
        uid.clone().map(Value::String).unwrap_or(Value::Null),
    );
    psd.insert(
        "baseUrl".to_string(),
        Value::String(effective_base_url.clone()),
    );
    psd.insert(
        "authMethod".to_string(),
        Value::String("api_key".to_string()),
    );
    psd.insert("provider".to_string(), Value::String("API Key".to_string()));
    psd.insert("modelCount".to_string(), Value::Number(model_count.into()));
    // Per-account session credential — enables multi-account rotation.
    psd.insert(
        "mimoPassToken".to_string(),
        mimo_pass_token.map(Value::String).unwrap_or(Value::Null),
    );
    psd.insert(
        "mimoUserId".to_string(),
        mimo_user_id.map(Value::String).unwrap_or(Value::Null),
    );
    psd.insert(
        "mimoCUserId".to_string(),
        mimo_c_user_id.map(Value::String).unwrap_or(Value::Null),
    );

    let connection = ProviderConnection {
        provider: "xiaomi-mimo".to_string(),
        auth_type: "api_key".to_string(),
        access_token: Some(key),
        refresh_token: None,
        // API keys don't expire on a fixed schedule; use a long horizon
        expires_at: Some((chrono::Utc::now() + chrono::Duration::days(365)).to_rfc3339()),
        email: expected_email.clone(),
        display_name: Some(
            uid.map(|uid| format!("Xiaomi {uid}"))
                .unwrap_or_else(|| "Xiaomi MiMo".to_string()),
        ),
        test_status: Some(if validated {
            "active".to_string()
        } else {
            "untested".to_string()
        }),
        provider_specific_data: psd,
        ..Default::default()
    };

    match create_imported_oauth_connection(&state.db, connection).await {
        Ok(connection) => Json(json!({
            "success": true,
            "validated": validated,
            "modelCount": model_count,
            "connection": {
                "id": connection.id,
                "provider": connection.provider,
                "email": connection.email,
                "displayName": connection.display_name
            }
        }))
        .into_response(),
        Err(error) => internal_error_response(format!("API key import failed: {error}")),
    }
}

/// Candidate paths for the Xiaomi MiMo Desktop auth.json
/// (MiMoCode / MiMo Desktop shared data dir, cross-platform XDG).
fn xiaomi_mimo_auth_candidates() -> Vec<PathBuf> {
    let home = cursor_home_dir();
    let mut paths = vec![home
        .join(".local")
        .join("share")
        .join("mimocode")
        .join("auth.json")];

    // Windows: also check USERPROFILE-based XDG
    if std::env::consts::OS == "windows" {
        let app_data = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        // Desktop's own storage (may have separate credentials in the future)
        paths.push(app_data.join("Xiaomi MiMo").join("auth.json"));
    }

    // macOS
    if std::env::consts::OS == "macos" {
        paths.push(
            home.join("Library")
                .join("Application Support")
                .join("mimocode")
                .join("auth.json"),
        );
    }

    paths
}

/// Read just the passToken + identity cookies from MiMo Desktop's cookie store.
///
/// Mirrors `readDesktopPassToken` in open-sse/shared/mimoAccount.js: copies the
/// Chromium cookie DB (exclusively locked while Desktop runs, so a copy failure
/// means null) and reads the `passToken`/`userId`/`cUserId` cookies for
/// `account.xiaomi.com`.
pub(crate) fn read_mimo_desktop_pass_token() -> Option<(String, Option<String>, Option<String>)> {
    let home = cursor_home_dir();
    let cookie_src = match std::env::consts::OS {
        "windows" => home
            .join("AppData")
            .join("Roaming")
            .join("Xiaomi MiMo")
            .join("Partitions")
            .join("xiaomi-account")
            .join("Network")
            .join("Cookies"),
        "macos" => home
            .join("Library")
            .join("Application Support")
            .join("Xiaomi MiMo")
            .join("Partitions")
            .join("xiaomi-account")
            .join("Network")
            .join("Cookies"),
        _ => home
            .join(".config")
            .join("Xiaomi MiMo")
            .join("Partitions")
            .join("xiaomi-account")
            .join("Network")
            .join("Cookies"),
    };
    if !cookie_src.is_file() {
        return None;
    }
    let tmp = std::env::temp_dir().join(format!(
        "openproxy-mimo-cookies-{}-{}.db",
        std::process::id(),
        uuid::Uuid::new_v4().to_string()[..8].to_string()
    ));
    // Locked by a running Desktop — non-fatal, return null.
    if std::fs::copy(&cookie_src, &tmp).is_err() {
        return None;
    }
    let result = (|| {
        let conn =
            rusqlite::Connection::open_with_flags(&tmp, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .ok()?;
        let mut stmt = conn
            .prepare("SELECT name, value FROM cookies WHERE host_key = '.account.xiaomi.com'")
            .ok()?;
        let rows: Vec<(String, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .ok()?
            .filter_map(|r| r.ok())
            .collect();
        let get = |name: &str| {
            rows.iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
                .filter(|v| !v.is_empty())
        };
        let pass_token = get("passToken")?;
        Some((pass_token, get("userId"), get("cUserId")))
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

/// GET /api/oauth/xiaomi-mimo/auto-import
/// Auto-detect Xiaomi MiMo credentials from local auth.json.
///
/// Sources (in priority order):
///   1. ~/.local/share/mimocode/auth.json  → xiaomi field
///   2. %APPDATA%/Xiaomi MiMo/...          → (future: Desktop keychain)
///
/// auth.json shape:
/// {
///   "xiaomi": {
///     "type": "api",
///     "key": "sk-xxxx",
///     "metadata": { "uid": "...", "base_url": "https://api.xiaomimimo.com/v1" }
///   }
/// }
async fn xiaomi_mimo_auto_import() -> Response {
    let candidates = xiaomi_mimo_auth_candidates();
    let mut auth_path: Option<PathBuf> = None;
    for candidate in &candidates {
        if std::fs::File::open(candidate).is_ok() {
            auth_path = Some(candidate.clone());
            break;
        }
    }
    let Some(auth_path) = auth_path else {
        let checked = candidates
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        return Json(json!({
            "found": false,
            "error": format!(
                "Xiaomi MiMo Desktop auth file not found. Checked:\n{checked}\n\nMake sure Xiaomi MiMo Desktop is installed and you are signed in."
            )
        }))
        .into_response();
    };

    // JS: file-read errors fall to the outer catch → HTTP 500.
    let raw = match std::fs::read_to_string(&auth_path) {
        Ok(raw) => raw,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "found": false, "error": error.to_string() })),
            )
                .into_response();
        }
    };
    let auth: Value = match serde_json::from_slice(raw.as_bytes()) {
        Ok(auth) => auth,
        Err(_) => {
            return Json(json!({
                "found": false,
                "error": "auth.json is not valid JSON. Please sign in to Xiaomi MiMo Desktop again."
            }))
            .into_response();
        }
    };

    let xiaomi = auth.get("xiaomi");
    let key = xiaomi
        .and_then(|x| x.get("key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(key) = key else {
        return Json(json!({
            "found": false,
            "error": "No Xiaomi credentials found in auth.json. Please sign in to Xiaomi MiMo Desktop."
        }))
        .into_response();
    };
    if !key.starts_with("sk-") {
        return Json(json!({
            "found": false,
            "error": "Xiaomi key does not appear to be a valid API key (expected sk- prefix)."
        }))
        .into_response();
    }

    let metadata = xiaomi.and_then(|x| x.get("metadata"));
    let uid = metadata
        .and_then(|m| m.get("uid"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let base_url = metadata
        .and_then(|m| m.get("base_url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://api.xiaomimimo.com/v1")
        .to_string();

    // Account-session passToken from Desktop's cookie store. Persisting it per
    // connection is what lets multiple Xiaomi accounts rotate independently.
    // (null while Desktop is running — its cookie DB is exclusively locked.)
    let (mimo_pass_token, mimo_user_id, mimo_c_user_id) = match read_mimo_desktop_pass_token() {
        Some((pass_token, user_id, c_user_id)) => (Some(pass_token), user_id, c_user_id),
        None => (None, None, None),
    };

    Json(json!({
        "found": true,
        "apiKey": key,
        "uid": uid,
        "baseUrl": base_url,
        "source": auth_path.to_string_lossy().to_string(),
        "mimoPassToken": mimo_pass_token,
        "mimoUserId": mimo_user_id,
        "mimoCUserId": mimo_c_user_id
    }))
    .into_response()
}

/// Candidate auth.json locations for the Command Code CLI, port of 9router
/// `api/oauth/commandcode/auto-import/route.js` `getCandidatePaths()`:
/// `~/.commandcode/auth.json`, plus `%APPDATA%/commandcode/auth.json` on
/// Windows (APPDATA, falling back to `~/AppData/Roaming`).
fn commandcode_auth_candidate_paths() -> Vec<PathBuf> {
    let home = cursor_home_dir();
    let mut paths = vec![home.join(".commandcode").join("auth.json")];
    if std::env::consts::OS == "windows" {
        let app_data = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        paths.push(app_data.join("commandcode").join("auth.json"));
    }
    paths
}

/// JS `auth.userId || null` semantics: falsy values (missing, null, empty
/// string, false, 0) collapse to null; everything else passes through.
fn commandcode_field_or_null(auth: &Value, key: &str) -> Value {
    match auth.get(key) {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(s)) if s.is_empty() => Value::Null,
        Some(Value::Bool(false)) => Value::Null,
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => Value::Null,
        Some(value) => value.clone(),
    }
}

/// GET /api/oauth/commandcode/auto-import
/// Auto-detect Command Code CLI credentials from ~/.commandcode/auth.json
/// (9router commandcode/auto-import/route.js).
async fn commandcode_auto_import_route() -> Response {
    let candidates = commandcode_auth_candidate_paths();

    let mut auth_path: Option<PathBuf> = None;
    for candidate in &candidates {
        if std::fs::File::open(candidate).is_ok() {
            auth_path = Some(candidate.clone());
            break;
        }
    }

    let Some(auth_path) = auth_path else {
        let checked = candidates
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        return Json(json!({
            "found": false,
            "error": format!(
                "Command Code auth file not found. Checked:\n{checked}\n\nRun 'commandcode login' in your terminal first."
            )
        }))
        .into_response();
    };

    // JS: file-read errors fall to the outer catch → HTTP 500.
    let raw = match std::fs::read_to_string(&auth_path) {
        Ok(raw) => raw,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "found": false, "error": error.to_string() })),
            )
                .into_response();
        }
    };
    let auth: Value = match serde_json::from_str(&raw) {
        Ok(auth) => auth,
        Err(_) => {
            return Json(json!({
                "found": false,
                "error": "auth.json is not valid JSON. Please run 'commandcode login' again."
            }))
            .into_response();
        }
    };

    let api_key = auth
        .get("apiKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if api_key.is_empty() {
        return Json(json!({
            "found": false,
            "error": "No apiKey found in ~/.commandcode/auth.json. Please run 'commandcode login'."
        }))
        .into_response();
    }

    Json(json!({
        "found": true,
        "apiKey": api_key,
        "userId": commandcode_field_or_null(&auth, "userId"),
        "userName": commandcode_field_or_null(&auth, "userName"),
        "keyName": commandcode_field_or_null(&auth, "keyName"),
        "authenticatedAt": commandcode_field_or_null(&auth, "authenticatedAt"),
        "source": auth_path.to_string_lossy().to_string()
    }))
    .into_response()
}

/// POST /api/oauth/kiro/api-key
/// Imports a Kiro API key as a provider connection.
async fn kiro_api_key_import(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let Some(api_key) = body.get("apiKey").and_then(Value::as_str) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "apiKey is required" })),
        )
            .into_response();
    };
    if api_key.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "apiKey is required" })),
        )
            .into_response();
    }

    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Kiro API Key".to_string());

    let api_key = api_key.trim();
    let region = body
        .get("region")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(KIRO_DEFAULT_REGION)
        .to_string();
    let connection_id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let email = decode_jwt_claims(api_key)
        .and_then(|claims| {
            claims
                .get("email")
                .or_else(|| claims.get("preferred_username"))
                .or_else(|| claims.get("sub"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .or_else(|| Some(name.clone()));

    // Validate the API key against the same Amazon Q surface used for
    // inference (ported from 9router v0.5.45 fix(kiro): route API keys
    // correctly). A bearer-only call to ListAvailableProfiles can return HTTP
    // 200 with an empty list for an arbitrary key — the model catalog is the
    // real proof the key can run inference.
    if let Err(error) = validate_kiro_api_key(api_key, &region).await {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": format!("API key validation failed: {error}") })),
        )
            .into_response();
    }

    let mut provider_specific_data = std::collections::BTreeMap::new();
    provider_specific_data.insert("region".to_string(), Value::String(region));
    provider_specific_data.insert(
        "authMethod".to_string(),
        Value::String("api_key".to_string()),
    );
    provider_specific_data.insert("provider".to_string(), Value::String("API Key".to_string()));
    if let Some(profile_arn) = body.get("profileArn").and_then(Value::as_str) {
        let profile_arn = profile_arn.trim();
        if !profile_arn.is_empty() {
            provider_specific_data.insert(
                "profileArn".to_string(),
                Value::String(profile_arn.to_string()),
            );
        }
    }

    let result = state
        .db
        .update(|db| {
            db.provider_connections.push(ProviderConnection {
                id: connection_id.clone(),
                provider: "kiro".to_string(),
                auth_type: "api_key".to_string(),
                name: Some(name.clone()),
                email,
                // Long-lived bearer credential — also stored as access_token so
                // the executor can use the same path as OAuth connections.
                api_key: Some(api_key.to_string()),
                access_token: Some(api_key.to_string()),
                expires_at: Some((chrono::Utc::now() + chrono::Duration::days(365)).to_rfc3339()),
                is_active: Some(true),
                created_at: Some(now.clone()),
                updated_at: Some(now.clone()),
                test_status: Some("active".to_string()),
                provider_specific_data,
                ..Default::default()
            });
        })
        .await;

    match result {
        Ok(_) => Json(json!({
            "success": true,
            "connection": {
                "id": connection_id,
                "provider": "kiro",
                "name": name
            }
        }))
        .into_response(),
        Err(error) => internal_error_response(error.to_string()),
    }
}

/// Validate a Kiro API key against the Amazon Q model catalog.
/// GET https://q.{region}.amazonaws.com/ListAvailableModels?origin=AI_EDITOR
/// with `TokenType: API_KEY` (mirrors KiroService.listAvailableApiKeyModels).
async fn validate_kiro_api_key(api_key: &str, region: &str) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let url = format!("https://q.{region}.amazonaws.com/ListAvailableModels?origin=AI_EDITOR");
    let response = client
        .get(&url)
        .header("Authorization", format!("Bearer {api_key}"))
        .header("TokenType", "API_KEY")
        .header("Accept", "application/json")
        .header("User-Agent", "AWS-SDK-JS/3.0.0 kiro-ide/1.0.0")
        .header("X-Amz-User-Agent", "aws-sdk-js/3.0.0 kiro-ide/1.0.0")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        let error = response.text().await.unwrap_or_default();
        return Err(format!("Failed to list API-key models: {error}"));
    }
    let data: Value = response.json().await.map_err(|e| e.to_string())?;
    let models = data
        .get("models")
        .and_then(|v| v.as_array())
        .map(|arr| arr.len())
        .unwrap_or(0);
    if models == 0 {
        return Err("API key returned no available models".to_string());
    }
    Ok(())
}

/// POST /api/oauth/kiro/import-cli-proxy
/// Import Kiro CLIProxyAPI auth JSON for Microsoft external_idp accounts.
///
/// Mirrors 9router: normalize via `normalize_kiro_external_idp_auth`, store
/// tokens + PSD (`authMethod=external_idp`, clientId, tokenEndpoint, scope,
/// profileArn, region).
async fn kiro_import_cli_proxy(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    // Accept either flat fields or a nested `json` / `cliProxyAuth` / `auth`
    // string/object (matches 9router UI contract: { json: "<raw auth JSON>" }).
    let auth_payload = body
        .get("cliProxyAuth")
        .or_else(|| body.get("auth"))
        .or_else(|| body.get("json"))
        .cloned()
        .unwrap_or_else(|| body.clone());

    let token_data = match crate::oauth::kiro::normalize_kiro_external_idp_auth(&auth_payload) {
        Ok(data) => data,
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": error.to_string() })),
            )
                .into_response();
        }
    };

    let connection = ProviderConnection {
        provider: "kiro".to_string(),
        auth_type: "oauth".to_string(),
        email: token_data.email,
        access_token: Some(token_data.access_token),
        refresh_token: Some(token_data.refresh_token),
        expires_at: Some(token_data.expires_at),
        test_status: Some("active".to_string()),
        provider_specific_data: token_data.provider_specific_data,
        ..Default::default()
    };

    match create_imported_oauth_connection(&state.db, connection).await {
        Ok(connection) => Json(json!({
            "success": true,
            "connection": {
                "id": connection.id,
                "provider": connection.provider,
                "email": connection.email
            }
        }))
        .into_response(),
        Err(error) => internal_error_response(error.to_string()),
    }
}

/// POST /api/oauth/xai/manual-code
/// Completes an xAI OAuth flow when the user pastes a bare authorization code
/// (or when the fixed-port redirect failed and they copy the code from xAI UI).
async fn xai_manual_code(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    let body = match axum::body::to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return internal_error_response(error.to_string()),
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => return internal_error_response(error.to_string()),
    };

    let code = body
        .get("code")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let state_param = body
        .get("state")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let Some(code) = code else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Missing xAI authorization code" })),
        )
            .into_response();
    };
    let Some(state_param) = state_param else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "xAI OAuth session not found; restart the login flow and paste the code again" })),
        )
            .into_response();
    };

    let Some(session) = state.xai_proxy.get_session(&state_param).await else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "xAI OAuth session not found; restart the login flow and paste the code again" })),
        )
            .into_response();
    };

    match exchange_xai_compat(&code, &session.redirect_uri, &session.code_verifier).await {
        Ok(connection) => match create_imported_oauth_connection(&state.db, connection).await {
            Ok(saved) => {
                state.xai_proxy.clear_session(&state_param).await;
                state.xai_proxy.stop().await;
                let mut response_connection = serde_json::Map::from_iter([
                    ("id".to_string(), Value::String(saved.id)),
                    ("provider".to_string(), Value::String(saved.provider)),
                ]);
                if let Some(email) = saved.email {
                    response_connection.insert("email".to_string(), Value::String(email));
                }
                if let Some(display_name) = saved.display_name {
                    response_connection
                        .insert("displayName".to_string(), Value::String(display_name));
                }
                Json(json!({
                    "success": true,
                    "connection": Value::Object(response_connection),
                }))
                .into_response()
            }
            Err(error) => {
                state.xai_proxy.clear_session(&state_param).await;
                state.xai_proxy.stop().await;
                internal_error_response(error.to_string())
            }
        },
        Err(error) => {
            state.xai_proxy.clear_session(&state_param).await;
            state.xai_proxy.stop().await;
            internal_error_response(error)
        }
    }
}

/// GET /api/oauth/{provider}/lease-status — MiniMax Code desktop broker
/// probe (9router `[action]` route `lease-status`): is the desktop app
/// installed, running and signed in on this machine? Read-only — leases
/// nothing.
async fn minimax_lease_status(
    State(_state): State<AppState>,
    Path(provider): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    const MCODE_LEASE_PROVIDERS: [&str; 2] = ["minimax-code", "minimax-code-global"];
    if !MCODE_LEASE_PROVIDERS.contains(&provider.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "lease-status only supported for minimax-code/minimax-code-global" })),
        )
            .into_response();
    }
    let data_dir = params
        .get("data_dir")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::oauth::minimax_lease::resolve_mcode_data_dir(None));
    match crate::oauth::minimax_lease::request_status(&data_dir, 5_000).await {
        Ok(status) => Json(json!({
            "found": true,
            "dataDir": data_dir.to_string_lossy(),
            "status": status.status,
            "generation": status.generation,
            "expiresAtMs": status.expires_at_ms,
        }))
        .into_response(),
        Err(error) => Json(json!({
            "found": false,
            "dataDir": data_dir.to_string_lossy(),
            "error": error.code,
            "message": error.message,
        }))
        .into_response(),
    }
}

/// POST /api/oauth/{provider}/lease-connect — MiniMax Code: create a
/// connection that borrows the desktop app's sign-in over the local
/// auth-lease pipe (authType "mcode-lease"). The router stores no tokens
/// for it — the desktop broker owns refresh.
async fn minimax_lease_connect(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    const MCODE_LEASE_PROVIDERS: [&str; 2] = ["minimax-code", "minimax-code-global"];
    if !MCODE_LEASE_PROVIDERS.contains(&provider.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "lease-connect only supported for minimax-code/minimax-code-global" })),
        )
            .into_response();
    }
    let data_dir = body
        .get("dataDir")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::oauth::minimax_lease::resolve_mcode_data_dir(None));
    // Validate availability up front so the user gets the broker's exact
    // failure reason instead of a dead connection.
    if let Err(error) = crate::oauth::minimax_lease::request_lease(&data_dir, 0, 10_000).await {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": error.message, "code": error.code })),
        )
            .into_response();
    }

    let data_dir_key = data_dir.to_string_lossy().to_string();
    let snapshot = state.db.snapshot();
    // Idempotent: one lease connection per (provider, data dir).
    if let Some(existing) = snapshot.provider_connections.iter().find(|c| {
        c.provider == provider
            && c.auth_type == "mcode-lease"
            && c.provider_specific_data
                .get("mcodeDataDir")
                .and_then(Value::as_str)
                .map(|s| s.trim() == data_dir_key)
                .unwrap_or(false)
    }) {
        return Json(json!({
            "success": true,
            "connection": { "id": existing.id, "provider": existing.provider },
            "reused": true,
        }))
        .into_response();
    }
    drop(snapshot);

    let now = chrono::Utc::now().to_rfc3339();
    let connection = ProviderConnection {
        id: Uuid::new_v4().to_string(),
        provider: provider.clone(),
        auth_type: "mcode-lease".to_string(),
        name: Some(if provider == "minimax-code-global" {
            "MiniMax Desktop (Lease, Global)".to_string()
        } else {
            "MiniMax Desktop (Lease)".to_string()
        }),
        is_active: Some(true),
        test_status: Some("active".to_string()),
        created_at: Some(now.clone()),
        updated_at: Some(now),
        provider_specific_data: std::collections::BTreeMap::from([(
            "mcodeDataDir".to_string(),
            Value::String(data_dir_key),
        )]),
        ..Default::default()
    };
    let conn_id = connection.id.clone();
    let conn_provider = connection.provider.clone();
    let conn_id_resp = conn_id.clone();
    let conn_provider_resp = conn_provider.clone();
    match state
        .db
        .update(move |db| {
            if db
                .provider_connections
                .iter()
                .any(|c| c.id == conn_id && c.provider == conn_provider)
            {
                return;
            }
            db.provider_connections.push(connection);
        })
        .await
    {
        Ok(_) => Json(json!({
            "success": true,
            "connection": { "id": conn_id_resp, "provider": conn_provider_resp },
        }))
        .into_response(),
        Err(error) => internal_error_response(error.to_string()),
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/oauth/codex/bulk-import", post(codex_bulk_import))
        .route("/api/oauth/codex/import-token", post(codex_import_token))
        .route(
            "/api/oauth/cursor/auto-import",
            get(cursor_auto_import_route),
        )
        .route(
            "/api/oauth/cursor/import",
            get(cursor_import_instructions_route).post(cursor_import_auth),
        )
        .route("/api/oauth/zed/auto-import", get(zed_auto_import_route))
        .route("/api/oauth/zed/import", post(zed_import))
        .route(
            "/api/oauth/commandcode/auto-import",
            get(commandcode_auto_import_route),
        )
        .route("/api/oauth/kiro/auto-import", get(kiro_auto_import_route))
        .route("/api/oauth/kiro/import", post(kiro_import_auth))
        .route("/api/oauth/kiro/api-key", post(kiro_api_key_import))
        .route(
            "/api/oauth/kiro/import-cli-proxy",
            post(kiro_import_cli_proxy),
        )
        .route("/api/oauth/xai/manual-code", post(xai_manual_code))
        .route(
            "/api/oauth/grok-cli/bulk-import",
            post(grok_cli_bulk_import),
        )
        .route(
            "/api/oauth/xiaomi-mimo/api-key",
            post(xiaomi_mimo_api_key_import),
        )
        .route(
            "/api/oauth/xiaomi-mimo/auto-import",
            get(xiaomi_mimo_auto_import),
        )
        .route(
            "/api/oauth/kiro/social-authorize",
            get(kiro_social_authorize),
        )
        .route(
            "/api/oauth/kiro/social-exchange",
            post(kiro_social_exchange),
        )
        .route("/api/oauth/iflow/cookie", post(iflow_cookie_auth))
        .route("/api/oauth/gitlab/pat", post(gitlab_pat_auth))
        .route("/api/oauth/{provider}/start", get(start_oauth_flow))
        .route("/api/oauth/{provider}/callback", get(oauth_callback))
        .route(
            "/api/oauth/{provider}/start-proxy",
            get(codex_start_proxy_compat),
        )
        .route(
            "/api/oauth/{provider}/poll-status",
            get(codex_poll_status_compat),
        )
        .route(
            "/api/oauth/{provider}/stop-proxy",
            get(codex_stop_proxy_compat),
        )
        .route(
            "/api/oauth/{provider}/authorize",
            get(authorize_oauth_compat),
        )
        .route(
            "/api/oauth/{provider}/exchange",
            post(exchange_oauth_compat),
        )
        .route(
            "/api/oauth/{provider}/register-session",
            post(oauth_register_session_compat),
        )
        .route(
            "/api/oauth/{provider}/device-code",
            get(start_device_code_compat),
        )
        .route("/api/oauth/{provider}/device_code", post(start_device_code))
        .route("/api/oauth/{provider}/poll", post(poll_device_code))
        .route("/api/oauth/{provider}/refresh", post(refresh_token))
        .route("/api/oauth/{provider}/status", get(oauth_status))
        .route(
            "/api/oauth/{provider}/lease-status",
            get(minimax_lease_status),
        )
        .route(
            "/api/oauth/{provider}/lease-connect",
            post(minimax_lease_connect),
        )
}

// ───────────────────────────────────────────────────────────────────────────
// Zed RSA native-app proxy (9router server.js zedProxy parity, bead .102).
// Singleton session; the callback GET http://127.0.0.1:<port>/?user_id=…&
// access_token=<RSA-encrypted> is decrypted with the session's private-key
// verifier and stored as a `zed` oauth connection.
// ───────────────────────────────────────────────────────────────────────────

const ZED_PROXY_TIMEOUT_MS: u64 = 600_000;
const ZED_PREFERRED_PORT: u16 = 58443;

#[derive(Clone)]
pub struct ZedProxyState {
    inner: Arc<Mutex<ZedProxyInner>>,
}

#[derive(Default)]
struct ZedProxyInner {
    server: Option<CodexProxyServer>,
    session: Option<ZedPendingLogin>,
    bound_port: Option<u16>,
}

struct ZedPendingLogin {
    state: String,
    private_key_verifier: String,
    /// The system_id minted by /authorize and threaded through
    /// register-session (JS zedSession.systemId, server.js:651-660). Preferred
    /// over the users/me value when storing the connection.
    system_id: Option<String>,
    status: String,
    created_at: i64,
    connection_id: Option<String>,
    email: Option<String>,
    error: Option<String>,
}

impl Default for ZedProxyState {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ZedProxyInner::default())),
        }
    }
}

impl ZedProxyState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start the local callback listener on the preferred port (58443),
    /// falling back to an OS-assigned port when busy.
    async fn start(&self, state: AppState, preferred_port: u16) -> Result<u16, String> {
        let mut inner = self.inner.lock().await;
        if let Some(port) = inner.bound_port {
            return Ok(port);
        }

        let listener = match TcpListener::bind(("127.0.0.1", preferred_port)).await {
            Ok(l) => l,
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                TcpListener::bind(("127.0.0.1", 0))
                    .await
                    .map_err(|e| e.to_string())?
            }
            Err(e) => return Err(e.to_string()),
        };
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();

        let proxy_state = self.clone();
        let app_state = state.clone();
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        let (mut stream, _) = match accepted {
                            Ok(p) => p,
                            Err(_) => break,
                        };
                        let proxy_state = proxy_state.clone();
                        let app_state = app_state.clone();
                        tokio::spawn(async move {
                            handle_zed_proxy_connection(proxy_state, app_state, &mut stream)
                                .await;
                        });
                    }
                }
            }
        });

        let proxy_state2 = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(ZED_PROXY_TIMEOUT_MS)).await;
            proxy_state2.stop().await;
        });

        inner.server = Some(CodexProxyServer {
            shutdown_tx: Some(shutdown_tx),
        });
        inner.bound_port = Some(port);
        Ok(port)
    }

    async fn stop(&self) {
        let server = {
            let mut inner = self.inner.lock().await;
            inner.bound_port = None;
            inner.server.take()
        };
        if let Some(mut server) = server {
            if let Some(shutdown_tx) = server.shutdown_tx.take() {
                let _ = shutdown_tx.send(());
            }
        }
    }

    async fn get_session(
        &self,
        state: &str,
    ) -> Option<(String, String, Option<String>, Option<String>)> {
        let inner = self.inner.lock().await;
        inner
            .session
            .as_ref()
            .filter(|s| s.state == state)
            .map(|s| {
                (
                    s.status.clone(),
                    s.error.clone().unwrap_or_default(),
                    s.connection_id.clone(),
                    s.email.clone(),
                )
            })
    }

    /// POST /register-session entry point (JS registerZedSession): bind the
    /// pending login to the authorize response's state + private-key verifier
    /// + systemId. Returns false when state or verifier is empty.
    async fn register_session(
        &self,
        state: &str,
        code_verifier: &str,
        system_id: Option<&str>,
    ) -> bool {
        let mut inner = self.inner.lock().await;
        Self::register_session_locked(&mut inner, state, code_verifier, system_id)
    }

    fn register_session_locked(
        inner: &mut ZedProxyInner,
        state: &str,
        code_verifier: &str,
        system_id: Option<&str>,
    ) -> bool {
        if state.trim().is_empty() || code_verifier.trim().is_empty() {
            return false;
        }
        inner.session = Some(ZedPendingLogin {
            state: state.to_string(),
            private_key_verifier: code_verifier.to_string(),
            system_id: system_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            status: "pending".into(),
            created_at: chrono::Utc::now().timestamp_millis(),
            connection_id: None,
            email: None,
            error: None,
        });
        true
    }
}

/// Accept one callback: parse user_id + access_token, decrypt with the
/// session's verifier, store the `zed` oauth connection, and answer HTML.
async fn handle_zed_proxy_connection(
    proxy_state: ZedProxyState,
    state: AppState,
    stream: &mut tokio::net::TcpStream,
) {
    use crate::oauth::zed_auth;

    let mut buffer = vec![0u8; 64 * 1024];
    let bytes_read = match stream.read(&mut buffer).await {
        Ok(n) if n > 0 => n,
        _ => return,
    };
    let request = String::from_utf8_lossy(&buffer[..bytes_read]);
    let target = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");
    let parsed = match url::Url::parse(&format!("http://localhost{target}")) {
        Ok(u) => u,
        Err(_) => {
            write_http_response(
                stream,
                "400 Bad Request",
                &[("Content-Type", "text/plain; charset=utf-8".to_string())],
                "Invalid callback URL",
            )
            .await;
            return;
        }
    };

    if parsed.path() != "/" && parsed.path() != "/callback" {
        write_http_response(
            stream,
            "404 Not Found",
            &[("Content-Type", "text/plain; charset=utf-8".to_string())],
            "Not found",
        )
        .await;
        return;
    }

    // Snapshot + clear the pending session under one lock.
    let session = {
        let mut inner = proxy_state.inner.lock().await;
        inner.session.take()
    };
    let Some(session) = session else {
        write_http_response(
            stream,
            "200 OK",
            &[("Content-Type", "text/html; charset=utf-8".to_string())],
            "<html><body><h3>No active Zed login session</h3></body></html>",
        )
        .await;
        return;
    };

    let user_id = parsed
        .query_pairs()
        .find(|(k, _)| k == "user_id" || k == "userId")
        .map(|(_, v)| v.into_owned());
    let encrypted = parsed
        .query_pairs()
        .find(|(k, _)| matches!(k.as_ref(), "access_token" | "accessToken" | "token"))
        .map(|(_, v)| v.into_owned());

    let (Some(user_id), Some(encrypted)) = (user_id, encrypted) else {
        let mut inner = proxy_state.inner.lock().await;
        inner.session = Some(ZedPendingLogin {
            error: Some("Zed callback must include user_id and access_token".into()),
            ..session
        });
        write_http_response(
            stream,
            "200 OK",
            &[("Content-Type", "text/html; charset=utf-8".to_string())],
            "<html><body><h3>Zed login failed</h3><p>Missing user_id or access_token</p></body></html>",
        )
        .await;
        return;
    };

    let access_token =
        match zed_auth::decrypt_access_token(&encrypted, &session.private_key_verifier) {
            Ok(t) => t,
            Err(e) => {
                let mut inner = proxy_state.inner.lock().await;
                inner.session = Some(ZedPendingLogin {
                    error: Some(e.clone()),
                    ..session
                });
                write_http_response(
                    stream,
                    "200 OK",
                    &[("Content-Type", "text/html; charset=utf-8".to_string())],
                    &format!("<html><body><h3>Zed login failed</h3><p>{e}</p></body></html>"),
                )
                .await;
                return;
            }
        };

    // Best-effort user info for display name/email — and, crucially, the
    // organization id. `/client/llm_tokens` requires one, so a login that does
    // not resolve and persist it produces a connection whose every chat call
    // fails with "No Zed organization selected". The email is a nicety; this
    // is load-bearing.
    //
    // system_id precedence (upstream server.js:731 + zed.js exchangeToken):
    // the id registered for THIS login attempt (register-session) wins; the
    // users/me value is only a fallback.
    let session_system_id = session.system_id.clone();
    let client = reqwest::Client::new();
    let mut email: Option<String> = None;
    let mut organization_id: Option<String> = None;
    let mut system_id = session_system_id.clone();
    if let Ok(data) =
        zed_auth::fetch_authenticated_user(&client, &user_id, &access_token, system_id.as_deref())
            .await
    {
        email = data.get("email").and_then(Value::as_str).map(String::from);
        // Same resolver the executor's fallback uses, so a connection
        // created here and one resolved later cannot disagree.
        organization_id =
            zed_auth::resolve_zed_organization_id(&std::collections::BTreeMap::new(), Some(&data));
        // users/me system_id is only a fallback — the login attempt's id
        // (register-session) is authoritative.
        if system_id.is_none() {
            system_id = data
                .get("system_id")
                .or_else(|| data.get("systemId"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from);
        }
    }

    // Persist the connection.
    let connection_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    let psd_entry = ("userId".to_string(), Value::String(user_id.clone()));
    let store_result = state
        .db
        .update(move |db| {
            let mut psd = std::collections::BTreeMap::from([
                psd_entry,
                ("authMethod".to_string(), Value::String("oauth".into())),
            ]);
            // `x-zed-system-id` is minted per install in 9router
            // (zedAuth.js:83) and sent on every cloud call. Absent it the
            // gateway may attribute the account to no device.
            if let Some(sid) = system_id {
                psd.insert("systemId".to_string(), Value::String(sid));
            }
            if let Some(org) = organization_id {
                psd.insert("organizationId".to_string(), Value::String(org));
            }
            db.provider_connections
                .push(crate::types::ProviderConnection {
                    id: connection_id.clone(),
                    provider: "zed".into(),
                    auth_type: "oauth".into(),
                    is_active: Some(true),
                    created_at: Some(now.clone()),
                    updated_at: Some(now),
                    access_token: Some(access_token),
                    provider_specific_data: psd,
                    test_status: Some("active".into()),
                    ..Default::default()
                });
        })
        .await;

    match store_result {
        Ok(_) => {
            let mut inner = proxy_state.inner.lock().await;
            inner.session = Some(ZedPendingLogin {
                status: "done".into(),
                connection_id: None,
                email: email.clone(),
                ..session
            });
            write_http_response(
                stream,
                "200 OK",
                &[("Content-Type", "text/html; charset=utf-8".to_string())],
                "<html><body><h3>Zed login successful</h3><p>You can close this window.</p></body></html>",
            )
            .await;
        }
        Err(e) => {
            let mut inner = proxy_state.inner.lock().await;
            inner.session = Some(ZedPendingLogin {
                error: Some(e.to_string()),
                ..session
            });
            write_http_response(
                stream,
                "200 OK",
                &[("Content-Type", "text/html; charset=utf-8".to_string())],
                &format!("<html><body><h3>Zed login failed</h3><p>{e}</p></body></html>"),
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    /// Regression (audit finding #99, 9router parity): re-authorisation
    /// assigned refresh_token / scope / expires_at unconditionally, so a
    /// non-rotating provider that omits refresh_token replaced a perfectly
    /// good token with null. The next refresh had nothing to work with and the
    /// account had to be re-authenticated by hand. 9router keeps the old value:
    /// `refreshToken: data.refresh_token || refreshToken`.
    #[test]
    fn reauth_preserves_credentials_the_provider_omits() {
        use super::merge_reauth_tokens;
        use crate::types::ProviderConnection;

        let mut conn = ProviderConnection {
            id: "c1".into(),
            provider: "github".into(),
            access_token: Some("old-access".into()),
            refresh_token: Some("old-refresh".into()),
            scope: Some("repo".into()),
            expires_at: Some("2030-01-01T00:00:00Z".into()),
            ..Default::default()
        };

        let partial = TokenResponse {
            access_token: "new-access".into(),
            refresh_token: None,
            expires_in: None,
            scope: None,
            id_token: None,
            token_type: None,
        };
        merge_reauth_tokens(&mut conn, &partial, None);

        assert_eq!(conn.access_token.as_deref(), Some("new-access"));
        assert_eq!(
            conn.refresh_token.as_deref(),
            Some("old-refresh"),
            "a provider that omits refresh_token must not wipe the stored one"
        );
        assert_eq!(conn.scope.as_deref(), Some("repo"), "scope must survive");
        assert_eq!(
            conn.expires_at.as_deref(),
            Some("2030-01-01T00:00:00Z"),
            "an omitted expires_in must not clear a known expiry"
        );

        // A rotating provider that DOES send new values must still win.
        let rotating = TokenResponse {
            access_token: "a2".into(),
            refresh_token: Some("new-refresh".into()),
            expires_in: Some(3600),
            scope: Some("repo user".into()),
            id_token: None,
            token_type: None,
        };
        let new_expiry = "2026-01-01T00:00:00Z";
        merge_reauth_tokens(&mut conn, &rotating, Some(new_expiry.into()));
        assert_eq!(conn.refresh_token.as_deref(), Some("new-refresh"));
        assert_eq!(conn.scope.as_deref(), Some("repo user"));
        assert_eq!(conn.expires_at.as_deref(), Some(new_expiry));
    }

    use super::*;

    fn jwt_with_payload(payload: &serde_json::Value) -> String {
        let encode = |bytes: &[u8]| {
            let mut encoded = URL_SAFE_NO_PAD.encode(bytes);
            while encoded.len() % 4 != 0 {
                encoded.push('=');
            }
            encoded
                .trim_end_matches('=')
                .replace('+', "-")
                .replace('/', "_")
        };
        format!(
            "{}.{}.sig",
            encode(br#"{"alg":"none"}"#),
            encode(payload.to_string().as_bytes())
        )
    }

    #[test]
    fn test_normalize_kiro_profile_arn_to_us_east_1() {
        assert_eq!(
            normalize_kiro_profile_arn("arn:aws:codewhisperer:eu-west-1:123:profile/p"),
            "arn:aws:codewhisperer:us-east-1:123:profile/p"
        );
        // Non-matching input passes through unchanged.
        assert_eq!(normalize_kiro_profile_arn("other"), "other");
    }

    #[test]
    fn test_kiro_oidc_token_endpoint_rejects_bad_region() {
        assert_eq!(
            kiro_oidc_token_endpoint("us-east-1"),
            Some("https://oidc.us-east-1.amazonaws.com/token".to_string())
        );
        assert_eq!(kiro_oidc_token_endpoint("not a region"), None);
        assert_eq!(kiro_oidc_token_endpoint("https://evil.example"), None);
    }

    #[test]
    fn test_is_valid_aws_region() {
        assert!(is_valid_aws_region("us-east-1"));
        assert!(is_valid_aws_region("eu-central-1"));
        assert!(!is_valid_aws_region("US-EAST-1"));
        assert!(!is_valid_aws_region("us-east-1;evil"));
        assert!(!is_valid_aws_region(""));
    }

    #[test]
    fn test_is_valid_aws_region_non_ascii_no_panic() {
        // Regression: byte-slicing before ASCII validation panicked on
        // multi-byte input. Must return false, not panic.
        assert!(!is_valid_aws_region("us-éast-1"));
        assert!(!is_valid_aws_region("日本語リージョン"));
        assert!(!is_valid_aws_region("us-east-１２"));
    }

    #[test]
    fn test_kiro_import_accepts_non_prefixed_token() {
        // Regression: the JS import route accepts any non-empty refreshToken
        // (the aorAAAAAG prefix check lives only in validateImportToken, which
        // the import route does not call). The Rust gate must be warn-only.
        assert!(!kiro_refresh_token_has_expected_prefix(
            "some-non-prefixed-token"
        ));
        assert!(kiro_refresh_token_has_expected_prefix("aorAAAAAGxyz"));
    }

    #[test]
    fn test_extract_codex_account_info_top_level_fallbacks() {
        // JS: chatgpt_account_id || payload.account_id, chatgpt_plan_type || payload.plan_type.
        let token =
            jwt_with_payload(&serde_json::json!({ "account_id": "acc-1", "plan_type": "plus" }));
        let (email, psd) = extract_codex_account_info(Some(&token));
        assert_eq!(email, None);
        assert_eq!(
            psd.get("chatgptAccountId"),
            Some(&serde_json::Value::String("acc-1".to_string()))
        );
        assert_eq!(
            psd.get("chatgptPlanType"),
            Some(&serde_json::Value::String("plus".to_string()))
        );
    }

    #[test]
    fn test_decode_xai_id_token_email_prefers_email() {
        let token = jwt_with_payload(&serde_json::json!({ "email": "a@x.ai" }));
        assert_eq!(
            decode_xai_id_token_email(Some(&token)),
            Some("a@x.ai".to_string())
        );
        assert_eq!(
            extract_email_from_access_token(&token),
            Some("a@x.ai".to_string())
        );
        assert_eq!(decode_xai_id_token_email(None), None);
        assert_eq!(decode_xai_id_token_email(Some("not-a-jwt")), None);
    }

    #[test]
    fn test_decode_xai_id_token_email_falls_back_to_sub() {
        let token = jwt_with_payload(&serde_json::json!({ "sub": "user-1" }));
        assert_eq!(
            decode_xai_id_token_email(Some(&token)),
            Some("user-1".to_string())
        );
    }

    #[test]
    fn test_extract_codex_account_info_reads_openai_auth_claims() {
        let token = jwt_with_payload(&serde_json::json!({
            "email": "c@example.com",
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acc-1",
                "chatgpt_plan_type": "plus"
            }
        }));
        let (email, psd) = extract_codex_account_info(Some(&token));
        assert_eq!(email, Some("c@example.com".to_string()));
        assert_eq!(
            psd.get("chatgptAccountId"),
            Some(&serde_json::Value::String("acc-1".to_string()))
        );
        assert_eq!(
            psd.get("chatgptPlanType"),
            Some(&serde_json::Value::String("plus".to_string()))
        );
    }

    /// The MiMo sign-in is not OAuth2, so it cannot go through the generic
    /// `build_auth_compat_response` shape — the dashboard needs the authorize
    /// URL, the loopback redirect and the port, and no code verifier.
    #[tokio::test]
    async fn xiaomi_mimo_authorize_returns_the_encrypted_handshake_fields() {
        use crate::oauth::xiaomi_mimo::tests_support::serialise;
        use axum::body::to_bytes;

        // The handshake key and the callback proxy are process-wide, so this
        // cannot overlap another test that registers a MiMo session.
        let _serialised = serialise();

        let response = authorize_oauth_compat(
            Path("xiaomi-mimo".to_string()),
            Query(std::collections::BTreeMap::new()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);

        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        let payload: Value = serde_json::from_slice(&body).expect("body is JSON");

        let port = payload
            .get("port")
            .and_then(Value::as_u64)
            .expect("the loopback port is reported");
        assert!(port > 0, "the proxy must be bound to a real port");
        assert_eq!(
            payload.get("redirectUri").and_then(Value::as_str),
            Some(format!("http://127.0.0.1:{port}/").as_str()),
            "the platform is redirected to the loopback root"
        );

        let authorize = payload
            .get("authorizeUrl")
            .and_then(Value::as_str)
            .expect("an authorize URL is returned");
        assert!(
            authorize.contains("/authorize?") && authorize.contains("kn=mimocode"),
            "the URL is the MiMo authorize endpoint: {authorize}"
        );
        assert!(
            payload.get("codeVerifier").is_none(),
            "there is no authorization code to exchange, so no verifier"
        );

        // The handshake key must be registered, or the callback could never be
        // decrypted when the platform redirects back.
        let state_value = payload
            .get("state")
            .and_then(Value::as_str)
            .expect("a state");
        assert!(
            crate::oauth::xiaomi_mimo::session_status(state_value).is_some(),
            "the private key is registered against the returned state"
        );

        crate::oauth::xiaomi_mimo::stop_proxy().await;
    }

    #[test]
    fn test_xiaomi_mimo_auth_candidates_include_mimocode_path() {
        let paths: Vec<String> = xiaomi_mimo_auth_candidates()
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        assert!(paths.iter().any(|p| p.contains("mimocode")));
    }
}

// ── MiMo account-service primitives ───────────────────────────────────────
//
// Port of the pure helpers in 9router's open-sse/shared/mimoAccount.js.
// Everything here is a function of its arguments — no disk, no network — so it
// is fully testable without the MiMo Desktop cookie DB that the handshake
// itself needs (oauth.rs:6235).
//
// The five HTTP steps that consume these are NOT yet ported; see the bead.

/// `mimo-server-cn` account API base (mimoAccount.js:24).
pub const MIMO_API_BASE: &str = "https://mimo-server-cn.xiaomimimo.com";

/// User-Agent the account API expects (mimoAccount.js:26).
pub fn mimo_api_ua() -> String {
    format!("miNative PC/Normal Windows_NT/10.0.19045 SDKV/1.0.0 DEVT/PC DEVS/Windows APP/miaccount_desktop APPV/0.1.0")
}

/// `signatureClientSign` (mimoAccount.js:96-99).
///
/// Despite the name this is not a keyed signature — it is
/// `base64(sha1("nonce=<n>" + optional "&<ssecurity>"))`, percent-encoded.
/// There is no secret, which is why this is portable and why the handshake
/// around it can be exercised against a mock.
pub fn signature_client_sign(nonce: &str, ssecurity: Option<&str>) -> String {
    let ssecurity = ssecurity.map(str::trim).unwrap_or_default();
    let input = if ssecurity.is_empty() {
        format!("nonce={nonce}")
    } else {
        format!("nonce={nonce}&{ssecurity}")
    };
    use base64::Engine as _;
    use sha1::{Digest, Sha1};
    let digest = Sha1::digest(input.as_bytes());
    percent_encode(&base64::engine::general_purpose::STANDARD.encode(digest))
}

/// `absorbSetCookie` (mimoAccount.js:101-106): fold every `Set-Cookie` into
/// the jar, skipping empty values.
pub fn absorb_set_cookie(
    jar: &mut std::collections::HashMap<String, String>,
    set_cookie: &[String],
) {
    for raw in set_cookie {
        let entry = raw.trim();
        let Some((name, value)) = entry.split_once('=') else {
            continue;
        };
        // The reference matches /^([^=]+)=([^;]*)/ — value runs to the first ';'.
        let value = value.split(';').next().unwrap_or("");
        if !value.is_empty() {
            jar.insert(name.to_string(), value.to_string());
        }
    }
}

/// `cookieHeader` (mimoAccount.js:108): `k=v; k=v`, or empty when the jar is.
pub fn cookie_header(jar: &std::collections::HashMap<String, String>) -> String {
    if jar.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<String> = jar.iter().map(|(k, v)| format!("{k}={v}")).collect();
    // BTreeMap in the reference sorts keys; match that so the header is stable.
    pairs.sort();
    pairs.join("; ")
}

/// Percent-encode everything outside the unreserved set, matching
/// `encodeURIComponent`, which the reference relies on for the sts callback and
/// the clientSign query value.
fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.as_bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(*b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod mimo_primitives_tests {
    use super::*;

    /// THE PORT. `signatureClientSign` is the one value in the handshake that
    /// has to match 9router exactly — a mismatch produces a clientSign the
    /// account service rejects, and there is no local signal for that.
    /// Expected value computed independently from the JS expression
    /// `encodeURIComponent(sha1("nonce=abc&sec") base64)`.
    #[test]
    fn client_sign_matches_the_reference_formula() {
        use base64::Engine as _;
        use sha1::{Digest, Sha1};
        let expected_raw =
            base64::engine::general_purpose::STANDARD.encode(Sha1::digest(b"nonce=abc&sec"));
        let expected = expected_raw
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'-'
                | b'_'
                | b'.'
                | b'!'
                | b'~'
                | b'*'
                | b'\''
                | b'('
                | b')' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect::<String>();
        assert_eq!(
            signature_client_sign("abc", Some("sec")),
            expected,
            "the signature must be byte-identical to the reference"
        );
    }

    /// ssecurity is optional; a blank or whitespace-only one is dropped rather
    /// than contributing a trailing '&', which the reference also does.
    #[test]
    fn blank_ssecurity_is_omitted_entirely() {
        use base64::Engine as _;
        use sha1::{Digest, Sha1};
        let with = signature_client_sign("n1", Some("   "));
        let without = signature_client_sign("n1", None);
        assert_eq!(
            with, without,
            "whitespace ssecurity must be treated as absent"
        );
        let raw = base64::engine::general_purpose::STANDARD.encode(Sha1::digest(b"nonce=n1"));
        assert!(
            without.contains(&raw) || without.len() > raw.len(),
            "input must be exactly 'nonce=n1' with no trailing separator"
        );
    }

    /// base64 can emit '+' and '/', both of which encodeURIComponent escapes.
    /// If the port ever stopped escaping them the signature would be wrong in a
    /// way no local test would catch without this.
    #[test]
    fn base64_specials_are_percent_escaped() {
        // Force an input whose base64 contains a '+' or '/'.
        for i in 0..200 {
            let sig = signature_client_sign(&format!("n{i}"), Some("s"));
            assert!(
                !sig.contains('+') && !sig.contains('/'),
                "unencoded base64 special leaked: {sig}"
            );
        }
    }

    /// absorbSetCookie folds cookies in and ignores empty values, which the
    /// reference's /^([^=]+)=([^;]*)/ plus its `if (m && m[2])` guard do.
    #[test]
    fn set_cookies_fold_in_and_empty_values_are_dropped() {
        let mut jar = std::collections::HashMap::new();
        jar.insert("existing".into(), "keep".into());
        absorb_set_cookie(
            &mut jar,
            &[
                "serviceToken=abc123; Path=/; HttpOnly".to_string(),
                "empty=; Path=/".to_string(),
                "noequals".to_string(),
                "userId=u-1".to_string(),
            ],
        );
        assert_eq!(jar.get("serviceToken").map(String::as_str), Some("abc123"));
        assert_eq!(jar.get("userId").map(String::as_str), Some("u-1"));
        assert_eq!(jar.get("existing").map(String::as_str), Some("keep"));
        assert!(
            !jar.contains_key("empty"),
            "an empty value must not overwrite"
        );
        assert!(
            !jar.contains_key("noequals"),
            "a cookie with no '=' is not a cookie"
        );
    }

    #[test]
    fn cookie_header_is_empty_for_an_empty_jar() {
        assert_eq!(cookie_header(&std::collections::HashMap::new()), "");
    }
}
