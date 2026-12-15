//! Precise-501 chat/media transports whose oracle protocol is
//! plain HTTP given a stored credential: zed, trae, windsurf,
//! perplexity-web, grok-web (chat + image/video), uc-web (image/video).
//!
//! Oracle sources: `js/9router/open-sse/executors/{zed,trae,windsurf,
//! perplexity-web,grok-web,uc-web}.js` (+ `shared/.zedAuth.orig.js`).
//! Pure shaping already ported in sibling modules is reused
//! (`executors_zed::unwrap_zed_line`, `executors_trae::flatten_query`,
//! `executors_windsurf::{build_get_chat_message_request,
//! decode_completion_chunk}`, `executors_perplexity_web::*`,
//! `executors_grok_web::*`, `executors_uc_web::list_uc_*_models`,
//! `grok_tls_client::grok_tls_fetch`).
//!
//! Transports are buffered (full upstream body read, then parsed):
//! `ChatOutcome.deltas` preserves the upstream delta sequence so the
//! server can re-emit SSE. Every entry point takes a base-url
//! override seam for loopback mocks; grok uses the BoringSSL
//! impersonating client unless an override is set (loopback).

#![forbid(unsafe_code)]

use crate::precise_media::{
    MAX_DECOMPRESSED_FRAME_BYTES, MediaArtifact, TransportError, TransportResult,
    read_decompressed_capped,
};
use base64::Engine as _;
use openproxy_core::upstream_body::{
    MAX_UPSTREAM_BODY_BYTES, MAX_UPSTREAM_MEDIA_BYTES, read_body_capped, read_json_capped,
    read_text_capped,
};
use serde_json::{Value, json};
use std::time::Duration;

fn upstream(message: impl Into<String>) -> TransportError {
    TransportError::new(502, message)
}

fn client(timeout_secs: u64) -> TransportResult<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| upstream(e.to_string()))
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Buffered chat result shared by the precise chat transports.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChatOutcome {
    pub content: String,
    pub reasoning: String,
    /// Upstream content deltas in order (for SSE re-emission).
    pub deltas: Vec<String>,
    pub reasoning_deltas: Vec<String>,
    pub finish_reason: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub tool_calls: Vec<Value>,
    /// Provider-specific continuation id (perplexity backend_uuid,
    /// grok responseId, trae session id, …).
    pub session_id: Option<String>,
    pub fingerprint: Option<String>,
}

impl ChatOutcome {
    fn new() -> Self {
        Self {
            finish_reason: "stop".to_string(),
            ..Default::default()
        }
    }
}

// ---------------------------------------------------------------------------
// zed (executors/zed.js + shared/.zedAuth.orig.js)
// ---------------------------------------------------------------------------

pub const ZED_CLOUD_BASE: &str = "https://cloud.zed.dev";

#[derive(Debug, Clone, Default)]
pub struct ZedCredentials {
    pub user_id: String,
    pub access_token: String,
    pub organization_id: Option<String>,
    pub system_id: Option<String>,
}

impl ZedCredentials {
    fn user_auth_header(&self) -> TransportResult<String> {
        if self.user_id.is_empty() || self.access_token.is_empty() {
            return Err(TransportError::new(
                401,
                "Zed credential is missing userId or accessToken",
            ));
        }
        Ok(format!("{} {}", self.user_id, self.access_token))
    }
}

/// `resolveZedOrganizationId`: explicit psd id → user default →
/// personal org → first org. Accepts string / `[id]` / `{id}` shapes.
pub fn zed_resolve_organization_id(explicit: Option<&Value>, user_info: Option<&Value>) -> String {
    fn normalize(value: Option<&Value>) -> String {
        match value {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(items)) => items
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            Some(Value::Object(map)) => map
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            _ => String::new(),
        }
    }
    let from_explicit = normalize(explicit);
    if !from_explicit.is_empty() {
        return from_explicit;
    }
    if let Some(user) = user_info {
        let from_user = normalize(
            user.get("default_organization_id")
                .or_else(|| user.get("defaultOrganizationId")),
        );
        if !from_user.is_empty() {
            return from_user;
        }
        if let Some(orgs) = user.get("organizations").and_then(Value::as_array) {
            let org = orgs
                .iter()
                .find(|o| o.get("is_personal").and_then(Value::as_bool) == Some(true))
                .or_else(|| orgs.first());
            return normalize(org.and_then(|o| o.get("id")));
        }
    }
    String::new()
}

async fn zed_fetch_json(
    http: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    creds: &ZedCredentials,
    bearer: Option<&str>,
    body: Option<Value>,
) -> TransportResult<Value> {
    let mut req = http
        .request(method, url)
        .header("Accept", "application/json");
    match bearer {
        Some(token) => req = req.header("Authorization", format!("Bearer {token}")),
        None => req = req.header("Authorization", creds.user_auth_header()?),
    }
    if let Some(system_id) = &creds.system_id
        && !system_id.is_empty()
    {
        req = req.header("x-zed-system-id", system_id);
    }
    if let Some(body) = body {
        req = req.json(&body);
    }
    let res = req.send().await.map_err(|e| upstream(e.to_string()))?;
    let status = res.status().as_u16();
    let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    let data: Value = openproxy_core::json_depth::parse_guarded_json_str(&text)
        .unwrap_or_else(|_| json!({"raw": text}));
    if status != 200 {
        let message = data
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| {
                data.get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
            })
            .or_else(|| data.get("error").and_then(Value::as_str))
            .unwrap_or(&text)
            .to_string();
        return Err(TransportError::new(status, message));
    }
    Ok(data)
}

/// `fetchZedLlmToken`: resolve org (via `/client/users/me` when not
/// stored), then POST `/client/llm_tokens`. Token may be a string,
/// `[token]`, or `{value}`.
pub async fn zed_fetch_llm_token(
    creds: &ZedCredentials,
    base_url_override: Option<&str>,
) -> TransportResult<String> {
    let base = base_url_override
        .unwrap_or(ZED_CLOUD_BASE)
        .trim_end_matches('/');
    let http = client(60)?;
    let mut organization_id = creds.organization_id.clone().unwrap_or_default();
    if organization_id.is_empty() {
        let user = zed_fetch_json(
            &http,
            reqwest::Method::GET,
            &format!("{base}/client/users/me"),
            creds,
            None,
            None,
        )
        .await?;
        organization_id = zed_resolve_organization_id(None, Some(&user));
    }
    if organization_id.is_empty() {
        return Err(upstream("No Zed organization selected"));
    }
    let data = zed_fetch_json(
        &http,
        reqwest::Method::POST,
        &format!("{base}/client/llm_tokens"),
        creds,
        None,
        Some(json!({"organization_id": organization_id})),
    )
    .await?;
    let token = match data.get("token") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .first()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        Some(Value::Object(map)) => map
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    };
    if token.is_empty() {
        return Err(upstream("Zed did not return an LLM token"));
    }
    Ok(token)
}

/// Parse a Zed NDJSON completions body into provider events.
/// Status `failed` becomes an error (oracle emits an error chunk);
/// `stream_ended`/`[DONE]` terminate.
pub fn zed_parse_ndjson(body: &str, model: &str) -> TransportResult<Vec<Value>> {
    let mut events = Vec::new();
    for line in body.lines() {
        let parsed = crate::executors_zed::unwrap_zed_line(Some(&Value::String(line.to_string())))
            .map_err(|e| upstream(e.message()))?;
        match parsed {
            None => continue,
            Some(crate::executors_zed::ZedLine::Done) => break,
            Some(crate::executors_zed::ZedLine::Event(event)) => events.push(event),
            Some(crate::executors_zed::ZedLine::Status(status)) => {
                let normalized = crate::executors_zed::normalize_status(&status);
                let value = normalized.to_value();
                let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
                if kind == "failed" || value.get("failed").is_some() {
                    let failed = value.get("failed").cloned().unwrap_or(value.clone());
                    let message = failed
                        .get("message")
                        .and_then(Value::as_str)
                        .or_else(|| failed.get("error").and_then(Value::as_str))
                        .or_else(|| failed.get("code").and_then(Value::as_str))
                        .unwrap_or("request failed");
                    return Err(upstream(format!("[Zed error] {message} (model {model})")));
                }
                if kind == "stream_ended" {
                    break;
                }
            }
        }
    }
    Ok(events)
}

/// Oracle `parseError` for non-200 completions.
pub fn zed_parse_error(status: u16, body_text: &str) -> TransportError {
    let parsed: Value =
        openproxy_core::json_depth::parse_guarded_json_str(body_text).unwrap_or(Value::Null);
    let code = parsed
        .get("code")
        .and_then(Value::as_str)
        .or_else(|| {
            parsed
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    let raw = parsed
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| {
            parsed
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
        })
        .unwrap_or(body_text);
    if code == "trial_blocked" {
        return TransportError::new(
            status,
            format!(
                "Zed trial access is blocked upstream. The account can list hosted models, but Zed is refusing completions until trial/billing access is enabled or unblocked. Zed says: {raw}"
            ),
        );
    }
    if !code.is_empty() {
        return TransportError::new(status, format!("Zed {code}: {raw}"));
    }
    TransportError::new(
        status,
        if raw.is_empty() {
            format!("Zed upstream error: {status}")
        } else {
            raw.to_string()
        },
    )
}

/// Full Zed turn: LLM-token exchange (with one refresh on
/// 401/expired/outdated-token headers, oracle `zedLlmFetch`) +
/// POST `/completions`. `provider_request` is the already-translated
/// provider-shaped body (Claude/Gemini/Responses/xAI) — translation
/// stays with the server's existing translators, exactly like the
/// oracle executor receives it from `buildProviderRequest`.
/// Returns raw provider events for the response translator.
pub async fn zed_completions(
    creds: &ZedCredentials,
    model: &str,
    provider: &str,
    provider_request: Value,
    thread_id: Option<&str>,
    prompt_id: Option<&str>,
    base_url_override: Option<&str>,
) -> TransportResult<Vec<Value>> {
    let base = base_url_override
        .unwrap_or(ZED_CLOUD_BASE)
        .trim_end_matches('/');
    let http = client(300)?;
    let payload = json!({
        "thread_id": thread_id,
        "prompt_id": prompt_id,
        "provider": provider,
        "model": model,
        "provider_request": provider_request,
    });
    for attempt in 0..2 {
        let token = zed_fetch_llm_token(creds, base_url_override).await?;
        let res = http
            .post(format!("{base}/completions"))
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/x-ndjson, text/event-stream, */*")
            .header("User-Agent", "9router/zed")
            .header("x-zed-version", "0.200.0")
            .header("x-zed-client-supports-status-messages", "true")
            .header(
                "x-zed-client-supports-stream-ended-request-completion-status",
                "true",
            )
            .json(&payload)
            .send()
            .await
            .map_err(|e| upstream(e.to_string()))?;
        let status = res.status().as_u16();
        let expired = res.headers().contains_key("x-zed-expired-token")
            || res.headers().contains_key("x-zed-outdated-token");
        let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| upstream(e.to_string()))?;
        if (status == 401 || expired) && attempt == 0 {
            continue;
        }
        if status != 200 {
            return Err(zed_parse_error(status, &text));
        }
        return zed_parse_ndjson(&text, model);
    }
    Err(upstream("Zed completions failed after token refresh"))
}

/// `resolveZedModels` live catalog (raw `/models` JSON).
pub async fn zed_models(
    creds: &ZedCredentials,
    base_url_override: Option<&str>,
) -> TransportResult<Value> {
    let base = base_url_override
        .unwrap_or(ZED_CLOUD_BASE)
        .trim_end_matches('/');
    let token = zed_fetch_llm_token(creds, base_url_override).await?;
    let http = client(60)?;
    let res = http
        .get(format!("{base}/models"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json")
        .header("x-zed-client-supports-x-ai", "true")
        .send()
        .await
        .map_err(|e| upstream(e.to_string()))?;
    let status = res.status().as_u16();
    let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    if status != 200 {
        return Err(TransportError::new(
            status,
            format!("Zed models failed: {status} {text}"),
        ));
    }
    openproxy_core::json_depth::parse_guarded_json_str(&text).map_err(|e| upstream(e.to_string()))
}

// ---------------------------------------------------------------------------
// trae (executors/trae.js)
// ---------------------------------------------------------------------------

pub const TRAE_BASE: &str = "https://core-normal.trae.ai/api/remote/v1";
const TRAE_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";

pub fn trae_resolve_mode(model: &str) -> (&'static str, &'static str, String) {
    let m = model.trim().to_lowercase();
    if matches!(m.as_str(), "work" | "auto-work" | "solo-work") {
        return ("work", "auto", String::new());
    }
    if m.is_empty() || m == "auto" {
        ("code", "auto", String::new())
    } else {
        ("code", "manual", model.to_string())
    }
}

/// Oracle `commonParams` (JSON-encoded string inside initial_message).
pub fn trae_common_params(psd: &Value, mode: &str) -> String {
    let get = |key: &str, fallback: &str| -> String {
        psd.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback)
            .to_string()
    };
    json!({
        "language": "en-us",
        "app_language": get("appLanguage", "en"),
        "quality": "stable",
        "app_version": get("appVersion", "1.0.0.1229"),
        "web_id": get("webId", ""),
        "user_identity": get("userIdentity", "Free"),
        "is_freshman": "0",
        "biz_user_id": get("bizUserId", ""),
        "user_unique_id": get("userUniqueId", ""),
        "scope": get("scope", "marscode-us"),
        "tenant": get("tenant", "marscode"),
        "region": get("region", "US-East"),
        "aiRegion": get("aiRegion", &get("region", "US-East")),
        "is_privacy_mode": 0,
        "privacy_mode": "off",
        "solo_chat_mode": mode,
    })
    .to_string()
}

/// Oracle `createSession` request body.
pub fn trae_create_session_body(model: &str, query: &str, psd: &Value) -> Value {
    let (mode, strategy, model_name) = trae_resolve_mode(model);
    json!({
        "mode": mode,
        "environment_id": "default",
        "initial_message": {
            "chat_session_id": "",
            "content": [],
            "query": query,
            "model_name": model_name,
            "agent_type": "solo_agent_remote",
            "model_selection_strategy": strategy,
            "common_params": trae_common_params(psd, mode),
        },
        "env": "remote",
        "auto_create_project": false,
        "origin": "web",
    })
}

/// Parse Trae events SSE text into an outcome. `plan_item.thought`
/// is cumulative per plan-item id (longest wins, order of first
/// sight); `token_usage` carries usage; `error`/`done` terminate.
pub fn trae_parse_events(sse_text: &str) -> TransportResult<ChatOutcome> {
    let mut outcome = ChatOutcome::new();
    let mut order: Vec<String> = Vec::new();
    let mut thoughts: std::collections::HashMap<String, String> = Default::default();
    let mut sent = 0usize;
    let mut event: Option<String> = None;
    for raw_line in sse_text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("event:") {
            event = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            let payload = rest.trim();
            let data: Value = openproxy_core::json_depth::parse_guarded_json_str(payload)
                .unwrap_or_else(|_| json!({"_raw": payload}));
            match event.as_deref() {
                Some("error") => {
                    let code = data.get("code").and_then(Value::as_str).unwrap_or("");
                    let message = data.get("message").and_then(Value::as_str).unwrap_or("");
                    return Err(upstream(format!("trae {code}: {message}")));
                }
                Some("token_usage") => {
                    outcome.prompt_tokens = data
                        .get("prompt_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    outcome.completion_tokens = data
                        .get("completion_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                }
                Some("plan_item") => {
                    if let Some(pid) = data.get("id").and_then(Value::as_str) {
                        if !thoughts.contains_key(pid) {
                            order.push(pid.to_string());
                        }
                        let thought = data.get("thought").and_then(Value::as_str).unwrap_or("");
                        let entry = thoughts.entry(pid.to_string()).or_default();
                        if thought.len() >= entry.len() {
                            *entry = thought.to_string();
                        }
                        let full: String = order.iter().map(|id| thoughts[id].as_str()).collect();
                        if full.len() > sent {
                            outcome.deltas.push(full[sent..].to_string());
                            sent = full.len();
                        }
                    }
                }
                Some("done") => break,
                _ => {}
            }
        } else if line.is_empty() {
            event = None;
        }
    }
    outcome.content = order.iter().map(|id| thoughts[id].as_str()).collect();
    Ok(outcome)
}

/// Full Trae turn: POST `/chat_sessions`, then GET events SSE.
/// `jwt` is the stored Cloud-IDE-JWT access token.
pub async fn trae_chat(
    jwt: &str,
    model: &str,
    messages: &Value,
    psd: &Value,
    base_url_override: Option<&str>,
) -> TransportResult<ChatOutcome> {
    let base = base_url_override.unwrap_or(TRAE_BASE).trim_end_matches('/');
    let query = crate::executors_trae::flatten_query_value(messages)
        .map_err(|e| TransportError::new(400, e))?;
    let headers = |stream: bool| {
        let mut h = reqwest::header::HeaderMap::new();
        let put = |h: &mut reqwest::header::HeaderMap, name: &str, value: &str| {
            if let (Ok(n), Ok(v)) = (
                reqwest::header::HeaderName::from_bytes(name.as_bytes()),
                reqwest::header::HeaderValue::from_str(value),
            ) {
                h.insert(n, v);
            }
        };
        put(&mut h, "Authorization", &format!("Cloud-IDE-JWT {jwt}"));
        put(&mut h, "Content-Type", "application/json");
        put(&mut h, "X-Trae-Client-Type", "web");
        put(
            &mut h,
            "X-Preferenced-Language",
            psd.get("appLanguage")
                .and_then(Value::as_str)
                .unwrap_or("en"),
        );
        put(
            &mut h,
            "x-user-region",
            psd.get("userRegion")
                .and_then(Value::as_str)
                .unwrap_or("US"),
        );
        put(&mut h, "Referer", "https://solo.trae.ai/");
        put(&mut h, "User-Agent", TRAE_UA);
        put(
            &mut h,
            "Accept",
            if stream {
                "text/event-stream"
            } else {
                "application/json"
            },
        );
        h
    };
    let http = client(300)?;
    let res = http
        .post(format!("{base}/chat_sessions"))
        .headers(headers(true))
        .json(&trae_create_session_body(model, &query, psd))
        .send()
        .await
        .map_err(|e| upstream(e.to_string()))?;
    let status = res.status().as_u16();
    let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    if status != 200 {
        return Err(TransportError::new(status, format!("[{status}] {text}")));
    }
    let body: Value = openproxy_core::json_depth::parse_guarded_json_str(&text)
        .map_err(|e| upstream(format!("Trae parse: {e}")))?;
    if body.get("code").and_then(Value::as_i64) != Some(0) {
        return Err(upstream(format!("Trae create_session: {body}")));
    }
    let session_id = body
        .pointer("/data/chat_session_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let message_id = body
        .pointer("/data/message_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let events_url = format!(
        "{base}/chat_sessions/{session_id}/events?reply_to_message_id={}",
        url::form_urlencoded::byte_serialize(message_id.as_bytes()).collect::<String>()
    );
    let res = http
        .get(&events_url)
        .headers(headers(true))
        .send()
        .await
        .map_err(|e| upstream(e.to_string()))?;
    if !res.status().is_success() {
        return Err(TransportError::new(
            res.status().as_u16(),
            format!("[{}] events stream failed", res.status().as_u16()),
        ));
    }
    let sse = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    let mut outcome = trae_parse_events(&sse)?;
    outcome.session_id = Some(session_id);
    Ok(outcome)
}

// ---------------------------------------------------------------------------
// windsurf (executors/windsurf.js — gRPC-web GetChatMessage)
// ---------------------------------------------------------------------------

pub const WINDSURF_CHAT_URL: &str =
    "https://server.codeium.com/exa.language_server_pb.LanguageServerService/GetChatMessage";

fn bytes_marker(value: &Value) -> Vec<u8> {
    value
        .get("$bytes")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|n| n.as_u64().map(|b| b as u8))
                .collect()
        })
        .unwrap_or_default()
}

/// Parse a gRPC-web response body: 5-byte frames (flag + BE length),
/// `0x80` trailer carries `grpc-status`/`grpc-message`, `0x01` is
/// gzip-compressed payload. Returns the chat outcome.
pub fn windsurf_parse_frames(body: &[u8]) -> TransportResult<ChatOutcome> {
    let mut outcome = ChatOutcome::new();
    let mut offset = 0usize;
    let mut error: Option<String> = None;
    while offset + 5 <= body.len() {
        let flag = body[offset];
        let len = u32::from_be_bytes([
            body[offset + 1],
            body[offset + 2],
            body[offset + 3],
            body[offset + 4],
        ]) as usize;
        if offset + 5 + len > body.len() {
            break;
        }
        let payload = &body[offset + 5..offset + 5 + len];
        offset += 5 + len;
        if flag & 0x80 != 0 {
            let trailer = String::from_utf8_lossy(payload);
            for line in trailer.lines() {
                if let Some(rest) = line.to_lowercase().strip_prefix("grpc-status:")
                    && rest.trim() != "0"
                {
                    let message = trailer
                        .lines()
                        .find_map(|l| {
                            l.to_lowercase()
                                .strip_prefix("grpc-message:")
                                .map(|m| m.trim().to_string())
                        })
                        .map(|m| {
                            url::form_urlencoded::parse(m.as_bytes())
                                .map(|(k, v)| format!("{k}{v}"))
                                .collect::<String>()
                        })
                        .unwrap_or_else(|| format!("gRPC status {}", rest.trim()));
                    error = Some(message);
                }
            }
            continue;
        }
        let decoded: Vec<u8> = if flag & 0x01 != 0 {
            read_decompressed_capped(
                flate2::read::GzDecoder::new(payload),
                MAX_DECOMPRESSED_FRAME_BYTES,
            )
            .map_err(|e| upstream(format!("windsurf gzip frame: {e}")))?
        } else {
            payload.to_vec()
        };
        let chunk = crate::executors_windsurf::decode_completion_chunk(json!({
            "$bytes": decoded.iter().map(|b| Value::from(*b)).collect::<Vec<_>>()
        }))
        .map_err(upstream)?;
        match chunk.get("kind").and_then(Value::as_str) {
            Some("content") => {
                if let Some(text) = chunk.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    outcome.deltas.push(text.to_string());
                    outcome.content.push_str(text);
                }
            }
            Some("done") => {
                outcome.prompt_tokens = chunk
                    .get("promptTokens")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as u64;
                outcome.completion_tokens = chunk
                    .get("completionTokens")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as u64;
            }
            Some("error") => {
                error = Some(
                    chunk
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("windsurf error")
                        .to_string(),
                );
            }
            _ => {}
        }
    }
    if let Some(message) = error {
        return Err(upstream(message));
    }
    Ok(outcome)
}

/// Full Windsurf turn. `messages` is the OpenAI messages array;
/// content arrays flatten to their text parts (oracle
/// `openAIMessagesToWs`).
pub async fn windsurf_chat(
    api_key: &str,
    model: &str,
    messages: &Value,
    base_url_override: Option<&str>,
) -> TransportResult<ChatOutcome> {
    let ws_model = crate::executors_windsurf::resolve_ws_model_id(Value::String(model.to_string()))
        .map_err(upstream)?;
    let mut ws_messages: Vec<Value> = Vec::new();
    if let Some(items) = messages.as_array() {
        for m in items {
            let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
            let content = match m.get("content") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(""),
                _ => String::new(),
            };
            let mut row = json!({"role": role, "content": content});
            if let Some(tc) = m.get("tool_call_id").and_then(Value::as_str) {
                row["toolCallId"] = Value::String(tc.to_string());
            }
            ws_messages.push(row);
        }
    }
    if ws_messages.is_empty() {
        ws_messages.push(json!({"role": "user", "content": ""}));
    }
    let proto = crate::executors_windsurf::build_get_chat_message_request(
        Value::String(api_key.to_string()),
        ws_model,
        Value::Array(ws_messages),
    )
    .map_err(upstream)?;
    let framed = crate::executors_windsurf::grpc_web_frame(proto).map_err(upstream)?;
    let url = base_url_override.unwrap_or(WINDSURF_CHAT_URL);
    let http = client(300)?;
    let mut req = http
        .post(url)
        .header("Content-Type", "application/grpc-web+proto")
        .header("Accept", "application/grpc-web+proto")
        .header("User-Agent", "windsurf/3.14.0")
        .header("X-Grpc-Web", "1")
        .body(bytes_marker(&framed));
    if !api_key.is_empty() {
        req = req.header("Authorization", format!("Bearer {api_key}"));
    }
    let res = req.send().await.map_err(|e| upstream(e.to_string()))?;
    let status = res.status().as_u16();
    let body = read_body_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    if status != 200 {
        return Err(TransportError::new(
            status,
            format!(
                "Windsurf returned HTTP {status}: {}",
                String::from_utf8_lossy(&body[..body.len().min(300)])
            ),
        ));
    }
    windsurf_parse_frames(&body)
}

// ---------------------------------------------------------------------------
// perplexity-web (executors/perplexity-web.js)
// ---------------------------------------------------------------------------

pub const PERPLEXITY_SSE_ENDPOINT: &str = "https://www.perplexity.ai/rest/sse/perplexity_ask";
const PPLX_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";

/// Oracle MODEL_MAP / THINKING_MAP resolution.
pub fn perplexity_model_pref(model: &str, thinking: bool) -> (&'static str, String) {
    let thinking_map = [
        ("pplx-gpt", "gpt54_thinking"),
        ("pplx-sonnet", "claude46sonnetthinking"),
        ("pplx-opus", "claude46opusthinking"),
    ];
    if thinking && let Some((_, pref)) = thinking_map.iter().find(|(k, _)| *k == model) {
        return ("copilot", pref.to_string());
    }
    let map: [(&str, &str, &str); 7] = [
        ("pplx-auto", "concise", "pplx_pro"),
        ("pplx-sonar", "copilot", "experimental"),
        ("pplx-gpt", "copilot", "gpt54"),
        ("pplx-gemini", "copilot", "gemini31pro_high"),
        ("pplx-sonnet", "copilot", "claude46sonnet"),
        ("pplx-opus", "copilot", "claude46opus"),
        ("pplx-nemotron", "copilot", "nv_nemotron_3_super"),
    ];
    match map.iter().find(|(k, _, _)| *k == model) {
        Some((_, mode, pref)) => (mode, pref.to_string()),
        None => ("copilot", model.to_string()),
    }
}

/// Oracle `cleanResponse` (citations, grok tags, xml decl, response
/// tags; optional whitespace collapse + trim).
pub fn perplexity_clean_response(text: &str, strip: bool) -> String {
    use std::sync::LazyLock;
    static CITATION: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\[\d+\]").unwrap());
    static GROK_TAG: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?s)<grok:[^>]*>.*?</grok:[^>]*>").unwrap());
    static GROK_SELF: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"<grok:[^>]*/>").unwrap());
    static XML_DECL: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"<[?]xml[^?]*[?]>").unwrap());
    static RESPONSE_TAG: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)</?response\b[^>]*>").unwrap());
    static MULTI_SPACE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r" {2,}").unwrap());
    static MULTI_NL: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\n{3,}").unwrap());
    let mut t = XML_DECL.replace_all(text, "").into_owned();
    t = CITATION.replace_all(&t, "").into_owned();
    t = GROK_TAG.replace_all(&t, "").into_owned();
    t = GROK_SELF.replace_all(&t, "").into_owned();
    t = RESPONSE_TAG.replace_all(&t, "").into_owned();
    if strip {
        t = MULTI_SPACE.replace_all(&t, " ").into_owned();
        t = MULTI_NL.replace_all(&t, "\n\n").into_owned();
        t = t.trim().to_string();
    }
    t
}

/// Parse Perplexity SSE text (oracle `readPplxSseEvents` +
/// `extractContent`): markdown blocks accumulate, plan/search steps
/// become reasoning, `backend_uuid` is the continuation id.
pub fn perplexity_parse_sse(sse_text: &str) -> TransportResult<ChatOutcome> {
    let mut outcome = ChatOutcome::new();
    let mut full_answer = String::new();
    let mut seen_len = 0usize;
    let mut seen_thinking: std::collections::HashSet<String> = Default::default();
    let mut data_lines: Vec<String> = Vec::new();
    let mut events: Vec<Value> = Vec::new();
    let flush = |data_lines: &mut Vec<String>, events: &mut Vec<Value>| -> bool {
        if data_lines.is_empty() {
            return false;
        }
        let payload = data_lines.join("\n");
        data_lines.clear();
        let trimmed = payload.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return true;
        }
        if let Ok(parsed) = openproxy_core::json_depth::parse_guarded_json_str(trimmed) {
            events.push(parsed);
        }
        false
    };
    let mut done = false;
    for raw_line in sse_text.lines() {
        if done {
            break;
        }
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            done = flush(&mut data_lines, &mut events);
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start().to_string());
        } else if line == "event: end_of_stream" {
            break;
        }
    }
    if !done {
        flush(&mut data_lines, &mut events);
    }

    for event in &events {
        if event.get("error_code").is_some() || event.get("error_message").is_some() {
            let message = event
                .get("error_message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "Perplexity error: {}",
                        event
                            .get("error_code")
                            .map(|v| v.to_string())
                            .unwrap_or_default()
                    )
                });
            return Err(upstream(message));
        }
        if let Some(uuid) = event.get("backend_uuid").and_then(Value::as_str) {
            outcome.session_id = Some(uuid.to_string());
        }
        let blocks = event
            .get("blocks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for block in &blocks {
            let usage = block
                .get("intended_usage")
                .and_then(Value::as_str)
                .unwrap_or("");
            if usage == "pro_search_steps"
                && let Some(steps) = block.pointer("/plan_block/steps").and_then(Value::as_array)
            {
                for step in steps {
                    match step.get("step_type").and_then(Value::as_str) {
                        Some("SEARCH_WEB") => {
                            if let Some(queries) = step
                                .pointer("/search_web_content/queries")
                                .and_then(Value::as_array)
                            {
                                for q in queries {
                                    if let Some(query) = q.get("query").and_then(Value::as_str)
                                        && !query.is_empty()
                                        && seen_thinking.insert(query.to_string())
                                    {
                                        outcome
                                            .reasoning_deltas
                                            .push(format!("Searching: {query}"));
                                    }
                                }
                            }
                        }
                        Some("READ_RESULTS") => {
                            if let Some(urls) = step
                                .pointer("/read_results_content/urls")
                                .and_then(Value::as_array)
                            {
                                for u in urls.iter().take(3) {
                                    if let Some(url) = u.as_str()
                                        && !url.is_empty()
                                        && seen_thinking.insert(url.to_string())
                                    {
                                        outcome.reasoning_deltas.push(format!("Reading: {url}"));
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            if usage == "plan"
                && let Some(goals) = block.pointer("/plan_block/goals").and_then(Value::as_array)
            {
                for goal in goals {
                    if let Some(desc) = goal.get("description").and_then(Value::as_str)
                        && !desc.is_empty()
                        && seen_thinking.insert(desc.to_string())
                    {
                        outcome.reasoning_deltas.push(desc.to_string());
                    }
                }
            }
            if !usage.contains("markdown") {
                continue;
            }
            let Some(mb) = block.get("markdown_block") else {
                continue;
            };
            let chunks: Vec<&str> = mb
                .get("chunks")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if chunks.is_empty() {
                continue;
            }
            if mb.get("progress").and_then(Value::as_str) == Some("DONE") {
                full_answer = chunks.join("");
            } else {
                let cumulative = format!("{full_answer}{}", chunks.join(""));
                if cumulative.len() > seen_len {
                    outcome.deltas.push(cumulative[seen_len..].to_string());
                    seen_len = cumulative.len();
                    full_answer = cumulative;
                }
            }
        }
        if blocks.is_empty()
            && let Some(text) = event.get("text").and_then(Value::as_str)
        {
            let t = text.trim();
            if t.len() > seen_len {
                outcome.deltas.push(t[seen_len..].to_string());
                seen_len = t.len();
                full_answer = t.to_string();
            }
        }
        if event.get("final").and_then(Value::as_bool) == Some(true)
            || event.get("status").and_then(Value::as_str) == Some("COMPLETED")
        {
            break;
        }
    }
    outcome.content = perplexity_clean_response(&full_answer, true);
    outcome.deltas = outcome
        .deltas
        .iter()
        .map(|d| perplexity_clean_response(d, false))
        .filter(|d| !d.is_empty())
        .collect();
    outcome.reasoning = outcome.reasoning_deltas.join("\n");
    Ok(outcome)
}

/// Full Perplexity turn. Credential: bearer `access_token` wins,
/// else `session_token` becomes the `__Secure-next-auth.session-token`
/// cookie (oracle order). Session continuation cache stays
/// server-side; pass `follow_up_uuid` when known.
#[allow(clippy::too_many_arguments)]
pub async fn perplexity_chat(
    access_token: Option<&str>,
    session_token: Option<&str>,
    model: &str,
    messages: &Value,
    tools: Option<&Value>,
    thinking: bool,
    follow_up_uuid: Option<&str>,
    base_url_override: Option<&str>,
) -> TransportResult<ChatOutcome> {
    let parsed = crate::executors_perplexity_web::parse_open_ai_messages(messages.clone())
        .map_err(|e| TransportError::new(400, e))?;
    let follow_up = follow_up_uuid
        .map(|u| Value::String(u.to_string()))
        .unwrap_or(Value::Null);
    let query = crate::executors_perplexity_web::build_query(
        parsed,
        follow_up.clone(),
        tools.cloned().unwrap_or(Value::Null),
    )
    .map_err(|e| TransportError::new(400, e))?;
    let query_str = query.as_str().unwrap_or_default().to_string();
    if query_str.trim().is_empty() {
        return Err(TransportError::new(400, "Empty query after processing"));
    }
    let (mode, pref) = perplexity_model_pref(model, thinking);
    let body = crate::executors_perplexity_web::build_pplx_request_body(
        Value::String(query_str),
        Value::String(mode.to_string()),
        Value::String(pref),
        follow_up,
    )
    .map_err(upstream)?;
    let url = base_url_override.unwrap_or(PERPLEXITY_SSE_ENDPOINT);
    let http = client(300)?;
    let mut req = http
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "text/event-stream")
        .header("Origin", "https://www.perplexity.ai")
        .header("Referer", "https://www.perplexity.ai/")
        .header("User-Agent", PPLX_UA)
        .header("X-App-ApiClient", "default")
        .header("X-App-ApiVersion", "2.18")
        .json(&body);
    if let Some(token) = access_token.filter(|t| !t.is_empty()) {
        req = req.header("Authorization", format!("Bearer {token}"));
    } else if let Some(token) = session_token.filter(|t| !t.is_empty()) {
        req = req.header(
            "Cookie",
            format!("__Secure-next-auth.session-token={token}"),
        );
    }
    let res = req
        .send()
        .await
        .map_err(|e| upstream(format!("Perplexity connection failed: {e}")))?;
    let status = res.status().as_u16();
    let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    if status != 200 {
        let message = match status {
            401 | 403 => "Perplexity auth failed — session cookie may be expired. Re-paste your __Secure-next-auth.session-token.".to_string(),
            429 => "Perplexity rate limited. Wait a moment and retry.".to_string(),
            _ => format!("Perplexity returned HTTP {status}"),
        };
        return Err(TransportError::new(status, message));
    }
    perplexity_parse_sse(&text)
}

// ---------------------------------------------------------------------------
// grok-web (executors/grok-web.js + grok_tls_client)
// ---------------------------------------------------------------------------

pub const GROK_CHAT_API: &str = "https://grok.com/rest/app-chat/conversations/new";

/// Oracle `buildGrokCookieHeader` (utils/webCookieAuth.js): a pasted
/// full Cookie header passes through (sso/sso-rw/cf_clearance kept);
/// a bare token becomes `sso=<token>`.
pub fn grok_cookie_header(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    if raw.contains('=') {
        // Keep the pairs grok needs, in pasted order.
        let keep = ["sso", "sso-rw", "cf_clearance", "__cf_bm"];
        let pairs: Vec<String> = raw
            .split(';')
            .map(str::trim)
            .filter(|part| {
                part.split_once('=')
                    .is_some_and(|(name, _)| keep.contains(&name.trim()))
            })
            .map(str::to_string)
            .collect();
        if pairs.is_empty() {
            raw.to_string()
        } else {
            pairs.join("; ")
        }
    } else {
        format!("sso={raw}")
    }
}

/// Oracle MODEL_MAP: (grokModel, modelMode, isThinking).
pub fn grok_model_info(model: &str) -> (&'static str, &'static str, bool) {
    match model {
        "grok-3-mini" | "grok-4-mini" | "grok-4.1-mini" => (
            "grok-4-1-thinking-1129",
            "MODEL_MODE_GROK_4_1_MINI_THINKING",
            true,
        ),
        "grok-3-thinking" | "grok-4-thinking" | "grok-4.1-thinking" => (
            "grok-4-1-thinking-1129",
            "MODEL_MODE_GROK_4_1_THINKING",
            true,
        ),
        "grok-4-heavy" | "grok-4.1-expert" => ("grok-4-1-thinking-1129", "MODEL_MODE_EXPERT", true),
        "grok-4.2" | "grok-4.20" | "grok-4.20-beta" => {
            ("grok-4-1-thinking-1129", "MODEL_MODE_GROK_420", false)
        }
        _ => ("grok-4-1-thinking-1129", "MODEL_MODE_FAST", false),
    }
}

/// Oracle chat payload.
pub fn grok_chat_payload(model: &str, message: &str) -> Value {
    let (grok_model, mode, _) = grok_model_info(model);
    json!({
        "temporary": true, "modelName": grok_model, "modelMode": mode,
        "message": message,
        "fileAttachments": [], "imageAttachments": [],
        "disableSearch": false, "enableImageGeneration": false,
        "returnImageBytes": false, "returnRawGrokInXaiRequest": false,
        "enableImageStreaming": false, "imageGenerationCount": 0,
        "forceConcise": false, "toolOverrides": {}, "enableSideBySide": true,
        "sendFinalMetadata": true, "isReasoning": false,
        "disableTextFollowUps": false, "disableMemory": true,
        "forceSideBySide": false, "isAsyncChat": false,
        "disableSelfHarmShortCircuit": false,
        "deviceEnvInfo": {
            "darkModeEnabled": false, "devicePixelRatio": 2,
            "screenWidth": 2056, "screenHeight": 1329,
            "viewportWidth": 2056, "viewportHeight": 1083
        }
    })
}

fn grok_statsig_id() -> String {
    let bytes = crate::entropy::random_bytes(6);
    let suffix: String = bytes
        .iter()
        .map(|b| {
            let alphabet = b"abcdefghijklmnopqrstuvwxyz0123456789";
            alphabet[(*b % 36) as usize] as char
        })
        .collect();
    let msg = if bytes[0].is_multiple_of(2) {
        format!(
            "x1:TypeError: Cannot read properties of null (reading 'children[\"{}\"]')",
            &suffix[..5]
        )
    } else {
        format!("x1:TypeError: Cannot read properties of undefined (reading '{suffix}')",)
    };
    b64(msg.as_bytes())
}

fn grok_headers(cookie: &str, accept: &str) -> Vec<(String, String)> {
    let trace: String = crate::entropy::random_bytes(16)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let span: String = crate::entropy::random_bytes(8)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    vec![
        ("Accept".into(), accept.into()),
        ("Accept-Language".into(), "en-US,en;q=0.9".into()),
        ("Baggage".into(), "sentry-environment=production,sentry-release=d6add6fb0460641fd482d767a335ef72b9b6abb8,sentry-public_key=b311e0f2690c81f25e2c4cf6d4f7ce1c".into()),
        ("Cache-Control".into(), "no-cache".into()),
        ("Content-Type".into(), "application/json".into()),
        ("Origin".into(), "https://grok.com".into()),
        ("Pragma".into(), "no-cache".into()),
        ("Referer".into(), "https://grok.com/".into()),
        ("Sec-Ch-Ua".into(), "\"Chromium\";v=\"146\", \"Not(A:Brand\";v=\"24\"".into()),
        ("Sec-Ch-Ua-Mobile".into(), "?0".into()),
        ("Sec-Ch-Ua-Platform".into(), "\"macOS\"".into()),
        ("Sec-Fetch-Dest".into(), "empty".into()),
        ("Sec-Fetch-Mode".into(), "cors".into()),
        ("Sec-Fetch-Site".into(), "same-origin".into()),
        (
            "User-Agent".into(),
            crate::grok_tls_client::GROK_TLS_USER_AGENT.into(),
        ),
        ("x-statsig-id".into(), grok_statsig_id()),
        ("Browser-Id".into(), crate::entropy::random_uuid()),
        ("x-xai-request-id".into(), crate::entropy::random_uuid()),
        ("traceparent".into(), format!("00-{trace}-{span}-00")),
        ("Cookie".into(), cookie.into()),
    ]
}

/// POST to grok: BoringSSL impersonation in production, plain
/// reqwest for a loopback override.
async fn grok_post(
    url: &str,
    cookie: &str,
    payload: &Value,
    timeout_secs: u64,
    base_override: bool,
) -> TransportResult<(u16, String)> {
    let headers = grok_headers(cookie, "*/*");
    let body = payload.to_string().into_bytes();
    if base_override {
        let http = client(timeout_secs)?;
        let mut req = http.post(url).body(body);
        for (name, value) in headers {
            req = req.header(name, value);
        }
        let res = req.send().await.map_err(|e| upstream(e.to_string()))?;
        let status = res.status().as_u16();
        let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| upstream(e.to_string()))?;
        return Ok((status, text));
    }
    let res = crate::grok_tls_client::grok_tls_fetch(
        url,
        "POST",
        &headers,
        Some(body),
        Duration::from_secs(timeout_secs),
    )
    .await
    .map_err(|e| TransportError::new(503, e.0))?;
    Ok((res.status, String::from_utf8_lossy(&res.body).into_owned()))
}

async fn grok_get_bytes(url: &str, cookie: &str, base_override: bool) -> TransportResult<Vec<u8>> {
    let headers = vec![
        (
            "User-Agent".to_string(),
            crate::grok_tls_client::GROK_TLS_USER_AGENT.to_string(),
        ),
        ("Referer".to_string(), "https://grok.com/".to_string()),
        ("Cookie".to_string(), cookie.to_string()),
    ];
    if base_override {
        let http = client(120)?;
        let mut req = http.get(url);
        for (name, value) in headers {
            req = req.header(name, value);
        }
        let res = req.send().await.map_err(|e| upstream(e.to_string()))?;
        if !res.status().is_success() {
            return Err(upstream(format!(
                "download failed: HTTP {}",
                res.status().as_u16()
            )));
        }
        return read_body_capped(res, MAX_UPSTREAM_MEDIA_BYTES)
            .await
            .map_err(|e| upstream(e.to_string()));
    }
    // The video download URL is upstream-supplied (absolute URL in
    // the streamed response) and its body is returned to the
    // caller base64-encoded: fetching it with the impersonating
    // client followed redirects anywhere and sent the grok.com
    // session cookie to whatever host it named — an SSRF read
    // (e.g. cloud metadata) plus credential leak if the upstream
    // response is hostile. Same treatment as the chatgpt-web
    // image download: https-only, resolve-validate-pin per
    // redirect hop, cookie only to grok.com hosts (the pinned
    // loop also drops it on a cross-host redirect).
    let parsed = url::Url::parse(url).map_err(|e| upstream(format!("download URL: {e}")))?;
    if parsed.scheme() != "https" {
        return Err(upstream("download URL must use HTTPS"));
    }
    let host = parsed.host_str().unwrap_or_default().to_lowercase();
    let grok_host = host == "grok.com" || host.ends_with(".grok.com");
    let mut header_refs: Vec<(&str, &str)> = vec![
        ("User-Agent", crate::grok_tls_client::GROK_TLS_USER_AGENT),
        ("Referer", "https://grok.com/"),
    ];
    if grok_host {
        header_refs.push(("Cookie", cookie));
    }
    let res = openproxy_core::ssrf_guard::send_pinned_public(
        "GET",
        url,
        &header_refs,
        None,
        Duration::from_secs(120),
    )
    .await
    .map_err(upstream)?;
    if res.status().as_u16() != 200 {
        return Err(upstream(format!(
            "download failed: HTTP {}",
            res.status().as_u16()
        )));
    }
    read_body_capped(res, MAX_UPSTREAM_MEDIA_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))
}

fn grok_status_error(status: u16, text: &str) -> TransportError {
    if crate::grok_tls_client::is_cloudflare_challenge_str(text) {
        return TransportError::new(
            status,
            "Grok returned a Cloudflare challenge — cf_clearance in the pasted Cookie header no longer matches this machine. Re-copy the full Cookie header from a logged-in grok.com browser on this machine.",
        );
    }
    let message = match status {
        401 | 403 => {
            "Grok auth failed — SSO cookie may be expired. Re-paste your sso cookie value from grok.com."
                .to_string()
        }
        429 => "Grok rate limited. Wait a moment and retry, or rotate cookies.".to_string(),
        _ => format!("Grok returned HTTP {status}"),
    };
    TransportError::new(status, message)
}

/// Parse grok NDJSON (`result.response.token` deltas,
/// `modelResponse.message` final, thinking-model first message).
pub fn grok_parse_ndjson(text: &str, is_thinking: bool) -> TransportResult<ChatOutcome> {
    let mut outcome = ChatOutcome::new();
    let mut think_opened = false;
    let mut full_message: Option<String> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(event) = openproxy_core::json_depth::parse_guarded_json_str(line) else {
            continue;
        };
        if let Some(error) = event.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "Grok error: {}",
                        error.get("code").map(|v| v.to_string()).unwrap_or_default()
                    )
                });
            return Err(upstream(message));
        }
        let Some(resp) = event.pointer("/result/response") else {
            continue;
        };
        if let Some(hash) = resp.pointer("/llmInfo/modelHash").and_then(Value::as_str)
            && outcome.fingerprint.is_none()
        {
            outcome.fingerprint = Some(hash.to_string());
        }
        if let Some(id) = resp.get("responseId").and_then(Value::as_str) {
            outcome.session_id = Some(id.to_string());
        }
        if resp.get("toolUsageCard").is_some() {
            outcome.tool_calls.push(json!({
                "toolCard": resp.get("toolUsageCard").cloned().unwrap_or(Value::Null),
                "toolCardId": resp.get("toolUsageCardId").cloned().unwrap_or(Value::Null),
            }));
            continue;
        }
        if let Some(mr) = resp.get("modelResponse") {
            if let Some(message) = mr.get("message").and_then(Value::as_str) {
                if think_opened && is_thinking {
                    outcome.reasoning_deltas.push(message.to_string());
                    think_opened = false;
                }
                full_message = Some(message.to_string());
            }
            if let Some(hash) = mr
                .pointer("/metadata/llm_info/modelHash")
                .and_then(Value::as_str)
            {
                outcome.fingerprint = Some(hash.to_string());
            }
            continue;
        }
        if let Some(token) = resp.get("token")
            && let Some(delta) = token.as_str()
        {
            if delta.contains("<think>") {
                think_opened = true;
            }
            outcome.deltas.push(delta.to_string());
            outcome.content.push_str(delta);
        }
    }
    if outcome.content.is_empty()
        && let Some(message) = full_message
    {
        outcome.content = message;
    }
    outcome.reasoning = outcome.reasoning_deltas.join("\n");
    Ok(outcome)
}

/// Full grok-web chat turn. Tool-manifest bridging stays with
/// `grok_web_tools` at the server layer; native tool cards surface
/// in `outcome.tool_calls`.
pub async fn grok_web_chat(
    cookie_raw: &str,
    model: &str,
    messages: &Value,
    base_url_override: Option<&str>,
) -> TransportResult<ChatOutcome> {
    let items = messages.as_array().cloned().unwrap_or_default();
    if items.is_empty() {
        return Err(TransportError::new(400, "Missing or empty messages array"));
    }
    let chat_messages: Vec<crate::executors_grok_web::ChatMessage> = items
        .iter()
        .map(|m| crate::executors_grok_web::ChatMessage {
            role: m.get("role").and_then(Value::as_str).map(str::to_string),
            content: match m.get("content") {
                Some(Value::String(s)) => {
                    Some(crate::executors_grok_web::MessageContent::Text(s.clone()))
                }
                Some(Value::Array(parts)) => {
                    Some(crate::executors_grok_web::MessageContent::Parts(
                        parts
                            .iter()
                            .map(|p| crate::executors_grok_web::MessagePart {
                                part_type: p
                                    .get("type")
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                                text: p.get("text").and_then(Value::as_str).map(str::to_string),
                            })
                            .collect(),
                    ))
                }
                _ => None,
            },
        })
        .collect();
    let message = crate::executors_grok_web::parse_open_ai_messages(&chat_messages);
    if message.trim().is_empty() {
        return Err(TransportError::new(400, "Empty query after processing"));
    }
    let cookie = grok_cookie_header(cookie_raw);
    let url = base_url_override.unwrap_or(GROK_CHAT_API);
    let (_, _, is_thinking) = grok_model_info(model);
    let (status, text) = grok_post(
        url,
        &cookie,
        &grok_chat_payload(model, &message),
        120,
        base_url_override.is_some(),
    )
    .await?;
    if status != 200 {
        return Err(grok_status_error(status, &text));
    }
    grok_parse_ndjson(&text, is_thinking)
}

/// grok-web image/video generation.
/// Video is never looped (quota ~1/day).
#[allow(clippy::too_many_arguments)]
pub async fn grok_web_media(
    cookie_raw: &str,
    kind: &str,
    prompt: &str,
    size: Option<&str>,
    duration: Option<f64>,
    n: u32,
    base_url_override: Option<&str>,
    asset_base_override: Option<&str>,
) -> TransportResult<Vec<MediaArtifact>> {
    if kind != "image" && kind != "video" {
        return Err(TransportError::new(
            400,
            "Grok Web supports image and video generation only",
        ));
    }
    if prompt.trim().is_empty() {
        return Err(TransportError::new(
            400,
            "prompt is required for media generation",
        ));
    }
    let cookie = grok_cookie_header(cookie_raw);
    if cookie.is_empty() {
        return Err(TransportError::new(
            401,
            "Grok Web requires the grok.com Cookie header (sso) pasted into the connection",
        ));
    }
    let url = base_url_override.unwrap_or(GROK_CHAT_API);
    let asset_base = asset_base_override
        .unwrap_or("https://assets.grok.com")
        .trim_end_matches('/');
    let iterations = if kind == "video" { 1 } else { n.max(1) };
    let mut results = Vec::new();
    for _ in 0..iterations {
        let payload = if kind == "video" {
            crate::executors_grok_web::build_grok_video_payload(
                &crate::executors_grok_web::GrokVideoInput {
                    prompt: Some(Value::String(prompt.to_string())),
                    size: size.map(|s| Value::String(s.to_string())),
                    duration: duration.map(|d| json!(d)),
                },
            )
            .to_value()
        } else {
            let mut payload = grok_chat_payload(
                "grok-4.1-fast",
                &match size {
                    Some(s) => format!("Generate an image ({s}): {prompt}"),
                    None => format!("Generate an image: {prompt}"),
                },
            );
            payload["enableImageGeneration"] = json!(true);
            payload["enableImageStreaming"] = json!(true);
            payload["imageGenerationCount"] = json!(1);
            payload
        };
        let timeout = if kind == "video" { 300 } else { 170 };
        let (status, text) =
            grok_post(url, &cookie, &payload, timeout, base_url_override.is_some()).await?;
        if status != 200 || crate::grok_tls_client::is_cloudflare_challenge_str(&text) {
            return Err(grok_status_error(status, &text));
        }
        if kind == "video" {
            let Some(video_url) = crate::executors_grok_web::find_grok_video_url(&text) else {
                return Err(upstream(
                    "grok returned no video asset — quota may be exhausted (1 video/day) or the prompt was moderated",
                ));
            };
            let download_url = if video_url.starts_with("http") {
                video_url
            } else {
                format!("{asset_base}/{}", video_url.trim_start_matches('/'))
            };
            let buf = grok_get_bytes(&download_url, &cookie, base_url_override.is_some()).await?;
            results.push(MediaArtifact::Base64 {
                b64: b64(&buf),
                mime: "video/mp4".to_string(),
            });
            break;
        }
        // Image: last completed image_chunk card wins.
        let mut final_chunk: Option<Value> = None;
        for line in text.lines() {
            let line = line.trim();
            if !line.starts_with('{') {
                continue;
            }
            let Ok(outer) = openproxy_core::json_depth::parse_guarded_json_str(line) else {
                continue;
            };
            let Some(card) = outer
                .pointer("/result/response/cardAttachment/jsonData")
                .and_then(Value::as_str)
            else {
                continue;
            };
            let Ok(inner) = openproxy_core::json_depth::parse_guarded_json_str(card) else {
                continue;
            };
            if let Some(chunk) = inner.get("image_chunk") {
                let progress = chunk.get("progress").and_then(Value::as_f64).unwrap_or(0.0);
                if progress >= 100.0 && chunk.get("imageUrl").and_then(Value::as_str).is_some() {
                    final_chunk = Some(chunk.clone());
                }
            }
        }
        let Some(chunk) = final_chunk else {
            return Err(upstream(
                "grok returned no completed image chunk — prompt may have been moderated or image generation is unavailable for this account",
            ));
        };
        let image_url = chunk
            .get("imageUrl")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mime = chunk
            .get("mimeType")
            .and_then(Value::as_str)
            .unwrap_or("image/jpeg")
            .to_string();
        let buf = grok_get_bytes(
            &format!("{asset_base}/{}", image_url.trim_start_matches('/')),
            &cookie,
            base_url_override.is_some(),
        )
        .await?;
        results.push(MediaArtifact::Base64 {
            b64: b64(&buf),
            mime,
        });
    }
    Ok(results)
}

// ---------------------------------------------------------------------------
// uc-web (executors/uc-web.js — Clerk mint + image/video)
// ---------------------------------------------------------------------------

pub const UC_ORIGIN: &str = "https://uncensored.com";
pub const UC_CLERK_FAPI: &str = "https://clerk.uncensored.com";
const UC_CLERK_JS_VERSION: &str = "5.127.1";

/// Parse a Cookie header into ordered pairs.
pub fn parse_cookie_jar(header: &str) -> Vec<(String, String)> {
    header
        .split(';')
        .filter_map(|part| {
            let (name, value) = part.split_once('=')?;
            let name = name.trim();
            if name.is_empty() {
                None
            } else {
                Some((name.to_string(), value.trim().to_string()))
            }
        })
        .collect()
}

pub fn build_cookie_header(jar: &[(String, String)]) -> String {
    jar.iter()
        .map(|(n, v)| format!("{n}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Decode JWT claims (no verification — oracle `decodeJwt`).
pub fn decode_jwt_claims(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    let mut b64url = payload.replace('-', "+").replace('_', "/");
    while b64url.len() % 4 != 0 {
        b64url.push('=');
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64url.as_bytes())
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn read_set_cookie(res: &reqwest::Response, name: &str) -> String {
    for header in res.headers().get_all(reqwest::header::SET_COOKIE) {
        if let Ok(raw) = header.to_str()
            && let Some(pair) = raw.split(';').next()
            && let Some((n, v)) = pair.trim().split_once('=')
            && n.trim() == name
        {
            return v.trim().to_string();
        }
    }
    String::new()
}

/// Minted Clerk session + rotated `__client` for persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UcSession {
    pub jwt: String,
    pub uid: String,
    /// Full replacement Cookie header when Clerk rotated `__client`.
    pub rotated_cookie_header: Option<String>,
}

/// `__client` cookie → session id (legacy
/// `sid` claim or GET /v1/client) → POST tokens → `__session` JWT.
pub async fn uc_mint_session(
    cookie_header: &str,
    clerk_base_override: Option<&str>,
) -> TransportResult<UcSession> {
    let jar = parse_cookie_jar(cookie_header);
    let client_cookie = jar
        .iter()
        .find(|(n, _)| n == "__client")
        .map(|(_, v)| v.clone())
        .ok_or_else(|| {
            TransportError::new(
                401,
                "UC credential missing the __client cookie — paste the full uncensored.com Cookie header from a logged-in session",
            )
        })?;
    let clerk = clerk_base_override
        .unwrap_or(UC_CLERK_FAPI)
        .trim_end_matches('/');
    let http = client(60)?;
    let mut rotated = String::new();
    let sid = match decode_jwt_claims(&client_cookie)
        .and_then(|claims| {
            claims
                .get("sid")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .filter(|s| !s.is_empty())
    {
        Some(sid) => sid,
        None => {
            let res = http
                .get(format!(
                    "{clerk}/v1/client?_clerk_js_version={UC_CLERK_JS_VERSION}"
                ))
                .header("Cookie", cookie_header)
                .header("Origin", UC_ORIGIN)
                .header("Referer", format!("{UC_ORIGIN}/"))
                .header("Accept", "application/json")
                .send()
                .await
                .map_err(|e| upstream(e.to_string()))?;
            if !res.status().is_success() {
                return Err(TransportError::new(
                    401,
                    "UC Clerk session not found — the __client cookie has no active session. Log in again via Login via Browser",
                ));
            }
            rotated = read_set_cookie(&res, "__client");
            let body: Value = read_json_capped(res, MAX_UPSTREAM_BODY_BYTES)
                .await
                .unwrap_or(Value::Null);
            let payload = body
                .get("response")
                .or_else(|| body.get("client"))
                .unwrap_or(&body);
            let sessions = payload
                .get("sessions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            sessions
                .iter()
                .find(|s| s.get("status").and_then(Value::as_str) == Some("active"))
                .or_else(|| sessions.first())
                .and_then(|s| s.get("id"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        }
    };
    if sid.is_empty() {
        return Err(TransportError::new(
            401,
            "UC Clerk session not found — the __client cookie has no active session. Log in again via Login via Browser",
        ));
    }
    let res = http
        .post(format!(
            "{clerk}/v1/client/sessions/{}/tokens?_clerk_js_version={UC_CLERK_JS_VERSION}",
            url::form_urlencoded::byte_serialize(sid.as_bytes()).collect::<String>()
        ))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Origin", UC_ORIGIN)
        .header("Referer", format!("{UC_ORIGIN}/"))
        .header("Cookie", cookie_header)
        .body("")
        .send()
        .await
        .map_err(|e| upstream(e.to_string()))?;
    let status = res.status().as_u16();
    let rotated2 = read_set_cookie(&res, "__client");
    if !rotated2.is_empty() {
        rotated = rotated2;
    }
    let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    if status != 200 {
        return Err(TransportError::new(
            status,
            format!(
                "UC Clerk token mint failed (HTTP {status}) {}",
                &text[..text.len().min(200)]
            ),
        ));
    }
    let body: Value =
        openproxy_core::json_depth::parse_guarded_json_str(&text).unwrap_or(Value::Null);
    let jwt = body
        .get("jwt")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| upstream("UC Clerk token mint returned no jwt"))?
        .to_string();
    let uid = decode_jwt_claims(&jwt)
        .and_then(|claims| {
            claims
                .get("uid")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    let rotated_cookie_header = if rotated.is_empty() || rotated == client_cookie {
        None
    } else {
        let mut next = jar.clone();
        for pair in next.iter_mut() {
            if pair.0 == "__client" {
                pair.1 = rotated.clone();
            }
        }
        Some(build_cookie_header(&next))
    };
    Ok(UcSession {
        jwt,
        uid,
        rotated_cookie_header,
    })
}

const UC_ASPECT_SIZES: [(&str, &str, &str); 10] = [
    ("1:1", "1024", "1024"),
    ("16:9", "1024", "576"),
    ("9:16", "576", "1024"),
    ("4:3", "1024", "768"),
    ("3:4", "768", "1024"),
    ("3:2", "1152", "768"),
    ("2:3", "768", "1152"),
    ("4:5", "896", "1120"),
    ("5:4", "1120", "896"),
    ("21:9", "1344", "576"),
];

pub fn uc_aspect_for(size: Option<&str>, allowed: &[String]) -> (String, String, String) {
    let pick = |candidate: &str| -> Option<(String, String, String)> {
        let (_, w, h) = UC_ASPECT_SIZES.iter().find(|(a, _, _)| *a == candidate)?;
        if !allowed.is_empty() && !allowed.iter().any(|a| a == candidate) {
            return None;
        }
        Some((candidate.to_string(), w.to_string(), h.to_string()))
    };
    let raw = size.unwrap_or_default().trim();
    if let Some(found) = pick(raw) {
        return found;
    }
    if raw.contains('x') {
        let mut parts = raw.splitn(2, 'x');
        if let (Some(w), Some(h)) = (
            parts.next().and_then(|v| v.parse::<f64>().ok()),
            parts.next().and_then(|v| v.parse::<f64>().ok()),
        ) && w > 0.0
            && h > 0.0
        {
            let mut best: Option<&str> = None;
            let mut best_delta = f64::INFINITY;
            for (aspect, aw, ah) in UC_ASPECT_SIZES {
                if !allowed.is_empty() && !allowed.iter().any(|a| a == aspect) {
                    continue;
                }
                let delta = ((aw.parse::<f64>().unwrap_or(1.0) / ah.parse::<f64>().unwrap_or(1.0))
                    - (w / h))
                    .abs();
                if delta < best_delta {
                    best_delta = delta;
                    best = Some(aspect);
                }
            }
            if let Some(aspect) = best
                && let Some(found) = pick(aspect)
            {
                return found;
            }
        }
    }
    let fallback = allowed.first().map(String::as_str).unwrap_or("1:1");
    pick(fallback).unwrap_or_else(|| ("1:1".into(), "1024".into(), "1024".into()))
}

#[derive(Debug, Clone)]
pub struct UcOptions {
    pub clerk_base: Option<String>,
    /// Internal API base (`https://internal.chatuncensored.ai`).
    pub api_base: Option<String>,
    pub signed_url_base: Option<String>,
    pub poll_interval: Duration,
    pub poll_timeout: Duration,
}

impl Default for UcOptions {
    fn default() -> Self {
        Self {
            clerk_base: None,
            api_base: None,
            signed_url_base: None,
            poll_interval: Duration::from_secs(5),
            poll_timeout: Duration::from_secs(300),
        }
    }
}

async fn uc_poll_and_download(
    http: &reqwest::Client,
    result_url: &str,
    options: &UcOptions,
    timeout: Duration,
) -> TransportResult<MediaArtifact> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        tokio::time::sleep(options.poll_interval).await;
        let status = http
            .head(result_url)
            .header("Referer", format!("{UC_ORIGIN}/"))
            .send()
            .await
            .map(|r| r.status().as_u16())
            .unwrap_or(0);
        if status == 200 {
            break;
        }
        if std::time::Instant::now() >= deadline {
            return Err(TransportError::new(
                504,
                "UC result did not become available in time",
            ));
        }
    }
    let res = http
        .get(result_url)
        .header("Referer", format!("{UC_ORIGIN}/"))
        .send()
        .await
        .map_err(|e| upstream(e.to_string()))?;
    if !res.status().is_success() {
        return Err(upstream(format!(
            "UC result download failed (HTTP {})",
            res.status().as_u16()
        )));
    }
    let mime = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .split(';')
        .next()
        .unwrap_or("application/octet-stream")
        .to_string();
    let bytes = read_body_capped(res, MAX_UPSTREAM_MEDIA_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    Ok(MediaArtifact::Base64 {
        b64: b64(&bytes),
        mime,
    })
}

/// uc-web image/video generation. Returns artifacts plus the
/// rotated Cookie header to persist (oracle mutates
/// `credentials.apiKey`).
#[allow(clippy::too_many_arguments)]
pub async fn uc_web_media(
    cookie_header: &str,
    kind: &str,
    prompt: &str,
    model: Option<&str>,
    size: Option<&str>,
    duration: Option<f64>,
    resolution: Option<&str>,
    input_image: Option<&str>,
    options: &UcOptions,
) -> TransportResult<(Vec<MediaArtifact>, Option<String>)> {
    if kind != "image" && kind != "video" {
        return Err(TransportError::new(
            400,
            "uc-web supports image and video generation only",
        ));
    }
    if prompt.trim().is_empty() {
        return Err(TransportError::new(400, "prompt is required"));
    }
    let session = uc_mint_session(cookie_header, options.clerk_base.as_deref()).await?;
    let api = options
        .api_base
        .as_deref()
        .unwrap_or("https://internal.chatuncensored.ai")
        .trim_end_matches('/');
    let http = client(300)?;
    let auth = |req: reqwest::RequestBuilder| {
        req.header("Authorization", format!("Bearer {}", session.jwt))
            .header("Origin", UC_ORIGIN)
            .header("Referer", format!("{UC_ORIGIN}/"))
            .header("Content-Type", "application/json")
    };

    if kind == "image" {
        let image_model = model.unwrap_or("seedream-v4.5");
        let spec = crate::executors_uc_web::list_uc_image_models()
            .into_iter()
            .find(|m| m.id == image_model)
            .ok_or_else(|| {
                TransportError::new(
                    400,
                    format!(
                        "Unknown UC image model \"{image_model}\" — see the provider's model list"
                    ),
                )
            })?;
        let (aspect, width, height) = uc_aspect_for(size, &spec.aspects);
        let mut body = json!({
            "prompt": prompt,
            "mode": "dev",
            "model_version": spec.upstream.clone().unwrap_or_else(|| image_model.to_string()),
            "m_n_user": true,
            "moderationMode": "SUPER_LIGHT",
            "country": "US",
            "vdiscount": false,
            "aspect_ratio": aspect,
            "imageWidth": width,
            "imageHeight": height,
        });
        if let Some(resolutions) = &spec.resolutions
            && !resolutions.is_empty()
        {
            let want = resolution.unwrap_or_default().to_lowercase();
            body["resolution"] = Value::String(if resolutions.contains(&want) {
                want
            } else {
                resolutions[0].clone()
            });
        }
        let res = auth(http.post(format!("{api}/v2/image-gen")))
            .json(&body)
            .send()
            .await
            .map_err(|e| upstream(e.to_string()))?;
        let status = res.status().as_u16();
        let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| upstream(e.to_string()))?;
        if status != 200 {
            return Err(TransportError::new(
                status,
                format!(
                    "UC image request failed (HTTP {status}) {}",
                    &text[..text.len().min(200)]
                ),
            ));
        }
        let body: Value =
            openproxy_core::json_depth::parse_guarded_json_str(&text).unwrap_or(Value::Null);
        let result_url = body
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| upstream("UC image response carried no result url"))?
            .to_string();
        let artifact =
            uc_poll_and_download(&http, &result_url, options, options.poll_timeout).await?;
        return Ok((vec![artifact], session.rotated_cookie_header));
    }

    let video_model = model.unwrap_or("default");
    let spec = crate::executors_uc_web::list_uc_video_models()
        .into_iter()
        .find(|m| m.id == video_model)
        .ok_or_else(|| {
            TransportError::new(
                400,
                format!("Unknown UC video model \"{video_model}\" — see the provider's model list"),
            )
        })?;
    if input_image.is_some() && spec.i2v == Some(false) {
        return Err(TransportError::new(
            400,
            format!("UC video model \"{video_model}\" does not accept an input image"),
        ));
    }
    if input_image.is_none() && spec.t2v == Some(false) {
        return Err(TransportError::new(
            400,
            format!("UC video model \"{video_model}\" requires an input image"),
        ));
    }
    let seconds = duration.filter(|d| *d > 0.0).unwrap_or_else(|| {
        spec.seconds
            .as_ref()
            .and_then(|s| s.first())
            .copied()
            .unwrap_or(5) as f64
    });
    let video_resolution = match &spec.resolutions {
        Some(resolutions) if !resolutions.is_empty() => {
            let want = resolution.unwrap_or_default();
            if resolutions.iter().any(|r| r == want) {
                want.to_string()
            } else {
                resolutions[0].clone()
            }
        }
        _ => "480p".to_string(),
    };
    let mut video_body = json!({
        "prompt": prompt,
        "media_blob_name": null,
        "num_frames": (seconds * 16.0).round() as i64 + 1,
        "frames_per_second": 16,
        "num_inference_steps": 30,
        "guide_scale": 5,
        "shift": 5,
        "aspect_ratio": if spec.aspects.as_ref().is_some_and(|a| a.iter().any(|x| x == "auto")) { "auto" } else { "9:16" },
        "pro_mode": video_model == "wan-3.0-uncensored-pro",
        "turbo": video_model == "turbo",
        "resolution": video_resolution,
        "sora_resolution": video_resolution,
        "end_frame_blob_name": null,
        "model": video_model,
        "seconds": seconds,
        "video_to_video_duration": seconds,
        "vdiscount": false,
    });
    if let Some(image_ref) = input_image {
        if session.uid.is_empty() {
            return Err(TransportError::new(
                401,
                "Could not derive the account uid — re-paste the full Cookie header",
            ));
        }
        let bytes = resolve_input_image_bytes(&http, image_ref).await?;
        let signed_base = options
            .signed_url_base
            .as_deref()
            .unwrap_or("https://internal-6.pubyar.com")
            .trim_end_matches('/');
        let res = auth(http.post(format!("{signed_base}/generate-signed-url")))
            .json(&json!({"content_type": "image/png", "user_identifier": session.uid}))
            .send()
            .await
            .map_err(|e| upstream(e.to_string()))?;
        let status = res.status().as_u16();
        let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| upstream(e.to_string()))?;
        if status != 200 {
            return Err(TransportError::new(
                status,
                format!(
                    "UC signed-url request failed (HTTP {status}) {}",
                    &text[..text.len().min(200)]
                ),
            ));
        }
        let signed: Value =
            openproxy_core::json_depth::parse_guarded_json_str(&text).unwrap_or(Value::Null);
        let (signed_url, blob_name) = (
            signed.get("signed_url").and_then(Value::as_str),
            signed.get("blob_name").and_then(Value::as_str),
        );
        let (Some(signed_url), Some(blob_name)) = (signed_url, blob_name) else {
            return Err(upstream(
                "UC signed-url response missing signed_url or blob_name",
            ));
        };
        let put = http
            .put(signed_url)
            .header("Content-Type", "image/png")
            .body(bytes)
            .send()
            .await
            .map_err(|e| upstream(e.to_string()))?;
        if !put.status().is_success() {
            return Err(TransportError::new(
                put.status().as_u16(),
                format!(
                    "UC input-image upload failed (HTTP {})",
                    put.status().as_u16()
                ),
            ));
        }
        video_body["media_blob_name"] = Value::String(blob_name.to_string());
    }
    let res = auth(http.post(format!("{api}/image_to_video")))
        .json(&video_body)
        .send()
        .await
        .map_err(|e| upstream(e.to_string()))?;
    let status = res.status().as_u16();
    let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    if status != 200 {
        return Err(TransportError::new(
            status,
            format!(
                "UC video request failed (HTTP {status}) {}",
                &text[..text.len().min(200)]
            ),
        ));
    }
    let body: Value =
        openproxy_core::json_depth::parse_guarded_json_str(&text).unwrap_or(Value::Null);
    let result_url = body
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| upstream("UC video response carried no result url"))?
        .to_string();
    let timeout = body
        .get("timeout_seconds")
        .and_then(Value::as_f64)
        .filter(|s| *s > 0.0)
        .map(Duration::from_secs_f64)
        .unwrap_or(options.poll_timeout);
    let artifact = uc_poll_and_download(&http, &result_url, options, timeout).await?;
    Ok((vec![artifact], session.rotated_cookie_header))
}

async fn resolve_input_image_bytes(
    _http: &reqwest::Client,
    image_ref: &str,
) -> TransportResult<Vec<u8>> {
    if let Some(rest) = image_ref.strip_prefix("data:")
        && let Some((_, data)) = rest.split_once(";base64,")
    {
        return base64::engine::general_purpose::STANDARD
            .decode(data.as_bytes())
            .map_err(|e| upstream(format!("input image base64: {e}")));
    }
    if image_ref.starts_with("http://") || image_ref.starts_with("https://") {
        // Caller-supplied URL: resolve-validate-pin per redirect
        // hop (no loopback/private/metadata via chat input), and
        // cap the download like the muse-web image path (20 MiB).
        let res = openproxy_core::ssrf_guard::send_pinned_public(
            "GET",
            image_ref,
            &[("Accept", "image/*")],
            None,
            Duration::from_secs(60),
        )
        .await
        .map_err(upstream)?;
        if !res.status().is_success() {
            return Err(upstream(format!(
                "input image download failed (HTTP {})",
                res.status().as_u16()
            )));
        }
        let bytes = read_body_capped(res, MAX_UPSTREAM_BODY_BYTES)
            .await
            .map_err(|e| upstream(e.to_string()))?;
        if bytes.len() > 20 * 1024 * 1024 {
            return Err(upstream("input image exceeds 20MB limit"));
        }
        return Ok(bytes.to_vec());
    }
    base64::engine::general_purpose::STANDARD
        .decode(image_ref.as_bytes())
        .map_err(|_| upstream("UC image-to-video could not decode the input image"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::precise_media::mock::{Mock, Route};

    fn jwt(claims: Value) -> String {
        let enc = |v: &Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string().as_bytes())
        };
        format!("{}.{}.sig", enc(&json!({"alg": "none"})), enc(&claims))
    }

    #[tokio::test]
    async fn uc_input_image_url_cannot_reach_private_targets() {
        // Regression: caller-supplied input-image URL was fetched
        // with a plain client (SSRF via chat input).
        let http = client(5).unwrap();
        for url in [
            "http://127.0.0.1:9/x.png",
            "http://169.254.169.254/latest/meta-data/",
            "https://[::ffff:127.0.0.1]/x.png",
        ] {
            assert!(
                resolve_input_image_bytes(&http, url).await.is_err(),
                "must refuse {url}"
            );
        }
    }

    #[tokio::test]
    async fn grok_download_url_cannot_reach_private_targets() {
        // Regression: the upstream-supplied video download URL was
        // fetched with the session cookie and redirect-following,
        // body returned to the caller — SSRF read + cookie leak.
        for url in [
            "http://169.254.169.254/latest/meta-data/",
            "https://[::ffff:7f00:1]/x.mp4",
            "https://100.64.0.1/x.mp4",
            "http://8.8.8.8/x.mp4",
        ] {
            assert!(
                grok_get_bytes(url, "sso=fixture", false).await.is_err(),
                "must refuse {url}"
            );
        }
    }

    #[tokio::test]
    async fn zed_loopback_token_and_completions() {
        let mock = Mock::start(vec![
            Route::new(
                "/client/users/me",
                br#"{"default_organization_id":"org1","organizations":[]}"#.to_vec(),
            ),
            Route::new("/client/llm_tokens", br#"{"token":"llm-tok"}"#.to_vec()),
            Route::new(
                "/completions",
                b"{\"event\":{\"type\":\"message_start\"}}\n{\"event\":{\"delta\":\"hi\"}}\n{\"status\":\"stream_ended\"}\n"
                    .to_vec(),
            )
            .content_type("application/x-ndjson"),
        ]);
        let creds = ZedCredentials {
            user_id: "u1".into(),
            access_token: "at".into(),
            ..Default::default()
        };
        let events = zed_completions(
            &creds,
            "claude-sonnet",
            "anthropic",
            json!({"messages": []}),
            None,
            None,
            Some(&mock.base),
        )
        .await
        .unwrap();
        assert_eq!(events.len(), 2);
        assert!(mock.saw("authorization: u1 at"));
        assert!(mock.saw("Bearer llm-tok"));
        assert!(mock.saw("\"provider\":\"anthropic\""));
    }

    #[test]
    fn zed_org_and_error_parse() {
        let user = json!({"organizations": [{"id": "a"}, {"id": "b", "is_personal": true}]});
        assert_eq!(zed_resolve_organization_id(None, Some(&user)), "b");
        let err = zed_parse_error(403, r#"{"code":"trial_blocked","message":"no"}"#);
        assert!(err.message.contains("trial access is blocked"));
    }

    #[tokio::test]
    async fn trae_loopback() {
        let sse = "event: plan_item\ndata: {\"id\":\"p1\",\"thought\":\"Hel\"}\n\nevent: plan_item\ndata: {\"id\":\"p1\",\"thought\":\"Hello\"}\n\nevent: token_usage\ndata: {\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}\n\nevent: done\ndata: {}\n\n";
        let mock = Mock::start(vec![
            Route::new("/chat_sessions/s1/events", sse.as_bytes().to_vec())
                .content_type("text/event-stream"),
            Route::new(
                "/chat_sessions",
                br#"{"code":0,"data":{"chat_session_id":"s1","message_id":"m1"}}"#.to_vec(),
            ),
        ]);
        let outcome = trae_chat(
            "jwt123",
            "auto",
            &json!([{"role": "user", "content": "hi"}]),
            &json!({}),
            Some(&mock.base),
        )
        .await
        .unwrap();
        assert_eq!(outcome.content, "Hello");
        assert_eq!(outcome.deltas, vec!["Hel", "lo"]);
        assert_eq!(outcome.prompt_tokens, 3);
        assert!(mock.saw("Cloud-IDE-JWT jwt123"));
        assert!(mock.saw("solo_agent_remote"));
    }

    #[test]
    fn windsurf_frame_parse() {
        // ContentChunk{1: "hi"} then DoneChunk{usage{3,2}}, trailer ok.
        let content = [0x0A, 0x04, 0x0A, 0x02, b'h', b'i'];
        let done = [0x1A, 0x04, 0x0A, 0x02, 0x08, 0x03];
        let frame = |flag: u8, payload: &[u8]| {
            let mut out = vec![flag];
            out.extend((payload.len() as u32).to_be_bytes());
            out.extend_from_slice(payload);
            out
        };
        let mut body = frame(0, &content);
        body.extend(frame(0, &done));
        body.extend(frame(0x80, b"grpc-status: 0\r\n"));
        let outcome = windsurf_parse_frames(&body).unwrap();
        assert_eq!(outcome.content, "hi");
        assert_eq!(outcome.prompt_tokens, 3);
        let mut bad = frame(0, &content);
        bad.extend(frame(0x80, b"grpc-status: 7\r\ngrpc-message: denied\r\n"));
        assert!(windsurf_parse_frames(&bad).is_err());
    }

    #[tokio::test]
    async fn windsurf_loopback() {
        let content = [0x0A, 0x04, 0x0A, 0x02, b'o', b'k'];
        let mut body = vec![0u8];
        body.extend((content.len() as u32).to_be_bytes());
        body.extend_from_slice(&content);
        let mock = Mock::start(vec![
            Route::new("/GetChatMessage", body).content_type("application/grpc-web+proto"),
        ]);
        let outcome = windsurf_chat(
            "sk-ws-test",
            "swe-1",
            &json!([{"role": "user", "content": "hi"}]),
            Some(&format!("{}/GetChatMessage", mock.base)),
        )
        .await
        .unwrap();
        assert_eq!(outcome.content, "ok");
        assert!(mock.saw("application/grpc-web+proto"));
    }

    #[test]
    fn perplexity_parse_and_clean() {
        let sse = "data: {\"backend_uuid\":\"u1\",\"blocks\":[{\"intended_usage\":\"markdown\",\"markdown_block\":{\"chunks\":[\"Hello [1] \"],\"progress\":\"IN_PROGRESS\"}}]}\n\ndata: {\"blocks\":[{\"intended_usage\":\"markdown\",\"markdown_block\":{\"chunks\":[\"world\"],\"progress\":\"DONE\"}}],\"final\":true}\n\ndata: [DONE]\n\n";
        let outcome = perplexity_parse_sse(sse).unwrap();
        // DONE block replaces full answer (oracle semantics).
        assert_eq!(outcome.content, "world");
        assert_eq!(outcome.session_id.as_deref(), Some("u1"));
        assert_eq!(perplexity_clean_response("a [12] b", true), "a b");
        assert_eq!(perplexity_model_pref("pplx-gpt", true).1, "gpt54_thinking");
    }

    #[tokio::test]
    async fn perplexity_loopback() {
        let sse = "data: {\"backend_uuid\":\"u9\",\"blocks\":[{\"intended_usage\":\"markdown\",\"markdown_block\":{\"chunks\":[\"Answer\"],\"progress\":\"IN_PROGRESS\"}}]}\n\ndata: [DONE]\n\n";
        let mock = Mock::start(vec![
            Route::new("/perplexity_ask", sse.as_bytes().to_vec())
                .content_type("text/event-stream"),
        ]);
        let outcome = perplexity_chat(
            None,
            Some("sess-token"),
            "pplx-auto",
            &json!([{"role": "user", "content": "what?"}]),
            None,
            false,
            None,
            Some(&format!("{}/perplexity_ask", mock.base)),
        )
        .await
        .unwrap();
        assert_eq!(outcome.content, "Answer");
        assert!(mock.saw("__Secure-next-auth.session-token=sess-token"));
        assert!(mock.saw("pplx_pro"));
    }

    #[test]
    fn grok_cookie_and_parse() {
        assert_eq!(grok_cookie_header("tok123"), "sso=tok123");
        assert_eq!(
            grok_cookie_header("sso=a; other=x; cf_clearance=b"),
            "sso=a; cf_clearance=b"
        );
        let ndjson = "{\"result\":{\"response\":{\"token\":\"Hel\",\"responseId\":\"r1\"}}}\n{\"result\":{\"response\":{\"token\":\"lo\"}}}\n";
        let outcome = grok_parse_ndjson(ndjson, false).unwrap();
        assert_eq!(outcome.content, "Hello");
        assert_eq!(outcome.session_id.as_deref(), Some("r1"));
    }

    #[tokio::test]
    async fn grok_chat_loopback() {
        let ndjson = "{\"result\":{\"response\":{\"token\":\"hi there\"}}}\n";
        let mock = Mock::start(vec![
            Route::new("/conversations/new", ndjson.as_bytes().to_vec())
                .content_type("application/x-ndjson"),
        ]);
        let outcome = grok_web_chat(
            "sso=abc",
            "grok-4.1-fast",
            &json!([{"role": "user", "content": "hello"}]),
            Some(&format!("{}/conversations/new", mock.base)),
        )
        .await
        .unwrap();
        assert_eq!(outcome.content, "hi there");
        assert!(mock.saw("MODEL_MODE_FAST"));
        assert!(mock.saw("cookie: sso=abc"));
    }

    #[tokio::test]
    async fn uc_mint_and_image_loopback() {
        let client_jwt = jwt(json!({"sid": "sess1"}));
        let session_jwt = jwt(json!({"uid": "user9"}));
        let cookie = format!("__client={client_jwt}; other=1");
        // Result URL points back at the mock; filled after start via
        // a second mock for the artifact.
        let artifact = Mock::start(vec![
            Route::new("/result.png", vec![0x89u8, b'P']).content_type("image/png"),
        ]);
        let mock = Mock::start(vec![
            Route::new(
                "/v1/client/sessions/sess1/tokens",
                format!("{{\"jwt\":\"{session_jwt}\"}}").into_bytes(),
            )
            .header("set-cookie", "__client=rotated; Path=/".to_string()),
            Route::new(
                "/v2/image-gen",
                format!("{{\"url\":\"{}/result.png\"}}", artifact.base).into_bytes(),
            ),
        ]);
        let options = UcOptions {
            clerk_base: Some(mock.base.clone()),
            api_base: Some(mock.base.clone()),
            poll_interval: Duration::from_millis(1),
            poll_timeout: Duration::from_secs(5),
            ..Default::default()
        };
        let (artifacts, rotated) = uc_web_media(
            &cookie,
            "image",
            "a cat",
            Some("seedream-v4.5"),
            Some("16:9"),
            None,
            None,
            None,
            &options,
        )
        .await
        .unwrap();
        assert_eq!(artifacts.len(), 1);
        assert!(rotated.unwrap().contains("__client=rotated"));
        assert!(mock.saw("model_version"));
        assert!(mock.saw("seedream-v4.5"));
    }

    #[test]
    fn uc_aspect_and_jwt() {
        let (aspect, w, h) = uc_aspect_for(Some("1920x1080"), &[]);
        assert_eq!(
            (aspect.as_str(), w.as_str(), h.as_str()),
            ("16:9", "1024", "576")
        );
        let claims = decode_jwt_claims(&jwt(json!({"uid": "u"}))).unwrap();
        assert_eq!(claims["uid"], "u");
    }
}
