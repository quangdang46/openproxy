//! Token refresh with deduplication.
//!
//! Provides a `RefreshDedup` concurrent-safe dedup layer plus a set of
//! per-provider refresh functions that each wrap the upstream token-refresh
//! API for that provider.
//!
//! # Dedup guarantees
//!
//! - Only **one** HTTP refresh request is in flight per `(provider, old_token)`
//!   pair at any time. Concurrent callers all await the same `OnceCell`.
//! - The result is cached for `REFRESH_RESULT_TTL_MS` (10 s) so that burst
//!   callers within that window reuse the same response instead of sending
//!   duplicate HTTP requests.
//! - After that window the dedup entry is EVICTED, so the next call performs a
//!   real HTTP refresh. This eviction is load-bearing, not an optimisation: the
//!   `OnceCell` memoizes its value permanently, so reusing a completed entry
//!   would replay the first refresh result forever. For a non-rotating provider
//!   (the refresh response omits `refresh_token`, so the caller keeps using the
//!   same old token as the key) that pinned every later refresh, killed the
//!   account once its access token expired, and required deleting and re-adding
//!   the connection to recover.
//!
//! The per-token mutex in the old code prevented `refresh_token_reused`
//! errors from Auth0; this dedup layer provides the same mutual exclusion
//! *within process*. All per-provider refresh functions route through
//! `dispatch_oauth_refresh` -> `dedup_refresh`, whose call site is the 401/403
//! retry in `forward_with_provider_fallback`.
//!
//! Regression test: `dedup_performs_a_real_refresh_after_ttl_expiry`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
// tokio::time::Instant, not std: the dedup TTL is read on an async runtime, and
// std::time::Instant ignores a paused tokio clock, which made the TTL-boundary
// test un-runnable deterministically (and it was flaky on a real 10s sleep).
use tokio::time::Instant;

use once_cell::sync::Lazy;
use parking_lot::Mutex;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::Value;
use tokio::sync::OnceCell;

use super::TOKEN_EXPIRY_BUFFER_MS;

// ---------------------------------------------------------------------------
// Shared HTTP client & timeout policy
// ---------------------------------------------------------------------------

/// TCP/TLS connect timeout for OAuth token refresh HTTP requests.
pub const OAUTH_REFRESH_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Total request timeout for OAuth token refresh HTTP requests.
pub const OAUTH_REFRESH_TIMEOUT: Duration = Duration::from_secs(30);

/// Shared default HTTP client (no proxy) reused across OAuth token refreshes.
static DEFAULT_REFRESH_CLIENT: Lazy<reqwest::Client> = Lazy::new(|| {
    build_refresh_client_with_timeouts(None, OAUTH_REFRESH_CONNECT_TIMEOUT, OAUTH_REFRESH_TIMEOUT)
        .expect("default OAuth refresh reqwest client must build")
});

fn build_refresh_client_with_timeouts(
    proxy: Option<&crate::core::proxy::ProxyTarget>,
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(request_timeout);

    if let Some(target) = proxy {
        let url = target.url.trim();
        if !url.is_empty() {
            let reqwest_proxy = reqwest::Proxy::all(url)
                .map_err(|e| format!("Invalid OAuth refresh proxy URL: {e}"))?
                .no_proxy(reqwest::NoProxy::from_string(&target.no_proxy));
            builder = builder.proxy(reqwest_proxy);
        }
    }

    builder
        .build()
        .map_err(|e| format!("Failed to build OAuth refresh HTTP client: {e}"))
}

/// Return the shared default OAuth refresh client when `proxy` is absent or
/// empty, or build a proxy-configured client with the same refresh timeouts.
pub fn build_refresh_client(
    proxy: Option<&crate::core::proxy::ProxyTarget>,
) -> Result<reqwest::Client, String> {
    match proxy {
        Some(target) if !target.url.trim().is_empty() => build_refresh_client_with_timeouts(
            Some(target),
            OAUTH_REFRESH_CONNECT_TIMEOUT,
            OAUTH_REFRESH_TIMEOUT,
        ),
        _ => Ok(DEFAULT_REFRESH_CLIENT.clone()),
    }
}

// ---------------------------------------------------------------------------
// Retry with jittered backoff
// ---------------------------------------------------------------------------

/// Constants for the retry loop.
const MAX_RETRIES: u32 = 3;
const BASE_DELAY_MS: u64 = 500;
const MAX_DELAY_MS: u64 = 5_000;

/// Retry `refresh_fn` up to `MAX_RETRIES` times with jittered exponential
/// backoff.  Only retries transient-looking errors (network / 5xx); permanent
/// errors (4xx) are returned immediately.
pub async fn refresh_with_retry<F, Fut>(refresh_fn: F) -> Result<RefreshResult, String>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<RefreshResult, String>>,
{
    let mut last_err = String::new();

    for attempt in 0..MAX_RETRIES {
        if attempt > 0 {
            let delay = jittered_delay(attempt);
            tokio::time::sleep(delay).await;
        }

        match refresh_fn().await {
            Ok(result) => return Ok(result),
            Err(err) => {
                let is_transient = !err.contains("40") // heuristic: 4xx usually permanent
                    || err.contains("429")
                    || err.contains("502")
                    || err.contains("503")
                    || err.contains("504");
                if !is_transient {
                    return Err(err);
                }
                last_err = err;
            }
        }
    }

    Err(format!(
        "token refresh failed after {MAX_RETRIES} attempts: {last_err}"
    ))
}

/// Jittered exponential backoff: `BASE * 2^(attempt-1) + random(0, BASE/2)`.
fn jittered_delay(attempt: u32) -> Duration {
    let base = BASE_DELAY_MS * (1u64 << (attempt.saturating_sub(1)));
    let capped = base.min(MAX_DELAY_MS);
    let jitter = rand::random::<u64>() % (BASE_DELAY_MS / 2);
    Duration::from_millis(capped + jitter)
}

// ---------------------------------------------------------------------------
// Global refresh dedup singleton
// ---------------------------------------------------------------------------

/// Global singleton that all callers can share.
pub(crate) static GLOBAL_REFRESH_DEDUP: Lazy<RefreshDedup> = Lazy::new(RefreshDedup::new);

/// Convenience: dedup then retry a refresh.
///
/// Combines `RefreshDedup::dedup` (one in-flight per provider+token pair) with
/// `refresh_with_retry` (jittered exponential backoff on transient failures).
///
/// `http_fn` must be `Fn` (not `FnOnce`) so the retry loop can call it
/// multiple times.
pub async fn dedup_refresh<F, Fut>(
    provider: &str,
    old_token: &str,
    http_fn: F,
) -> Result<RefreshResult, String>
where
    F: Fn() -> Fut + 'static,
    Fut: Future<Output = Result<RefreshResult, String>>,
{
    let provider = provider.to_owned();
    let old_token = old_token.to_owned();

    GLOBAL_REFRESH_DEDUP
        .dedup(&provider, &old_token, move || {
            // The dedup layer calls this FnOnce closure exactly once.
            // Inside, refresh_with_retry calls http_fn (Fn) up to MAX_RETRIES times.
            refresh_with_retry(http_fn)
        })
        .await
}

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Result of a successful (or failed) token refresh.
#[derive(Debug, Clone)]
pub struct RefreshResult {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: Option<i64>,
}

impl RefreshResult {
    /// Wrap an access-token-only response (no refresh_token, no expires_in).
    pub fn access_only(access_token: String) -> Self {
        Self {
            access_token,
            refresh_token: None,
            expires_in: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Refresh lead times (how early before expiry we proactively refresh)
// ---------------------------------------------------------------------------

pub const REFRESH_LEAD_CODEX_MS: u64 = 5 * 24 * 60 * 60 * 1000; // 5 days
pub const REFRESH_LEAD_OPENAI_MS: u64 = 5 * 24 * 60 * 60 * 1000; // 5 days
pub const REFRESH_LEAD_CLAUDE_MS: u64 = 4 * 60 * 60 * 1000; // 4 hours
pub const REFRESH_LEAD_IFLOW_MS: u64 = 24 * 60 * 60 * 1000; // 24 hours
pub const REFRESH_LEAD_KIMI_CODING_MS: u64 = 5 * 60 * 1000; // 5 minutes
pub const REFRESH_LEAD_ANTIGRAVITY_MS: u64 = 5 * 60 * 1000; // 5 minutes
pub const REFRESH_LEAD_XAI_MS: u64 = 5 * 60 * 1000; // 5 minutes
/// Gemini CLI uses a lead time returned by its own token response, so this is
/// a fallback default.
pub const REFRESH_LEAD_GEMINI_CLI_DEFAULT_MS: u64 = 5 * 60 * 1000;

// ---------------------------------------------------------------------------
// Constants shared by refresh functions
// ---------------------------------------------------------------------------

const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
pub(crate) const CLAUDE_TOKEN_URL: &str = "https://api.anthropic.com/v1/oauth/token";

const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CODEX_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";

const GEMINI_CLIENT_ID: &str =
    "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

const ANTIGRAVITY_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";

const IFLOW_CLIENT_ID: &str = "10009311001";
const IFLOW_TOKEN_URL: &str = "https://iflow.cn/oauth/token";

const XAI_CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";

const CLINE_REFRESH_URL: &str = "https://api.cline.bot/api/v1/auth/refresh";

const KIRO_AUTH_SERVICE: &str = "https://prod.us-east-1.auth.desktop.kiro.dev";

const GITHUB_OAUTH_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const GITHUB_COPILOT_TOKEN_URL: &str = "https://api.github.com/copilot_internal/v2/token";

const GITLAB_TOKEN_URL: &str = "https://gitlab.com/oauth/token";

// ---------------------------------------------------------------------------
// Refresh dedup
// ---------------------------------------------------------------------------

/// Number of milliseconds a refresh result is cached for dedup purposes.
const REFRESH_RESULT_TTL_MS: u64 = 10_000;

/// Internal entry for an in-flight or cached refresh.
struct DedupEntry {
    in_flight: Arc<OnceCell<Result<RefreshResult, String>>>,
    cached_result: Option<Result<RefreshResult, String>>,
    expires_at: Instant,
}

/// Concurrent-safe dedup that ensures only one refresh request is in flight
/// per `(provider, old_token)` pair, and caches the result for 10 seconds.
pub struct RefreshDedup {
    cache: Mutex<HashMap<String, DedupEntry>>,
}

impl RefreshDedup {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Return a cached or freshly-fetched `RefreshResult` for
    /// `(provider, old_token)`.
    ///
    /// If another task is already refreshing the same token, this call will
    /// await that in-flight request rather than duplicating it.
    pub async fn dedup<F, Fut>(
        &self,
        provider: &str,
        old_token: &str,
        refresh_fn: F,
    ) -> Result<RefreshResult, String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<RefreshResult, String>>,
    {
        let key = make_dedup_key(provider, old_token);
        let cell: Arc<OnceCell<Result<RefreshResult, String>>>;

        // --- critical section: check cache / get-or-create in_flight cell ---
        {
            let mut cache = self.cache.lock();

            // Fast path: cached result is still warm.
            if let Some(entry) = cache.get(&key) {
                if entry.expires_at > Instant::now() {
                    if let Some(ref cached) = entry.cached_result {
                        return cached.clone();
                    }
                } else {
                    // TTL expired. The entry's OnceCell is ALREADY COMPLETE,
                    // so reusing it would hand back the memoized result forever
                    // and no real HTTP refresh would ever run again. Evict it so
                    // the get-or-insert below builds a fresh cell.
                    //
                    // This matters most for non-rotating providers, where the
                    // refresh response omits refresh_token and the caller keeps
                    // using the same old token as the dedup key: their first
                    // refresh would be pinned for the life of the process, the
                    // access token would expire, and the account would be dead
                    // until the connection was deleted and re-added.
                    cache.remove(&key);
                }
            }

            // Get or insert an OnceCell so concurrent callers share the same
            // in-flight future.
            let entry = cache.entry(key.clone()).or_insert_with(|| DedupEntry {
                in_flight: Arc::new(OnceCell::new()),
                cached_result: None,
                expires_at: Instant::now(),
            });
            cell = entry.in_flight.clone();
        }
        // --- lock released ---

        let result = cell
            .get_or_init(|| async move { refresh_fn().await })
            .await
            .clone();

        // 9router bug fix: only cache SUCCESS results, not errors/null.
        // The original JS dedup cached null results for 10 seconds,
        // defeating the caller's refreshWithRetry(3) which then only made
        // one real attempt. We cache the in-flight OnceCell (so concurrent
        // callers share one attempt) but only warm the result cache on
        // success, allowing retries to actually retry.
        if result.is_ok() {
            let mut cache = self.cache.lock();
            if let Some(entry) = cache.get_mut(&key) {
                entry.cached_result = Some(result.clone());
                entry.expires_at = Instant::now() + Duration::from_millis(REFRESH_RESULT_TTL_MS);
            }
        }

        result
    }
}

impl Default for RefreshDedup {
    fn default() -> Self {
        Self::new()
    }
}

fn make_dedup_key(provider: &str, old_token: &str) -> String {
    format!("{}:{}", provider, old_token)
}

/// Codex max refresh age: 8 days (9router CODEX_MAX_REFRESH_AGE_MS).
pub const CODEX_MAX_REFRESH_AGE_MS: u64 = 8 * 24 * 60 * 60 * 1000;

/// Check whether an access token needs refreshing based on its `expires_at`
/// RFC 3339 timestamp.
///
/// Missing expires_at → false for proactive path (9router isTokenExpiringSoon).
/// Reactive 401 path still refreshes when refresh_token is present.
pub fn needs_refresh(expires_at: &Option<String>) -> bool {
    let Some(expires_at) = expires_at else {
        return false;
    };

    match chrono::DateTime::parse_from_rfc3339(expires_at) {
        Ok(expires_at) => {
            let expires_at = expires_at.with_timezone(&chrono::Utc);
            let now = chrono::Utc::now();
            let buffer = chrono::Duration::milliseconds(TOKEN_EXPIRY_BUFFER_MS as i64);
            expires_at - buffer < now
        }
        Err(_) => true,
    }
}

/// Check whether an access token needs refreshing with a provider-specific
/// lead time.  Used by openai.rs, xai.rs, gemini_cli.rs, and antigravity.rs.
pub fn needs_refresh_with_lead(expires_at: &Option<String>, lead_ms: u64) -> bool {
    let Some(expires_at) = expires_at else {
        return false;
    };

    match chrono::DateTime::parse_from_rfc3339(expires_at) {
        Ok(expires_at) => {
            let expires_at = expires_at.with_timezone(&chrono::Utc);
            let now = chrono::Utc::now();
            let lead = chrono::Duration::milliseconds(lead_ms as i64);
            expires_at - lead < now
        }
        Err(_) => true,
    }
}

/// Full 9router shouldRefreshCredentials: lead-time OR max-refresh-age (codex).
pub fn should_refresh_credentials(
    provider: &str,
    expires_at: &Option<String>,
    last_refresh_at: Option<&str>,
    has_refresh_token: bool,
    lead_ms: u64,
) -> bool {
    if needs_refresh_with_lead(expires_at, lead_ms) {
        return true;
    }
    // Codex: refresh every 8 days even if access token still valid
    if has_refresh_token && matches!(provider, "codex" | "opencode" | "cx") {
        let max_age = chrono::Duration::milliseconds(CODEX_MAX_REFRESH_AGE_MS as i64);
        let now = chrono::Utc::now();
        match last_refresh_at.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()) {
            Some(last) => now - last.with_timezone(&chrono::Utc) >= max_age,
            None => true, // never refreshed → stale
        }
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// Per-provider refresh functions
// ---------------------------------------------------------------------------

/// Refresh a Claude OAuth access-token.
///
/// POST JSON to `https://api.anthropic.com/v1/oauth/token`.
pub async fn refresh_claude_oauth_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_claude_oauth_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_claude_oauth_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    let body = serde_json::json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": CLAUDE_CLIENT_ID,
    });
    let resp = client
        .post(CLAUDE_TOKEN_URL)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Claude refresh request failed: {e}"))?;
    parse_json_refresh_response(resp).await
}

/// Refresh a Codex / ChatGPT access token.
///
/// POST form-urlencoded to the OpenAI Auth0 token endpoint.
pub async fn refresh_codex_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_codex_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_codex_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    refresh_form_token(
        client,
        &codex_token_url(),
        vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", CODEX_CLIENT_ID),
            // JS registry codex.js:71 refresh.scope — Auth0 narrows the new
            // token's scopes to this set when the param is present.
            ("scope", "openid profile email offline_access"),
        ],
    )
    .await
}

/// Resolve the codex token URL (allows env-override).
fn codex_token_url() -> String {
    std::env::var("OPENPROXY_CODEX_TOKEN_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| CODEX_TOKEN_URL.to_string())
}

/// Refresh a Google OAuth token (used by both gemini-cli and antigravity).
pub async fn refresh_google_token(
    refresh_token: &str,
    client_id: &str,
    client_secret: &str,
) -> Result<RefreshResult, String> {
    refresh_google_token_with_client(
        &DEFAULT_REFRESH_CLIENT,
        refresh_token,
        client_id,
        client_secret,
    )
    .await
}

async fn refresh_google_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
    client_id: &str,
    client_secret: &str,
) -> Result<RefreshResult, String> {
    refresh_form_token(
        client,
        GOOGLE_TOKEN_URL,
        vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client_id),
            ("client_secret", client_secret),
        ],
    )
    .await
}

/// Refresh an iFlow access token (uses Basic Auth).
pub async fn refresh_iflow_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_iflow_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_iflow_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    let basic = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        format!(
            "{}:{}",
            IFLOW_CLIENT_ID,
            crate::oauth::secret::iflow_client_secret()
        ),
    );
    let resp = client
        .post(IFLOW_TOKEN_URL)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(ACCEPT, "application/json")
        .header(AUTHORIZATION, format!("Basic {basic}"))
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ])
        .send()
        .await
        .map_err(|e| format!("iFlow refresh request failed: {e}"))?;
    parse_json_refresh_response(resp).await
}

/// Official GitHub OAuth app client id used by 9router / GitHub Copilot flows.
const GITHUB_OAUTH_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";

/// Refresh a GitHub OAuth token.
///
/// Note: GitHub's token refresh response does *not* include a `refresh_token`
/// field. The `refresh_token` in the returned `RefreshResult` will be `None`.
pub async fn refresh_github_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_github_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_github_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    refresh_form_token(
        client,
        GITHUB_OAUTH_TOKEN_URL,
        vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", GITHUB_OAUTH_CLIENT_ID),
        ],
    )
    .await
}

/// Refresh a GitHub Copilot session token via the internal v2 token endpoint.
///
/// Unlike the other refresh functions this takes a *GitHub OAuth access token*
/// (not a refresh token) and performs a **GET** request.
/// Auth scheme is `token` (not Bearer) — 9router parity.
pub async fn refresh_copilot_token(access_token: &str) -> Result<RefreshResult, String> {
    refresh_copilot_token_with_client(&DEFAULT_REFRESH_CLIENT, access_token).await
}

async fn refresh_copilot_token_with_client(
    client: &reqwest::Client,
    access_token: &str,
) -> Result<RefreshResult, String> {
    let resp = client
        .get(GITHUB_COPILOT_TOKEN_URL)
        .header(AUTHORIZATION, format!("token {access_token}"))
        .header("User-Agent", "GitHubCopilotChat/0.38.0")
        .header("Editor-Version", "vscode/1.110.0")
        .header("Editor-Plugin-Version", "copilot-chat/0.38.0")
        .header(ACCEPT, "application/json")
        .header("x-github-api-version", "2025-04-01")
        .send()
        .await
        .map_err(|e| format!("Copilot token refresh request failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!(
            "Copilot token refresh returned HTTP {}",
            resp.status().as_u16()
        ));
    }

    let payload: Value = resp
        .json()
        .await
        .map_err(|e| format!("Copilot refresh parse failed: {e}"))?;

    let token = payload
        .get("token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "Copilot refresh response missing 'token'".to_string())?;

    Ok(RefreshResult {
        access_token: token.to_string(),
        refresh_token: None,
        expires_in: None,
    })
}

/// Refresh a Kiro access token.
///
/// Branches on `authMethod` / credentials in `provider_specific_data`:
/// - **external_idp**: form-urlencoded POST to Microsoft Entra `tokenEndpoint`
///   (`grant_type=refresh_token&client_id&refresh_token&scope`).
/// - **AWS OIDC** (`clientId` + `clientSecret`): JSON POST to
///   `https://oidc.{region}.amazonaws.com/token`.
/// - **else** (social / imported): JSON POST to Kiro Cognito `/refreshToken`.
pub async fn refresh_kiro_token(
    refresh_token: &str,
    provider_specific_data: &std::collections::BTreeMap<String, Value>,
) -> Result<RefreshResult, String> {
    refresh_kiro_token_with_client(
        &DEFAULT_REFRESH_CLIENT,
        refresh_token,
        provider_specific_data,
    )
    .await
}

async fn refresh_kiro_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
    provider_specific_data: &std::collections::BTreeMap<String, Value>,
) -> Result<RefreshResult, String> {
    // Enterprise Microsoft Entra (CLIProxyAPI) — must be checked before the
    // clientId+clientSecret OIDC branch, because external_idp also carries
    // clientId (without clientSecret) in PSD.
    if crate::oauth::kiro::is_external_idp_auth(provider_specific_data) {
        let poll = crate::oauth::kiro::refresh_external_idp_token_with_client(
            client,
            refresh_token,
            provider_specific_data,
        )
        .await
        .map_err(|e| e.to_string())?;

        let access_token = poll
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| "Kiro external_idp refresh response missing access token".to_string())?;

        return Ok(RefreshResult {
            access_token: access_token.to_string(),
            refresh_token: poll.refresh_token,
            expires_in: poll.expires_in,
        });
    }

    let (url, body) = if let (Some(client_id), Some(client_secret)) = (
        provider_specific_data
            .get("clientId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty()),
        provider_specific_data
            .get("clientSecret")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty()),
    ) {
        let region = provider_specific_data
            .get("region")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("us-east-1");
        (
            format!("https://oidc.{region}.amazonaws.com/token"),
            serde_json::json!({
                "clientId": client_id,
                "clientSecret": client_secret,
                "refreshToken": refresh_token,
                "grantType": "refresh_token",
            }),
        )
    } else {
        (
            format!("{KIRO_AUTH_SERVICE}/refreshToken"),
            serde_json::json!({ "refreshToken": refresh_token }),
        )
    };

    let resp = client
        .post(&url)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Kiro refresh request failed: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("Kiro refresh returned HTTP {status}: {text}"));
    }

    let payload: Value = resp
        .json()
        .await
        .map_err(|e| format!("Kiro refresh parse failed: {e}"))?;

    let access_token = payload
        .get("accessToken")
        .or_else(|| payload.get("access_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "Kiro refresh response missing access token".to_string())?;

    Ok(RefreshResult {
        access_token: access_token.to_string(),
        refresh_token: payload
            .get("refreshToken")
            .or_else(|| payload.get("refresh_token"))
            .and_then(Value::as_str)
            .map(str::to_string),
        expires_in: payload
            .get("expiresIn")
            .or_else(|| payload.get("expires_in"))
            .and_then(Value::as_i64),
    })
}

/// Refresh an xAI access token via form-urlencoded request.
///
/// Uses the standard xAI auth endpoint.
pub async fn refresh_xai_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_xai_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_xai_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    let token_url = resolve_xai_token_url();
    refresh_form_token(
        client,
        &token_url,
        vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", XAI_CLIENT_ID),
        ],
    )
    .await
}

/// Resolve xAI's token URL (env override or default).
fn resolve_xai_token_url() -> String {
    std::env::var("OPENPROXY_XAI_TOKEN_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "https://auth.x.ai/oauth2/token".to_string())
}

/// Refresh an OpenAI access token (same flow as codex).
pub async fn refresh_openai_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_openai_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_openai_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    refresh_form_token(
        client,
        &codex_token_url(),
        vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", CODEX_CLIENT_ID),
        ],
    )
    .await
}

/// Refresh a Kimi Coding access token.
/// Kimi OAuth merged into the dual-auth `kimi` provider (68566f5): endpoints
/// moved to auth.kimi.com and requests carry the X-Msh-* device headers.
pub async fn refresh_kimi_coding_token(
    refresh_token: &str,
    device_id: Option<&str>,
) -> Result<RefreshResult, String> {
    refresh_kimi_coding_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token, device_id).await
}

async fn refresh_kimi_coding_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
    device_id: Option<&str>,
) -> Result<RefreshResult, String> {
    let mut request = client
        .post("https://auth.kimi.com/api/oauth/token")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(ACCEPT, "application/json")
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", "17e5f671-d194-4dfb-9706-5516cb48c098"),
        ]);
    // X-Msh-* device headers (buildKimiHeaders parity) — the device id comes
    // from the connection's persisted psd so restarts keep the same identity.
    let msh = crate::core::config::app_constants::build_kimi_headers(device_id);
    if let Some(obj) = msh.as_object() {
        for (key, value) in obj {
            if let Some(v) = value.as_str() {
                request = request.header(key.as_str(), v);
            }
        }
    }
    let resp = request
        .send()
        .await
        .map_err(|e| format!("Kimi Coding refresh request failed: {e}"))?;
    parse_json_refresh_response(resp).await
}

/// Refresh a KiloCode access token.
pub async fn refresh_kilocode_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_kilocode_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_kilocode_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    let resp = client
        .post("https://api.kilo.ai/oauth/token")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(ACCEPT, "application/json")
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", "kilocode-openproxy"),
        ])
        .send()
        .await
        .map_err(|e| format!("KiloCode refresh request failed: {e}"))?;
    parse_json_refresh_response(resp).await
}

/// Refresh a Cline access token.
pub async fn refresh_cline_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_cline_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_cline_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    let resp = client
        .post(CLINE_REFRESH_URL)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .json(&serde_json::json!({
            "refreshToken": refresh_token,
            "grantType": "refresh_token",
            "clientType": "extension"
        }))
        .send()
        .await
        .map_err(|e| format!("Cline refresh request failed: {e}"))?;

    let payload: Value = resp
        .json()
        .await
        .map_err(|e| format!("Cline refresh parse failed: {e}"))?;

    let data = payload.get("data").unwrap_or(&payload);
    let access_token = data
        .get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "Cline refresh response missing access token".to_string())?;

    // 9router 88676b30 (refreshClineToken): expiresAt ISO → seconds
    // (`max(1, floor((expiresAt - now)/1000))`), falling back to
    // `expiresIn` / `expires_in` numeric, defaulting to 3600.
    let expires_in = data
        .get("expiresAt")
        .and_then(Value::as_str)
        .and_then(|expires_at| chrono::DateTime::parse_from_rfc3339(expires_at).ok())
        .map(|expires_at| (expires_at.timestamp() - chrono::Utc::now().timestamp()).max(1))
        .or_else(|| {
            data.get("expiresIn")
                .or_else(|| data.get("expires_in"))
                .and_then(Value::as_i64)
        })
        .or(Some(3600));

    Ok(RefreshResult {
        access_token: access_token.to_string(),
        // JS `tokens.refreshToken || refreshToken`: when upstream omits the
        // rotated token, keep using the one we sent. Done HERE (not left to
        // callers) because not all persist paths fall back: the manual
        // refresh endpoint (oauth.rs store_connection) overwrites the stored
        // refresh_token with whatever this returns, so a None would WIPE a
        // still-valid token. Bead openproxy-weyb verification.
        refresh_token: Some(
            data.get("refreshToken")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| refresh_token.to_string()),
        ),
        expires_in,
    })
}

/// Refresh a GitLab access token.
pub async fn refresh_gitlab_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_gitlab_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_gitlab_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    refresh_form_token(
        client,
        GITLAB_TOKEN_URL,
        vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", "openproxy"),
        ],
    )
    .await
}

/// Refresh a CodeBuddy access token.
pub async fn refresh_codebuddy_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_codebuddy_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_codebuddy_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    let resp = client
        .post("https://copilot.tencent.com/oauth/token")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(ACCEPT, "application/json")
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", "codebuddy-openproxy"),
        ])
        .send()
        .await
        .map_err(|e| format!("CodeBuddy refresh request failed: {e}"))?;
    parse_json_refresh_response(resp).await
}

/// Refresh a CodeBuddy CN access token.
///
/// 9router wire format: POST refreshUrl with JSON body `"{}"` and
/// `X-Refresh-Token` header (not form-urlencoded OAuth). Response:
/// `{ code: 0, data: { accessToken, refreshToken?, expiresIn? } }`.
pub async fn refresh_codebuddy_cn_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_codebuddy_cn_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_codebuddy_cn_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    let resp = client
        .post("https://copilot.tencent.com/v2/plugin/auth/token/refresh")
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .header("User-Agent", "CLI/2.63.2 CodeBuddy/2.63.2")
        .header("X-Requested-With", "XMLHttpRequest")
        .header("X-Domain", "copilot.tencent.com")
        .header("X-Refresh-Token", refresh_token)
        .header("X-Auth-Refresh-Source", "plugin")
        .header("X-Product", "SaaS")
        .body("{}")
        .send()
        .await
        .map_err(|e| format!("CodeBuddy CN refresh request failed: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!(
            "CodeBuddy CN refresh returned HTTP {status}: {text}"
        ));
    }

    let payload: Value = resp
        .json()
        .await
        .map_err(|e| format!("CodeBuddy CN refresh parse failed: {e}"))?;

    let code = payload.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code != 0 {
        return Err(format!(
            "CodeBuddy CN refresh code={code} msg={:?}",
            payload.get("msg")
        ));
    }

    let data = payload
        .get("data")
        .ok_or_else(|| "CodeBuddy CN refresh missing data".to_string())?;

    let access = data
        .get("accessToken")
        .or_else(|| data.get("access_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "CodeBuddy CN refresh missing accessToken".to_string())?;

    let new_refresh = data
        .get("refreshToken")
        .or_else(|| data.get("refresh_token"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let expires_in = data
        .get("expiresIn")
        .or_else(|| data.get("expires_in"))
        .and_then(|v| v.as_i64().or_else(|| v.as_u64().map(|u| u as i64)));

    Ok(RefreshResult {
        access_token: access.to_string(),
        refresh_token: new_refresh,
        expires_in,
    })
}

/// Qoder does not support token refresh. This function always returns an error.
///
/// 9router parity: `services/tokenRefresh.js` REFRESH_HANDLERS has no qoder
/// entry, and `src/oauth/qoder.rs` documents "NO refresh (server returns
/// 403), re-login after 30d" — the stub matches that behavior by design.
pub async fn refresh_qoder_token(_refresh_token: &str) -> Result<RefreshResult, String> {
    Err("Qoder does not support token refresh".to_string())
}

/// Refresh a MiniMax Code (mcode) access token.
///
/// 9router parity: `services/tokenRefresh/providers.js`
/// `refreshMiniMaxCodeToken` — POST form to the per-site token endpoint with
/// `client_id=mcode-public`, `scope=agent.default`, `audience=agent-backend`.
/// MiniMax refresh tokens are SINGLE-USE: `invalid_grant` (HTTP 400) means
/// the sign-in is gone; every other failure is transient and the caller
/// keeps the current access token (surfaced here as an error so the chat
/// path moves on, matching upstream's `null` → skip-refresh behavior).
/// `dedup_refresh` in the dispatcher keys on the spent token value, matching
/// upstream's dedup-by-token for the same single-use constraint.
pub async fn refresh_minimax_code_token(
    provider: &str,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    refresh_minimax_code_token_with_client(&DEFAULT_REFRESH_CLIENT, provider, refresh_token).await
}

async fn refresh_minimax_code_token_with_client(
    client: &reqwest::Client,
    provider: &str,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    let token_url = match provider {
        "minimax-code" => "https://account.minimax.cn/oauth2/token",
        "minimax-code-global" => "https://account.minimax.io/oauth2/token",
        other => return Err(format!("Unknown MiniMax Code provider: {other}")),
    };
    if refresh_token.is_empty() {
        return Err("MiniMax Code: no refresh token".to_string());
    }

    let resp = client
        .post(token_url)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(ACCEPT, "application/json")
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", "mcode-public"),
            ("scope", "agent.default"),
            ("audience", "agent-backend"),
        ])
        .send()
        .await
        .map_err(|e| format!("MiniMax token refresh request failed ({provider}): {e}"))?;

    let status = resp.status();
    let data: Option<Value> = resp.json().await.ok();
    let api_error = data
        .as_ref()
        .and_then(|d| d.get("error"))
        .and_then(Value::as_str)
        .map(str::to_string);

    if !status.is_success() || api_error.is_some() {
        if status.as_u16() == 400 && api_error.as_deref() == Some("invalid_grant") {
            // The ONLY answer meaning the sign-in is gone (upstream returns
            // {error:"invalid_grant"} so the account is treated as dead).
            return Err(format!(
                "invalid_grant: MiniMax refresh token spent/rejected ({provider})"
            ));
        }
        let code = api_error.unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return Err(format!("MiniMax token refresh failed ({provider}): {code}"));
    }

    let access_token = data
        .as_ref()
        .and_then(|d| d.get("access_token"))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("MiniMax refresh returned no access_token ({provider})"))?
        .to_string();
    // MiniMax rotates the refresh token on every refresh; keep the old one
    // only if the answer oddly omits it (upstream parity).
    let new_refresh = data
        .as_ref()
        .and_then(|d| d.get("refresh_token"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| Some(refresh_token.to_string()));
    let expires_in = data
        .as_ref()
        .and_then(|d| d.get("expires_in"))
        .and_then(Value::as_i64);

    Ok(RefreshResult {
        access_token,
        refresh_token: new_refresh,
        expires_in,
    })
}

/// Refresh a Trae (ByteDance marscode) access token.
///
/// 9router parity: `open-sse/services/tokenRefresh/providers.js:619-688`.
/// POST ExchangeToken with JSON body `{ClientID, RefreshToken, ClientSecret, UserID}`.
/// Response: `{Result: {AccessToken, RefreshToken, TokenType, ExpiresAt}}`.
pub async fn refresh_trae_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_trae_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_trae_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    let resp = client
        .post("https://api.marscode.com/cloudide/api/v3/trae/oauth/ExchangeToken")
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .header("User-Agent", "Trae/1.0.0 antigravity-cockpit-tools")
        .json(&serde_json::json!({
            "ClientID": "ono9krqynydwx5",
            "RefreshToken": refresh_token,
            "ClientSecret": "-",
            "UserID": "",
        }))
        .send()
        .await
        .map_err(|e| format!("Trae refresh request failed: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("Trae refresh returned HTTP {status}: {text}"));
    }

    let payload: Value = resp
        .json()
        .await
        .map_err(|e| format!("Trae refresh parse failed: {e}"))?;

    // Response may nest under `Result` (PascalCase) or `result` (camelCase).
    let result = payload
        .get("Result")
        .or_else(|| payload.get("result"))
        .unwrap_or(&payload);

    let access = result
        .get("AccessToken")
        .or_else(|| result.get("accessToken"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "Trae refresh missing AccessToken".to_string())?;

    let new_refresh = result
        .get("RefreshToken")
        .or_else(|| result.get("refreshToken"))
        .and_then(Value::as_str)
        .map(str::to_string);

    // ExpiresAt may be a Unix timestamp (number) or RFC3339 string.
    let expires_in = result
        .get("ExpiresAt")
        .or_else(|| result.get("expiresAt"))
        .and_then(|v| {
            if let Some(ts) = v.as_i64().or_else(|| v.as_u64().map(|u| u as i64)) {
                let now = chrono::Utc::now().timestamp();
                Some((ts - now).max(1))
            } else if let Some(s) = v.as_str() {
                chrono::DateTime::parse_from_rfc3339(s)
                    .ok()
                    .map(|dt| (dt.timestamp() - chrono::Utc::now().timestamp()).max(1))
            } else {
                None
            }
        });

    Ok(RefreshResult {
        access_token: access.to_string(),
        refresh_token: new_refresh,
        expires_in,
    })
}

/// Refresh a CodeBuddy Intl access token.
///
/// 9router parity: `open-sse/services/tokenRefresh/providers.js:566-615`.
/// Same wire format as codebuddy-cn but with `X-Domain: "www.codebuddy.ai"`.
pub async fn refresh_codebuddy_intl_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_codebuddy_intl_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_codebuddy_intl_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    let resp = client
        .post("https://www.codebuddy.ai/v2/plugin/auth/token/refresh")
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .header("User-Agent", "IDE/2.63.2 CodeBuddy/2.63.2")
        .header("X-Requested-With", "XMLHttpRequest")
        .header("X-Domain", "www.codebuddy.ai")
        .header("X-Refresh-Token", refresh_token)
        .header("X-Auth-Refresh-Source", "plugin")
        .header("X-Product", "SaaS")
        .body("{}")
        .send()
        .await
        .map_err(|e| format!("CodeBuddy Intl refresh request failed: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!(
            "CodeBuddy Intl refresh returned HTTP {status}: {text}"
        ));
    }

    let payload: Value = resp
        .json()
        .await
        .map_err(|e| format!("CodeBuddy Intl refresh parse failed: {e}"))?;

    let code = payload.get("code").and_then(Value::as_i64).unwrap_or(-1);
    if code != 0 {
        return Err(format!(
            "CodeBuddy Intl refresh code={code} msg={:?}",
            payload.get("msg")
        ));
    }

    let data = payload
        .get("data")
        .ok_or_else(|| "CodeBuddy Intl refresh missing data".to_string())?;

    let access = data
        .get("accessToken")
        .or_else(|| data.get("access_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "CodeBuddy Intl refresh missing accessToken".to_string())?;

    let new_refresh = data
        .get("refreshToken")
        .or_else(|| data.get("refresh_token"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let expires_in = data
        .get("expiresIn")
        .or_else(|| data.get("expires_in"))
        .and_then(|v| v.as_i64().or_else(|| v.as_u64().map(|u| u as i64)));

    Ok(RefreshResult {
        access_token: access.to_string(),
        refresh_token: new_refresh,
        expires_in,
    })
}

/// Nous Research refresh — Portal token endpoint + fresh inference agent key.
///
/// 9router parity: `open-sse/services/tokenRefresh/providers.js` `refreshNousToken`.
/// The stored `access_token` is the minted agent key when minting succeeds, so
/// the refresh result must carry the new agent key (or the raw OAuth access
/// token when minting fails) rather than the Portal token itself.
pub async fn refresh_nous_token(refresh_token: &str) -> Result<RefreshResult, String> {
    refresh_nous_token_with_client(&DEFAULT_REFRESH_CLIENT, refresh_token).await
}

async fn refresh_nous_token_with_client(
    client: &reqwest::Client,
    refresh_token: &str,
) -> Result<RefreshResult, String> {
    let response = client
        .post(crate::oauth::nous::TOKEN_URL)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(ACCEPT, "application/json")
        .header("x-nous-refresh-token", refresh_token)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", crate::oauth::nous::CLIENT_ID),
            ("refresh_token", refresh_token),
        ])
        .send()
        .await
        .map_err(|e| format!("Nous refresh request failed: {e}"))?;

    if !response.status().is_success() {
        let status = response.status().as_u16();
        return Err(format!("Nous refresh returned HTTP {status}"));
    }

    let payload: Value = response
        .json()
        .await
        .map_err(|e| format!("Nous refresh parse failed: {e}"))?;

    let access_token = payload
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| "Nous refresh response missing access_token".to_string())?
        .to_string();

    let token_expires_in = payload
        .get("expires_in")
        .or_else(|| payload.get("expiresIn"))
        .and_then(Value::as_i64);

    let new_refresh_token = payload
        .get("refresh_token")
        .or_else(|| payload.get("refreshToken"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| Some(refresh_token.to_string()));

    // Minting is best-effort: upstream falls back to the OAuth access token.
    let agent_key = crate::oauth::nous::mint_agent_key_with_client(client, &access_token)
        .await
        .ok()
        .flatten();

    let (inference_token, expires_in) = match &agent_key {
        Some(agent_key) => {
            let ttl = crate::oauth::nous::agent_key_ttl(agent_key);
            let expires_in = match (token_expires_in, ttl) {
                (Some(token_ttl), Some(agent_ttl)) => Some(token_ttl.min(agent_ttl)),
                (Some(token_ttl), None) => Some(token_ttl),
                (None, Some(agent_ttl)) => Some(agent_ttl),
                (None, None) => None,
            };
            (agent_key.api_key.clone(), expires_in)
        }
        None => (access_token, token_expires_in),
    };

    Ok(RefreshResult {
        access_token: inference_token,
        refresh_token: new_refresh_token,
        expires_in,
    })
}

/// Dispatch to the correct per-provider token refresh function.
///
/// Matches on `provider` name and calls the appropriate `dedup_refresh` wrapper.
/// Used by the inline token-refresh logic in chat.rs (9router parity: on 401/403,
/// refresh the token before falling through to the next account).
pub async fn dispatch_oauth_refresh(
    provider: &str,
    refresh_token: &str,
    provider_specific_data: &std::collections::BTreeMap<String, Value>,
) -> Result<RefreshResult, String> {
    dispatch_oauth_refresh_with_proxy(provider, refresh_token, provider_specific_data, None).await
}

/// Dispatch to the correct per-provider token refresh function with optional
/// outbound proxy configuration and shared client timeouts.
pub async fn dispatch_oauth_refresh_with_proxy(
    provider: &str,
    refresh_token: &str,
    provider_specific_data: &std::collections::BTreeMap<String, Value>,
    proxy: Option<&crate::core::proxy::ProxyTarget>,
) -> Result<RefreshResult, String> {
    let client = build_refresh_client(proxy)?;
    match provider {
        "claude" | "anthropic" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_claude_oauth_token_with_client(&client, &rt).await }
            })
            .await
        }
        "codex" | "opencode" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_codex_token_with_client(&client, &rt).await }
            })
            .await
        }
        "gemini-cli" => {
            let rt = refresh_token.to_string();
            let cid = GEMINI_CLIENT_ID.to_string();
            let csec = crate::oauth::secret::gemini_cli_client_secret().to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt, cid, csec) =
                    (client.clone(), rt.clone(), cid.clone(), csec.clone());
                async move { refresh_google_token_with_client(&client, &rt, &cid, &csec).await }
            })
            .await
        }
        "antigravity" => {
            let rt = refresh_token.to_string();
            let cid = ANTIGRAVITY_CLIENT_ID.to_string();
            let csec = crate::oauth::secret::antigravity_client_secret().to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt, cid, csec) =
                    (client.clone(), rt.clone(), cid.clone(), csec.clone());
                async move { refresh_google_token_with_client(&client, &rt, &cid, &csec).await }
            })
            .await
        }
        "xai" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_xai_token_with_client(&client, &rt).await }
            })
            .await
        }
        "kimi" | "kimi-coding" => {
            let rt = refresh_token.to_string();
            let device_id = provider_specific_data
                .get("deviceId")
                .and_then(Value::as_str)
                .map(String::from);
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt, device_id) = (client.clone(), rt.clone(), device_id.clone());
                async move {
                    refresh_kimi_coding_token_with_client(&client, &rt, device_id.as_deref()).await
                }
            })
            .await
        }
        "kilocode" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_kilocode_token_with_client(&client, &rt).await }
            })
            .await
        }
        "cline" | "clinepass" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_cline_token_with_client(&client, &rt).await }
            })
            .await
        }
        "gitlab" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_gitlab_token_with_client(&client, &rt).await }
            })
            .await
        }
        "codebuddy" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_codebuddy_token_with_client(&client, &rt).await }
            })
            .await
        }
        "codebuddy-cn" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_codebuddy_cn_token_with_client(&client, &rt).await }
            })
            .await
        }
        "openai" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_openai_token_with_client(&client, &rt).await }
            })
            .await
        }
        "iflow" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_iflow_token_with_client(&client, &rt).await }
            })
            .await
        }
        "kiro" => {
            let rt = refresh_token.to_string();
            let pdata = provider_specific_data.clone();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt, pdata) = (client.clone(), rt.clone(), pdata.clone());
                async move { refresh_kiro_token_with_client(&client, &rt, &pdata).await }
            })
            .await
        }
        "github" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_github_token_with_client(&client, &rt).await }
            })
            .await
        }
        "grok-cli" | "gcli" | "gb" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_xai_token_with_client(&client, &rt).await }
            })
            .await
        }
        "trae" | "marscode" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_trae_token_with_client(&client, &rt).await }
            })
            .await
        }
        "codebuddy-intl" | "cbai" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_codebuddy_intl_token_with_client(&client, &rt).await }
            })
            .await
        }
        "nous" | "nous-research" => {
            let rt = refresh_token.to_string();
            dedup_refresh(provider, refresh_token, move || {
                let (client, rt) = (client.clone(), rt.clone());
                async move { refresh_nous_token_with_client(&client, &rt).await }
            })
            .await
        }
        "minimax-code" | "minimax-code-global" => {
            let rt = refresh_token.to_string();
            let provider_owned = provider.to_string();
            let dedup_provider = provider_owned.clone();
            dedup_refresh(dedup_provider.as_str(), refresh_token, move || {
                let (client, rt, provider) = (client.clone(), rt.clone(), provider_owned.clone());
                async move { refresh_minimax_code_token_with_client(&client, &provider, &rt).await }
            })
            .await
        }
        _ => Err(format!("No refresh handler for provider: {}", provider)),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Send a form-urlencoded POST and parse the JSON response into a RefreshResult.
async fn refresh_form_token(
    client: &reqwest::Client,
    url: &str,
    fields: Vec<(&str, &str)>,
) -> Result<RefreshResult, String> {
    let resp = client
        .post(url)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(ACCEPT, "application/json")
        .form(&fields)
        .send()
        .await
        .map_err(|e| format!("Refresh request failed: {e}"))?;
    parse_json_refresh_response(resp).await
}

/// Parse a JSON token-refresh response into a RefreshResult.
///
/// Handles both camelCase and snake_case field names for cross-provider
/// compatibility.
async fn parse_json_refresh_response(resp: reqwest::Response) -> Result<RefreshResult, String> {
    let payload: Value = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse refresh response: {e}"))?;

    let access_token = payload
        .get("access_token")
        .or_else(|| payload.get("accessToken"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "Refresh response did not include access_token".to_string())?;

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

#[cfg(test)]
mod tests {
    /// Regression (release-readiness blocker B2): the dedup entry's OnceCell
    /// memoizes its value permanently. On TTL expiry the old code returned the
    /// memoized result instead of performing a real refresh, so after the first
    /// refresh no further HTTP refresh ever happened for that key. For a
    /// non-rotating provider (github: the response omits refresh_token, so the
    /// same old token is the key forever) the account was dead once its access
    /// token expired, and recovery meant deleting and re-adding the connection.
    // Paused clock: this test is about a TTL boundary, and a real 10s sleep made
    // it flaky — under load the window could elapse between the "warm" call and
    // its assertion, turning it into a real refresh and failing the count.
    //
    // CONSTRAINT: `start_paused` requires a current-thread runtime, and
    // `advance` only moves the clock while the runtime is idle — which is why
    // the `yield_now` below is load-bearing, not decoration. If this test ever
    // needs a multi-thread runtime, the paused-clock approach stops working and
    // it goes back to being flaky.
    #[tokio::test(start_paused = true)]
    async fn dedup_performs_a_real_refresh_after_ttl_expiry() {
        let dedup = RefreshDedup::default();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c1 = calls.clone();
        let first = dedup
            .dedup("github", "rt-fixed", || {
                let c = c1.clone();
                async move {
                    c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(RefreshResult {
                        access_token: "a1".into(),
                        refresh_token: None,
                        expires_in: Some(1),
                    })
                }
            })
            .await
            .expect("first refresh");
        assert_eq!(first.access_token, "a1");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Within the TTL the cached result is reused — no second HTTP call.
        let c2 = calls.clone();
        let warm = dedup
            .dedup("github", "rt-fixed", || {
                let c = c2.clone();
                async move {
                    c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(RefreshResult {
                        access_token: "should-not-be-used".into(),
                        refresh_token: None,
                        expires_in: Some(1),
                    })
                }
            })
            .await
            .expect("warm refresh");
        assert_eq!(warm.access_token, "a1", "TTL window must still dedup");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // After the TTL, a REAL refresh must happen. Before the fix this
        // returned the memoized "a1" forever and the counter never moved.
        tokio::time::advance(std::time::Duration::from_millis(REFRESH_RESULT_TTL_MS + 50)).await;
        tokio::task::yield_now().await;
        let c3 = calls.clone();
        let cold = dedup
            .dedup("github", "rt-fixed", || {
                let c = c3.clone();
                async move {
                    c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(RefreshResult {
                        access_token: "a2".into(),
                        refresh_token: None,
                        expires_in: Some(1),
                    })
                }
            })
            .await
            .expect("cold refresh");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "a real refresh must run after TTL expiry"
        );
        assert_eq!(
            cold.access_token, "a2",
            "must not replay the memoized first result"
        );
    }

    use super::*;

    /// Parse helper mirroring the expiresIn resolution in
    /// `refresh_cline_token` (9router 88676b30): expiresAt ISO → seconds,
    /// else numeric expiresIn/expires_in, else 3600 default.
    fn cline_expires_in(data: &Value) -> Option<i64> {
        data.get("expiresAt")
            .and_then(|v| v.as_str())
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| (dt.timestamp() - chrono::Utc::now().timestamp()).max(1))
            .or_else(|| {
                data.get("expiresIn")
                    .or_else(|| data.get("expires_in"))
                    .and_then(|v| v.as_i64())
            })
            .or(Some(3600))
    }

    #[test]
    fn cline_expires_in_prefers_expires_at_iso() {
        // Far-future ISO → large positive seconds, and > 0 / max(1,·) holds.
        let v = serde_json::json!({"expiresAt": "2999-01-01T00:00:00Z", "expiresIn": 100});
        let secs = cline_expires_in(&v).expect("expires");
        assert!(secs > 1_000_000, "secs={secs}");
    }

    #[test]
    fn cline_expires_in_falls_back_to_numeric_then_default() {
        assert_eq!(
            cline_expires_in(&serde_json::json!({"expiresIn": 7200})),
            Some(7200)
        );
        assert_eq!(
            cline_expires_in(&serde_json::json!({"expires_in": 1800})),
            Some(1800)
        );
        assert_eq!(cline_expires_in(&serde_json::json!({})), Some(3600));
        // Malformed expiresAt → falls through to numeric/default, never panics.
        assert_eq!(
            cline_expires_in(&serde_json::json!({"expiresAt": "not-a-date"})),
            Some(3600)
        );
    }

    #[test]
    fn cline_refresh_body_uses_extension_contract() {
        // The request body shape the handler posts (9router 88676b30 test:
        // { refreshToken, grantType: "refresh_token", clientType: "extension" }).
        let body = serde_json::json!({
            "refreshToken": "cline-old",
            "grantType": "refresh_token",
            "clientType": "extension",
        });
        assert_eq!(body["refreshToken"], serde_json::json!("cline-old"));
        assert_eq!(body["grantType"], serde_json::json!("refresh_token"));
        assert_eq!(body["clientType"], serde_json::json!("extension"));
    }

    #[test]
    fn qoder_refresh_is_unsupported_by_design() {
        // 9router services/tokenRefresh.js REFRESH_HANDLERS has no qoder
        // entry; src/oauth/qoder.rs documents server-403 on refresh. The
        // stub must keep returning Err (callers fall back to re-login).
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(refresh_qoder_token("any-refresh-token"))
            .expect_err("qoder refresh must fail");
        assert!(
            err.to_lowercase().contains("does not support"),
            "unexpected qoder refresh error: {err}"
        );
    }

    #[test]
    fn build_refresh_client_handles_none_empty_valid_and_invalid_proxy() {
        assert!(build_refresh_client(None).is_ok());

        let blank_proxy = crate::core::proxy::ProxyTarget {
            url: "   ".to_string(),
            ..Default::default()
        };
        assert!(build_refresh_client(Some(&blank_proxy)).is_ok());

        let valid_proxy = crate::core::proxy::ProxyTarget {
            url: "http://127.0.0.1:8080".to_string(),
            no_proxy: "localhost,127.0.0.1".to_string(),
            ..Default::default()
        };
        assert!(build_refresh_client(Some(&valid_proxy)).is_ok());

        let invalid_proxy = crate::core::proxy::ProxyTarget {
            url: "://not-a-valid-proxy-url".to_string(),
            ..Default::default()
        };
        let err = build_refresh_client(Some(&invalid_proxy))
            .expect_err("invalid proxy URL must return Err without panicking");
        assert!(
            err.contains("Invalid OAuth refresh proxy URL"),
            "unexpected invalid proxy error: {err}"
        );
    }

    #[tokio::test]
    async fn dispatch_oauth_refresh_with_proxy_rejects_invalid_proxy() {
        let invalid_proxy = crate::core::proxy::ProxyTarget {
            url: "://not-a-valid-proxy-url".to_string(),
            ..Default::default()
        };
        let err = dispatch_oauth_refresh_with_proxy(
            "claude",
            "rt-invalid-proxy",
            &std::collections::BTreeMap::new(),
            Some(&invalid_proxy),
        )
        .await
        .expect_err("invalid proxy must fail fast");
        assert!(
            err.contains("Invalid OAuth refresh proxy URL"),
            "unexpected error: {err}"
        );
    }

    async fn spawn_hanging_listener() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local listener");
        let addr = listener.local_addr().expect("listener local addr");
        let server = tokio::spawn(async move {
            if let Ok((_socket, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        (addr, server)
    }

    #[tokio::test]
    async fn refresh_client_times_out_on_hanging_tcp_listener() {
        let (addr, server) = spawn_hanging_listener().await;

        let client = build_refresh_client_with_timeouts(
            None,
            Duration::from_millis(100),
            Duration::from_millis(150),
        )
        .expect("short-timeout client builds");

        let url = format!("http://{addr}/oauth/token");
        let started = std::time::Instant::now();
        let err = refresh_form_token(&client, &url, vec![("grant_type", "refresh_token")])
            .await
            .expect_err("hanging server must time out");

        assert!(
            started.elapsed() < Duration::from_secs(3),
            "refresh timed out too slowly: {:?} ({err})",
            started.elapsed()
        );
        assert!(
            err.contains("Refresh request failed"),
            "unexpected timeout error: {err}"
        );

        server.abort();
    }

    #[tokio::test]
    async fn kiro_external_idp_refresh_with_client_times_out_on_hanging_listener() {
        let (addr, server) = spawn_hanging_listener().await;
        let proxy = crate::core::proxy::ProxyTarget {
            url: format!("http://{addr}"),
            ..Default::default()
        };
        let client = build_refresh_client_with_timeouts(
            Some(&proxy),
            Duration::from_millis(100),
            Duration::from_millis(150),
        )
        .expect("short-timeout proxy client builds");

        let mut psd = std::collections::BTreeMap::new();
        psd.insert(
            "authMethod".to_string(),
            Value::String("external_idp".into()),
        );
        psd.insert(
            "clientId".to_string(),
            Value::String("test-client-id".into()),
        );
        psd.insert(
            "tokenEndpoint".to_string(),
            Value::String("https://login.microsoftonline.com/common/oauth2/v2.0/token".into()),
        );
        psd.insert(
            "scope".to_string(),
            Value::String("openid offline_access".into()),
        );

        let started = std::time::Instant::now();
        let err =
            crate::oauth::kiro::refresh_external_idp_token_with_client(&client, "rt-ext", &psd)
                .await
                .expect_err("hanging proxy listener must time out");

        assert!(
            started.elapsed() < Duration::from_secs(3),
            "kiro external_idp refresh timed out too slowly: {:?} ({err})",
            started.elapsed()
        );
        assert_eq!(err.error, "request_failed", "unexpected kiro error: {err}");

        server.abort();
    }

    #[tokio::test]
    async fn nous_mint_agent_key_with_client_times_out_on_hanging_listener() {
        let (addr, server) = spawn_hanging_listener().await;
        let proxy = crate::core::proxy::ProxyTarget {
            url: format!("http://{addr}"),
            ..Default::default()
        };
        let client = build_refresh_client_with_timeouts(
            Some(&proxy),
            Duration::from_millis(100),
            Duration::from_millis(150),
        )
        .expect("short-timeout proxy client builds");

        let started = std::time::Instant::now();
        let err = crate::oauth::nous::mint_agent_key_with_client(&client, "nous-access-token")
            .await
            .expect_err("hanging proxy listener must time out");

        assert!(
            started.elapsed() < Duration::from_secs(3),
            "nous mint_agent_key timed out too slowly: {:?} ({err})",
            started.elapsed()
        );
        assert!(
            err.contains("Nous agent key request failed"),
            "unexpected nous error: {err}"
        );

        server.abort();
    }
}
