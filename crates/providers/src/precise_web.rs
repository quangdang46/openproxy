//! Precise-501 web cookie-session transports that are plain
//! HTTP given the stored credential: deepseek-web (userToken →
//! access token → PoW-gated completion SSE), chatgpt-web (session
//! access token → Sentinel prepare/PoW → /f/conversation → poll),
//! muse-web session renewal, plus the generic cookie-header
//! normalizer the web executors share.
//!
//! Oracle sources: `js/9router/open-sse/executors/deepseek-web.js`
//! (+ `deepseek-web/pow.js`), `executors/chatgpt-web/{chatHttp,
//! sentinel}.js`, `executors/muse-web/session.js`,
//! `executors/gemini-web.js` cookie parsing.
//!
//! Still browser-bound (see PRECISE501.md): gemini-web Playwright
//! StreamGenerate capture, muse-web DOM chat automation. A chatgpt
//! Turnstile demand is a precise 501 from the HTTP transport here;
//! the oracle's browser fallback (the page's own first-party module
//! runs the VM challenge in-page) lives in
//! `dom_web::chatgpt_web_chat_browser` and the dispatcher retries
//! there when a pooled browser + cookie session exist.

#![forbid(unsafe_code)]

use crate::precise_chat::ChatOutcome;
use crate::precise_media::{TransportError, TransportResult};
use base64::Engine as _;
use openproxy_core::upstream_body::{
    MAX_UPSTREAM_BODY_BYTES, read_body_capped, read_json_capped, read_text_capped,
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

// ---------------------------------------------------------------------------
// generic cookie-session helpers
// ---------------------------------------------------------------------------

/// Normalize a pasted cookie string into a Cookie header, stripping
/// attributes (Path/Domain/Expires/…) — oracle gemini-web
/// `parseCookies`/`normalizeGeminiCookieInput` shape, shared by the
/// web executors. A bare token (no `=`) becomes `{default_name}=…`
/// when a default name is given.
pub fn normalize_cookie_header(raw: &str, default_name: Option<&str>) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    if !raw.contains('=') {
        return match default_name {
            Some(name) => format!("{name}={raw}"),
            None => raw.to_string(),
        };
    }
    const ATTRS: [&str; 8] = [
        "path",
        "domain",
        "expires",
        "max-age",
        "secure",
        "httponly",
        "samesite",
        "partitioned",
    ];
    raw.split(';')
        .filter_map(|part| {
            let (name, value) = part.trim().split_once('=')?;
            let name = name.trim();
            if name.is_empty() || ATTRS.contains(&name.to_lowercase().as_str()) {
                None
            } else {
                Some(format!("{name}={}", value.trim()))
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

// ---------------------------------------------------------------------------
// deepseek-web
// ---------------------------------------------------------------------------

pub const DEEPSEEK_WEB_BASE: &str = "https://chat.deepseek.com";

pub fn deepseek_model_options(model: &str, body: &Value) -> (&'static str, bool, bool) {
    let m = model.to_lowercase();
    let model_type = if m.contains("pro") || m.contains("expert") {
        "expert"
    } else {
        "default"
    };
    let flag = |keys: &[&str]| {
        keys.iter()
            .any(|k| body.get(k).and_then(Value::as_bool) == Some(true))
    };
    let thinking = m.contains("r1")
        || m.contains("think")
        || m.contains("reason")
        || flag(&["thinking_enabled", "thinking"])
        || body.get("reasoning_effort").is_some_and(|v| !v.is_null());
    let search = m.contains("search") || flag(&["search_enabled", "search", "web_search"]);
    (model_type, thinking, search)
}

fn deepseek_headers(access_token: Option<&str>) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> =
        match crate::executors_deepseek_web::deepseek_fake_headers() {
            Value::Object(map) => map
                .into_iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_string())))
                .collect(),
            _ => Vec::new(),
        };
    if let Some(token) = access_token {
        headers.push(("Authorization".into(), format!("Bearer {token}")));
    }
    headers
}

fn fake_cookie() -> String {
    let ts = crate::entropy::now_ms();
    let hex = |n: usize| -> String {
        crate::entropy::random_bytes(n.div_ceil(2))
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            .chars()
            .take(n)
            .collect()
    };
    format!(
        "intercom-HWWAFSESTIME={ts}; HWWAFSESID={}; Hm_lvt_{}={}; _frid={}",
        hex(18),
        crate::entropy::random_uuid(),
        ts / 1000,
        crate::entropy::random_uuid()
    )
}

async fn deepseek_json(
    http: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    access_token: &str,
    body: Option<Value>,
    extra: &[(String, String)],
) -> TransportResult<(u16, Value, String)> {
    let mut req = http.request(method, url);
    for (name, value) in deepseek_headers(Some(access_token)) {
        req = req.header(name, value);
    }
    for (name, value) in extra {
        req = req.header(name, value);
    }
    if let Some(body) = body {
        req = req.header("Content-Type", "application/json").json(&body);
    }
    let res = req.send().await.map_err(|e| upstream(e.to_string()))?;
    let status = res.status().as_u16();
    let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    let parsed: Value =
        openproxy_core::json_depth::parse_guarded_json_str(&text).unwrap_or(Value::Null);
    Ok((status, parsed, text))
}

/// Parse DeepSeek completion SSE (oracle `transformSSE` core):
/// fragment patches route to thinking/content by fragment type and
/// `thinking_enabled`; string `v` payloads append to the current
/// path; search citations append at finish.
pub fn deepseek_parse_sse(sse_text: &str, model: &str) -> ChatOutcome {
    let mut outcome = ChatOutcome {
        finish_reason: "stop".to_string(),
        ..Default::default()
    };
    let thinking_model = crate::deepseek_stream_format::is_thinking_model(model);
    let search_model = crate::deepseek_stream_format::is_search_model(model);
    let mut current_path = String::new();
    let mut search_results: Vec<Value> = Vec::new();

    let mut send = |outcome: &mut ChatOutcome, raw: &str, current_path: &str| {
        let text = crate::deepseek_stream_format::format_stream_content(raw, model);
        if text.is_empty() {
            return;
        }
        let path = if !current_path.is_empty() {
            current_path
        } else if thinking_model {
            "thinking"
        } else if search_model {
            "content"
        } else {
            ""
        };
        if path == "thinking" {
            outcome.reasoning.push_str(&text);
            outcome.reasoning_deltas.push(text);
        } else {
            outcome.content.push_str(&text);
            outcome.deltas.push(text);
        }
    };

    for line in sse_text.lines() {
        let Some(payload) = line.strip_prefix("data:") else {
            continue;
        };
        let payload = payload.trim();
        if payload == "[DONE]" {
            break;
        }
        let Ok(data) = openproxy_core::json_depth::parse_guarded_json_str(payload) else {
            continue;
        };
        let p = data.get("p").and_then(Value::as_str).unwrap_or("");
        let o = data.get("o").and_then(Value::as_str).unwrap_or("");
        let v = data.get("v").cloned().unwrap_or(Value::Null);

        if let Some(response) = v.get("response") {
            match response.get("thinking_enabled").and_then(Value::as_bool) {
                Some(true) => current_path = "thinking".to_string(),
                Some(false) => current_path = "content".to_string(),
                None => {}
            }
            if let Some(fragments) = response.get("fragments").and_then(Value::as_array) {
                for frag in fragments {
                    handle_fragment(frag, &mut current_path, &mut outcome, &mut send);
                }
            }
        }
        if p == "response/fragments" {
            match &v {
                Value::Array(fragments) => {
                    for frag in fragments {
                        handle_fragment(frag, &mut current_path, &mut outcome, &mut send);
                    }
                }
                Value::Object(_) => handle_fragment(&v, &mut current_path, &mut outcome, &mut send),
                _ => {}
            }
        }
        if p == "response"
            && let Some(entries) = v.as_array()
        {
            for entry in entries {
                if entry.get("p").and_then(Value::as_str) == Some("response")
                    && entry
                        .pointer("/v/thinking_enabled")
                        .and_then(Value::as_bool)
                        == Some(true)
                {
                    current_path = "thinking".to_string();
                }
            }
        }
        if p == "response/search_results" {
            if let Some(results) = v.as_array() {
                if o != "BATCH" {
                    search_results = results.clone();
                } else {
                    for op in results {
                        if let Some(path) = op.get("p").and_then(Value::as_str)
                            && let Some(index) = path
                                .strip_suffix("/cite_index")
                                .and_then(|n| n.parse::<usize>().ok())
                            && let Some(slot) = search_results.get_mut(index)
                        {
                            slot["cite_index"] = op.get("v").cloned().unwrap_or(Value::Null);
                        }
                    }
                }
            }
            continue;
        }
        if let Some(text) = v.as_str() {
            let path = current_path.clone();
            send(&mut outcome, text, &path);
        } else if p == "response"
            && let Some(entries) = v.as_array()
        {
            for entry in entries {
                if let Some(items) = entry.get("v").and_then(Value::as_array) {
                    let joined: String = items
                        .iter()
                        .filter_map(|item| item.get("content").and_then(Value::as_str))
                        .collect();
                    if !joined.is_empty() {
                        let path = current_path.clone();
                        send(&mut outcome, &joined, &path);
                    }
                }
            }
        }
    }
    if let Ok(citations) =
        crate::deepseek_stream_format::append_search_citations(&search_results, model)
        && !citations.is_empty()
    {
        let addition = format!("\n\n{citations}");
        outcome.content.push_str(&addition);
        outcome.deltas.push(addition);
    }
    outcome
}

fn handle_fragment(
    frag: &Value,
    current_path: &mut String,
    outcome: &mut ChatOutcome,
    send: &mut dyn FnMut(&mut ChatOutcome, &str, &str),
) {
    let kind = frag
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_uppercase();
    match kind.as_str() {
        "THINK" => *current_path = "thinking".to_string(),
        "ANSWER" | "RESPONSE" => *current_path = "content".to_string(),
        _ => {}
    }
    if let Some(content) = frag.get("content").and_then(Value::as_str)
        && !content.is_empty()
    {
        let path = current_path.clone();
        send(outcome, content, &path);
    }
}

/// Full deepseek-web turn. `user_token` is the localStorage
/// userToken from the stored credential. Tool-prompt translation
/// (`deepseekWebTools`) stays at the server layer — pass the
/// prepared prompt via `prompt_override` for tool turns.
pub async fn deepseek_web_chat(
    user_token: &str,
    model: &str,
    messages: &Value,
    body: &Value,
    prompt_override: Option<&str>,
    history_window: f64,
    base_url_override: Option<&str>,
) -> TransportResult<ChatOutcome> {
    let base = base_url_override
        .unwrap_or(DEEPSEEK_WEB_BASE)
        .trim_end_matches('/');
    let api = format!("{base}/api");
    let http = client(300)?;

    // users/current exchange (oracle acquireAccessToken; the cached
    // variant in executors_deepseek_web targets the live host, so
    // the override seam does its own exchange).
    let access_token = if base_url_override.is_none() {
        crate::executors_deepseek_web::acquire_access_token(
            Value::String(user_token.to_string()),
            Value::Null,
            Value::Null,
        )
        .await
        .map_err(|e| TransportError::new(401, e))?
        .as_str()
        .unwrap_or_default()
        .to_string()
    } else {
        let (status, json_body, _) = deepseek_json(
            &http,
            reqwest::Method::GET,
            &format!("{api}/v0/users/current"),
            user_token,
            None,
            &[],
        )
        .await?;
        if status == 401 || status == 403 {
            return Err(TransportError::new(
                401,
                "Token invalid or expired — get a new userToken from DeepSeek localStorage",
            ));
        }
        if status != 200 {
            return Err(upstream(format!("users/current HTTP {status}")));
        }
        let code = json_body.get("code").and_then(Value::as_i64).unwrap_or(0);
        if code != 0 {
            let msg = json_body
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("rejected");
            return Err(TransportError::new(
                401,
                format!("DeepSeek rejected token: {msg}"),
            ));
        }
        json_body
            .pointer("/data/biz_data/token")
            .or_else(|| json_body.pointer("/biz_data/token"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| upstream("Failed to acquire token"))?
            .to_string()
    };

    let prompt = match prompt_override {
        Some(prompt) => prompt.to_string(),
        None => crate::executors_deepseek_web::messages_to_prompt(messages, Some(history_window))
            .map_err(|e| TransportError::new(400, e))?,
    };
    let (model_type, thinking, search) = deepseek_model_options(model, body);

    // Fresh chat session per request (oracle default).
    let cookie = fake_cookie();
    let (status, json_body, _) = deepseek_json(
        &http,
        reqwest::Method::POST,
        &format!("{api}/v0/chat_session/create"),
        &access_token,
        Some(json!({})),
        &[("Cookie".to_string(), cookie.clone())],
    )
    .await?;
    if status != 200 {
        return Err(upstream(format!("chat_session/create HTTP {status}")));
    }
    let session_id = json_body
        .pointer("/data/biz_data/chat_session/id")
        .or_else(|| json_body.pointer("/biz_data/chat_session/id"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            upstream(format!(
                "No session id: code={}",
                json_body
                    .get("code")
                    .map(|v| v.to_string())
                    .unwrap_or_default()
            ))
        })?
        .to_string();

    let result = deepseek_completion(
        &http,
        &api,
        &access_token,
        &cookie,
        &session_id,
        &prompt,
        model_type,
        thinking,
        search,
        body,
    )
    .await;
    // Best-effort session cleanup (oracle deleteSessionOnDeepSeek).
    let _ = deepseek_json(
        &http,
        reqwest::Method::POST,
        &format!("{api}/v0/chat_session/delete"),
        &access_token,
        Some(json!({"chat_session_id": session_id})),
        &[],
    )
    .await;
    let sse = result?;
    Ok(deepseek_parse_sse(&sse, model))
}

#[allow(clippy::too_many_arguments)]
async fn deepseek_completion(
    http: &reqwest::Client,
    api: &str,
    access_token: &str,
    cookie: &str,
    session_id: &str,
    prompt: &str,
    model_type: &str,
    thinking: bool,
    search: bool,
    body: &Value,
) -> TransportResult<String> {
    // PoW challenge + solve (DeepSeekHashV1).
    let (status, json_body, _) = deepseek_json(
        http,
        reqwest::Method::POST,
        &format!("{api}/v0/chat/create_pow_challenge"),
        access_token,
        Some(json!({"target_path": "/api/v0/chat/completion"})),
        &[],
    )
    .await?;
    if status != 200 {
        return Err(upstream(format!("create_pow_challenge HTTP {status}")));
    }
    let challenge = json_body
        .pointer("/data/biz_data/challenge")
        .or_else(|| json_body.pointer("/biz_data/challenge"))
        .cloned()
        .ok_or_else(|| upstream("Invalid DeepSeek PoW challenge"))?;
    let answer = crate::deepseek_pow::solve_deep_seek_pow(
        challenge.get("algorithm").cloned().unwrap_or(Value::Null),
        challenge.get("challenge").cloned().unwrap_or(Value::Null),
        challenge.get("salt").cloned().unwrap_or(Value::Null),
        challenge.get("difficulty").cloned().unwrap_or(Value::Null),
        challenge.get("expire_at").cloned().unwrap_or(Value::Null),
    )
    .map_err(upstream)?;
    let answer_n = answer.as_f64().unwrap_or(-1.0);
    if answer_n < 0.0 {
        return Err(upstream("PoW solver failed"));
    }
    let pow_response = base64::engine::general_purpose::STANDARD.encode(
        json!({
            "algorithm": challenge.get("algorithm"),
            "challenge": challenge.get("challenge"),
            "salt": challenge.get("salt"),
            "answer": answer_n as i64,
            "signature": challenge.get("signature"),
            "target_path": "/api/v0/chat/completion",
        })
        .to_string()
        .as_bytes(),
    );

    let payload = json!({
        "chat_session_id": session_id,
        "parent_message_id": null,
        "model_type": model_type,
        "prompt": prompt,
        "ref_file_ids": body.get("ref_file_ids").cloned().unwrap_or_else(|| json!([])),
        "thinking_enabled": thinking,
        "search_enabled": search,
        "preempt": false,
    });
    let mut req = http.post(format!("{api}/v0/chat/completion"));
    for (name, value) in deepseek_headers(Some(access_token)) {
        req = req.header(name, value);
    }
    let res = req
        .header("Content-Type", "application/json")
        .header("X-Ds-Pow-Response", pow_response)
        .header("X-Client-Timezone-Offset", "0")
        .header("Cookie", cookie)
        .json(&payload)
        .send()
        .await
        .map_err(|e| upstream(e.to_string()))?;
    let status = res.status().as_u16();
    let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    if status != 200 {
        let message = match status {
            401 | 403 => {
                "DeepSeek token expired — get a fresh userToken from localStorage.".to_string()
            }
            429 => "DeepSeek rate limited. Wait a moment and retry.".to_string(),
            _ => format!("DeepSeek API error ({status})"),
        };
        return Err(TransportError::new(status, message));
    }
    // Error payload can arrive as JSON instead of SSE.
    if let Ok(parsed) = openproxy_core::json_depth::parse_guarded_json_str(&text) {
        let code = parsed.get("code").and_then(Value::as_i64).unwrap_or(0);
        if code != 0 {
            let msg = parsed
                .get("msg")
                .and_then(Value::as_str)
                .or_else(|| parsed.pointer("/data/biz_msg").and_then(Value::as_str))
                .unwrap_or("DeepSeek error");
            return Err(upstream(format!("DeepSeek error {code}: {msg}")));
        }
    }
    Ok(text)
}

// ---------------------------------------------------------------------------
// chatgpt-web (chatHttp.js + sentinel.js)
// ---------------------------------------------------------------------------

pub const CHATGPT_WEB_BASE: &str = "https://chatgpt.com";
pub const CHATGPT_WEB_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";

fn js_date_string() -> String {
    // `new Date().toString()` shape; exact value is fingerprint noise.
    let secs = (crate::entropy::now_ms() / 1000) as i64;
    let iso = crate::handler_seam::iso_from_ms(secs * 1000);
    format!("{iso} (Coordinated Universal Time)")
}

/// Oracle `buildFingerprint` 24-slot array.
pub fn chatgpt_fingerprint(user_agent: &str) -> Vec<Value> {
    let pick = |list: &[&str]| -> String {
        let idx = crate::entropy::random_bytes(1)[0] as usize % list.len();
        list[idx].to_string()
    };
    let nav_key = pick(&["userAgent", "language", "hardwareConcurrency"]);
    vec![
        json!(2080),
        json!(js_date_string()),
        Value::Null,
        json!(0),
        json!(user_agent),
        json!(pick(&[
            "https://chatgpt.com/cdn/assets/685809.dec86dcdc1.js",
            "https://chatgpt.com/cdn/assets/399565.a1117ca8b4.js",
        ])),
        Value::Null,
        json!("en-US"),
        json!("en-US,en"),
        json!(0),
        json!(format!("{nav_key}\u{2212}{user_agent}")),
        json!(pick(&[
            "cookie",
            "domain",
            "readyState",
            "title",
            "URL",
            "charset",
            "location",
        ])),
        json!(pick(&[
            "caches",
            "crypto",
            "fetch",
            "indexedDB",
            "localStorage",
            "origin",
        ])),
        json!(0),
        json!(crate::entropy::random_uuid()),
        json!(""),
        json!(8),
        json!(0),
        json!(0),
        json!(0),
        json!(0),
        json!(0),
        json!(0),
        json!(0),
        json!(0),
    ]
}

fn encode_fingerprint(slots: &[Value]) -> String {
    base64::engine::general_purpose::STANDARD
        .encode(Value::Array(slots.to_vec()).to_string().as_bytes())
}

pub fn chatgpt_prepare_token(user_agent: &str) -> String {
    let mut slots = chatgpt_fingerprint(user_agent);
    slots[3] = json!(1);
    slots[9] = json!(0);
    format!("gAAAAAC{}", encode_fingerprint(&slots))
}

/// Oracle `solveProofOfWork` (`gAAAAAB<base64>~S`, ≤500k iterations).
pub fn chatgpt_solve_pow(
    seed: &str,
    difficulty: &str,
    user_agent: &str,
) -> TransportResult<String> {
    if seed.is_empty() || difficulty.is_empty() {
        return Err(upstream(
            "ChatGPT sentinel asked for proof of work without seed/difficulty",
        ));
    }
    let started = std::time::Instant::now();
    let mut slots = chatgpt_fingerprint(user_agent);
    for counter in 0..500_000u64 {
        slots[3] = json!(counter);
        slots[9] = json!(started.elapsed().as_millis() as u64);
        let encoded = encode_fingerprint(&slots);
        let hash =
            crate::chatgpt_web_sentinel::sentinel_hash(Value::String(format!("{seed}{encoded}")))
                .map_err(upstream)?;
        let hash = hash.as_str().unwrap_or_default();
        if hash.get(..difficulty.len()).unwrap_or(hash) <= difficulty {
            return Ok(format!("gAAAAAB{encoded}~S"));
        }
    }
    Err(upstream(
        "ChatGPT sentinel proof of work exhausted its iteration budget",
    ))
}

async fn chatgpt_post_json(
    http: &reqwest::Client,
    url: &str,
    headers: &[(String, String)],
    body: &Value,
) -> TransportResult<Value> {
    let mut req = http
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(body);
    for (name, value) in headers {
        req = req.header(name, value);
    }
    let res = req.send().await.map_err(|e| upstream(e.to_string()))?;
    let status = res.status().as_u16();
    let text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    if status != 200 {
        let path = url::Url::parse(url)
            .map(|u| u.path().to_string())
            .unwrap_or_default();
        return Err(TransportError::new(
            status,
            format!(
                "ChatGPT {path} failed (HTTP {status}) {}",
                &text[..text.len().min(200)]
            ),
        ));
    }
    openproxy_core::json_depth::parse_guarded_json_str(&text).map_err(|_| {
        let path = url::Url::parse(url)
            .map(|u| u.path().to_string())
            .unwrap_or_default();
        upstream(format!("ChatGPT {path} returned invalid JSON"))
    })
}

/// Precise-501 message for a sentinel Turnstile demand with no
/// browser fallback available. Names the requirement; a token is
/// never fabricated.
pub const CHATGPT_TURNSTILE_REQUIRED_MESSAGE: &str = "ChatGPT requires the Turnstile challenge — browser path required (executors/chatgpt-web/sentinel.js)";

/// Sentinel requirements demand the Turnstile VM challenge
/// (`turnstile.required === true`). Oracle note: `sentinel.js`
/// `fetchSentinelHeaders` itself treats this as informational and
/// never throws its `TurnstileRequiredError`; the executor
/// (`chatgpt-web.js` `#executeHttp`) falls back to the browser
/// clean-room turn only when an error carries
/// `code === "TURNSTILE_REQUIRED"` or matches /Turnstile/i. This
/// transport surfaces the demand explicitly (precise 501) so the
/// dispatcher can make that same fallback decision instead of
/// sending a conversation request the upstream will reject.
pub fn chatgpt_turnstile_required(requirements: &Value) -> bool {
    requirements
        .pointer("/turnstile/required")
        .and_then(Value::as_bool)
        == Some(true)
}

/// Is this transport error the precise Turnstile 501 (the
/// dispatcher's cue to retry via the browser path, oracle
/// `error?.code === "TURNSTILE_REQUIRED" || /Turnstile/i.test(...)`)?
pub fn is_chatgpt_turnstile_error(error: &TransportError) -> bool {
    error.status == 501 && error.message.contains("Turnstile")
}

/// Prepare → requirements (+PoW).
/// Turnstile demand is reported as a precise 501 (browser-only VM
/// challenge) instead of silently omitting the token; callers with
/// a pooled browser retry via `dom_web::chatgpt_web_chat_browser`.
pub async fn chatgpt_sentinel_headers(
    base: &str,
    access_token: &str,
    user_agent: &str,
) -> TransportResult<Vec<(String, String)>> {
    let http = client(60)?;
    let auth = vec![
        (
            "Authorization".to_string(),
            format!("Bearer {access_token}"),
        ),
        ("User-Agent".to_string(), user_agent.to_string()),
    ];
    let mut prepare_headers = auth.clone();
    prepare_headers.push((
        "OpenAI-Sentinel-Chat-Requirements-Prepare-Token".to_string(),
        chatgpt_prepare_token(user_agent),
    ));
    let prepared = chatgpt_post_json(
        &http,
        &format!("{base}/backend-api/sentinel/chat-requirements/prepare"),
        &prepare_headers,
        &json!({}),
    )
    .await?;
    let prepare_token = prepared
        .get("prepare_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| upstream("ChatGPT sentinel prepare returned no prepare_token"))?
        .to_string();
    let mut req_headers = auth;
    req_headers.push((
        "OpenAI-Sentinel-Chat-Requirements-Prepare-Token".to_string(),
        prepare_token,
    ));
    let requirements = chatgpt_post_json(
        &http,
        &format!("{base}/backend-api/sentinel/chat-requirements"),
        &req_headers,
        &json!({}),
    )
    .await?;
    if chatgpt_turnstile_required(&requirements) {
        return Err(TransportError::new(501, CHATGPT_TURNSTILE_REQUIRED_MESSAGE));
    }
    let mut tokens = Vec::new();
    if let Some(token) = requirements.get("token").and_then(Value::as_str) {
        tokens.push((
            "OpenAI-Sentinel-Chat-Requirements-Token".to_string(),
            token.to_string(),
        ));
    }
    if requirements
        .pointer("/proofofwork/required")
        .and_then(Value::as_bool)
        == Some(true)
    {
        let seed = requirements
            .pointer("/proofofwork/seed")
            .and_then(Value::as_str)
            .unwrap_or("");
        let difficulty = requirements
            .pointer("/proofofwork/difficulty")
            .and_then(Value::as_str)
            .unwrap_or("");
        tokens.push((
            "OpenAI-Sentinel-Proof-Token".to_string(),
            chatgpt_solve_pow(seed, difficulty, user_agent)?,
        ));
    }
    Ok(tokens)
}

/// Cookie jar → `/api/auth/session`.
pub async fn chatgpt_fetch_access_token(
    cookie: &str,
    base_url_override: Option<&str>,
) -> TransportResult<String> {
    let base = base_url_override
        .unwrap_or(CHATGPT_WEB_BASE)
        .trim_end_matches('/');
    let http = client(60)?;
    let mut req = http
        .get(format!("{base}/api/auth/session"))
        .header("User-Agent", CHATGPT_WEB_UA)
        .header("Accept", "application/json");
    if !cookie.is_empty() {
        req = req.header("Cookie", cookie);
    }
    let res = req.send().await.map_err(|e| upstream(e.to_string()))?;
    let status = res.status().as_u16();
    if status != 200 {
        return Err(TransportError::new(
            if status == 403 { 401 } else { status },
            format!("ChatGPT session unavailable (HTTP {status})"),
        ));
    }
    let body: Value = read_json_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(Value::Null);
    body.get("accessToken")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| TransportError::new(401, "ChatGPT session is not signed in"))
}

/// Oracle `flattenMessages` (system first, tool results tagged,
/// assistant tool_calls as `<tool>` blocks).
pub fn chatgpt_flatten_messages(messages: &[Value]) -> String {
    let mut system_lines = Vec::new();
    let mut lines = Vec::new();
    for message in messages {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user");
        let mut parts: Vec<String> = Vec::new();
        match message.get("content") {
            Some(Value::String(s)) => parts.push(s.clone()),
            Some(Value::Array(items)) => {
                for part in items {
                    match part {
                        Value::String(s) => parts.push(s.clone()),
                        _ => {
                            if let Some(text) = part.get("text").and_then(Value::as_str) {
                                parts.push(text.to_string());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let Some(name) = call.pointer("/function/name").and_then(Value::as_str) else {
                    continue;
                };
                let args_raw = call
                    .pointer("/function/arguments")
                    .cloned()
                    .unwrap_or(Value::Null);
                let args = match &args_raw {
                    Value::String(s) => openproxy_core::json_depth::parse_guarded_json_str(s)
                        .unwrap_or_else(|_| args_raw.clone()),
                    other => other.clone(),
                };
                parts.push(format!(
                    "<tool>{}</tool>",
                    json!({"name": name, "arguments": args})
                ));
            }
        }
        let text = parts.join("\n").trim().to_string();
        if text.is_empty() {
            continue;
        }
        match role {
            "system" | "developer" => system_lines.push(text),
            "tool" => {
                let id = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .map(|id| format!(" ({id})"))
                    .unwrap_or_default();
                lines.push(format!("Tool result{id}: {text}"));
            }
            "assistant" => lines.push(format!("Assistant: {text}")),
            _ => lines.push(text),
        }
    }
    system_lines
        .into_iter()
        .chain(lines)
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `None` until `is_complete`.
pub fn chatgpt_finished_text(document: &Value) -> Option<(String, String)> {
    let mapping = document.get("mapping")?.as_object()?;
    let mut text = String::new();
    let mut complete = false;
    let mut error_text = String::new();
    for node in mapping.values() {
        let Some(message) = node.get("message") else {
            continue;
        };
        let role = message
            .pointer("/author/role")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        if role != "assistant" {
            continue;
        }
        if message
            .pointer("/metadata/is_complete")
            .and_then(Value::as_bool)
            == Some(true)
        {
            complete = true;
        }
        if message
            .pointer("/content/content_type")
            .and_then(Value::as_str)
            == Some("text")
            && let Some(parts) = message.pointer("/content/parts").and_then(Value::as_array)
        {
            for part in parts {
                if let Some(s) = part.as_str() {
                    text.push_str(s);
                }
            }
        }
        if message
            .pointer("/metadata/is_error")
            .and_then(Value::as_bool)
            == Some(true)
            && let Some(parts) = message.pointer("/content/parts").and_then(Value::as_array)
        {
            let joined: String = parts.iter().filter_map(Value::as_str).collect();
            if !joined.is_empty() {
                error_text = joined;
            }
        }
    }
    if !complete {
        return None;
    }
    Some((text, error_text))
}

#[derive(Debug, Clone)]
pub struct ChatGptOptions {
    pub base_url: Option<String>,
    pub poll_interval: Duration,
    pub poll_timeout: Duration,
}

impl Default for ChatGptOptions {
    fn default() -> Self {
        Self {
            base_url: None,
            poll_interval: Duration::from_millis(1_500),
            poll_timeout: Duration::from_secs(180),
        }
    }
}

/// Full chatgpt-web HTTP turn (oracle `runChatGptWebHttpTurn`
/// without the webTools prompt contract — pass `prompt_override`
/// for tool turns; raw text returns for downstream `<tool>` parse).
pub async fn chatgpt_web_chat(
    access_token: &str,
    cookie: &str,
    messages: &[Value],
    prompt_override: Option<&str>,
    options: &ChatGptOptions,
) -> TransportResult<ChatOutcome> {
    if access_token.is_empty() {
        return Err(TransportError::new(
            401,
            "ChatGPT session has no access token",
        ));
    }
    if messages.is_empty() {
        return Err(TransportError::new(400, "ChatGPT Web requires messages"));
    }
    let prompt = match prompt_override {
        Some(prompt) => prompt.to_string(),
        None => chatgpt_flatten_messages(messages),
    };
    if prompt.trim().is_empty() {
        return Err(TransportError::new(
            400,
            "ChatGPT Web requires non-empty text",
        ));
    }
    let base = options
        .base_url
        .as_deref()
        .unwrap_or(CHATGPT_WEB_BASE)
        .trim_end_matches('/');
    let sentinel = chatgpt_sentinel_headers(base, access_token, CHATGPT_WEB_UA).await?;
    let mut headers = sentinel;
    headers.push((
        "Authorization".to_string(),
        format!("Bearer {access_token}"),
    ));
    headers.push(("User-Agent".to_string(), CHATGPT_WEB_UA.to_string()));
    if !cookie.is_empty() {
        headers.push(("Cookie".to_string(), cookie.to_string()));
    }
    let http = client(180)?;
    let mut prepare_headers = headers.clone();
    prepare_headers.push(("Accept".to_string(), "application/json".to_string()));
    let prepare = chatgpt_post_json(
        &http,
        &format!("{base}/backend-api/f/conversation/prepare"),
        &prepare_headers,
        &json!({
            "action": "next",
            "parent_message_id": crate::entropy::random_uuid(),
            "model": "auto",
            "client_prepare_state": "success",
            "timezone_offset_min": 0,
            "timezone": "UTC",
            "conversation_mode": {"kind": "primary_assistant"},
            "partial_query": {
                "id": crate::entropy::random_uuid(),
                "author": {"role": "user"},
                "content": {"content_type": "text", "parts": [prompt]},
            },
            "supports_buffering": true,
            "supported_encodings": ["v1"],
            "client_contextual_info": {"app_name": "chatgpt.com"},
        }),
    )
    .await
    .map_err(|e| {
        TransportError::new(
            e.status,
            e.message.replace(
                "ChatGPT /backend-api/f/conversation/prepare",
                "ChatGPT prepare",
            ),
        )
    })?;
    let conduit = prepare
        .get("conduit_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let mut req = http
        .post(format!("{base}/backend-api/f/conversation"))
        .header("Accept", "text/event-stream")
        .header("X-Conduit-Token", conduit)
        .header("X-Oai-Turn-Trace-Id", crate::entropy::random_uuid())
        .header("Content-Type", "application/json")
        .json(&json!({
            "action": "next",
            "messages": [{
                "id": crate::entropy::random_uuid(),
                "author": {"role": "user"},
                "create_time": crate::entropy::now_ms() as f64 / 1000.0,
                "content": {"content_type": "text", "parts": [prompt]},
                "metadata": {"serialization_metadata": {"custom_symbol_offsets": []}},
            }],
            "parent_message_id": crate::entropy::random_uuid(),
            "model": "auto",
            "client_prepare_state": "sent",
            "timezone_offset_min": 0,
            "timezone": "UTC",
            "conversation_mode": {"kind": "primary_assistant"},
            "enable_message_followups": true,
            "supports_buffering": true,
            "supported_encodings": ["v1"],
            "client_contextual_info": {"app_name": "chatgpt.com"},
            "force_parallel_switch": "auto",
        }));
    for (name, value) in &headers {
        req = req.header(name, value);
    }
    let res = req.send().await.map_err(|e| upstream(e.to_string()))?;
    let status = res.status().as_u16();
    let sse_text = read_text_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    if status != 200 {
        return Err(TransportError::new(
            status,
            format!("ChatGPT conversation failed (HTTP {status})"),
        ));
    }
    let conversation_id = extract_conversation_id(&sse_text)
        .ok_or_else(|| upstream("ChatGPT conversation produced no conversation id"))?;

    let deadline = std::time::Instant::now() + options.poll_timeout;
    loop {
        let mut req = http
            .get(format!("{base}/backend-api/conversation/{conversation_id}"))
            .header("Authorization", format!("Bearer {access_token}"))
            .header("User-Agent", CHATGPT_WEB_UA)
            .header("Accept", "application/json");
        if !cookie.is_empty() {
            req = req.header("Cookie", cookie);
        }
        if let Ok(res) = req.send().await
            && res.status().is_success()
            && let Ok(bytes) = read_body_capped(res, MAX_UPSTREAM_BODY_BYTES).await
            && let Ok(document) = openproxy_core::json_depth::parse_guarded_json_slice(&bytes)
            && let Some((text, error_text)) = chatgpt_finished_text(&document)
        {
            if text.trim().is_empty() && !error_text.is_empty() {
                return Err(TransportError::new(
                    400,
                    format!(
                        "ChatGPT refused the turn: {}",
                        &error_text[..error_text.len().min(200)]
                    ),
                ));
            }
            return Ok(ChatOutcome {
                finish_reason: "stop".to_string(),
                deltas: vec![text.clone()],
                content: text,
                session_id: Some(conversation_id),
                ..Default::default()
            });
        }
        if std::time::Instant::now() >= deadline {
            return Err(TransportError::new(504, "ChatGPT chat turn timed out"));
        }
        tokio::time::sleep(options.poll_interval).await;
    }
}

fn extract_conversation_id(sse_text: &str) -> Option<String> {
    let needle = "\"conversation_id\"";
    let mut search = sse_text;
    while let Some(idx) = search.find(needle) {
        let rest = &search[idx + needle.len()..];
        let rest = rest.trim_start();
        if let Some(rest) = rest.strip_prefix(':') {
            let rest = rest.trim_start();
            if let Some(rest) = rest.strip_prefix('"') {
                let id: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
                    .collect();
                if id.len() == 36 {
                    return Some(id);
                }
            }
        }
        search = &search[idx + needle.len()..];
    }
    None
}

// ---------------------------------------------------------------------------
// muse-web session renewal (muse-web/session.js renewSession)
// ---------------------------------------------------------------------------

pub const MUSE_SITE: &str = "https://muse.ai";
const MUSE_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

#[derive(Debug, Clone, PartialEq)]
pub struct MuseSession {
    pub cookie_header: String,
    pub meta: Value,
}

/// GET /api/session rotates cookies via
/// Set-Cookie; optionally wakes the VM. Chat itself is DOM
/// automation (browser pool) — see PRECISE501.md.
pub async fn muse_renew_session(
    cookie_header: &str,
    wake_vm: bool,
    base_url_override: Option<&str>,
) -> TransportResult<MuseSession> {
    let base = base_url_override.unwrap_or(MUSE_SITE).trim_end_matches('/');
    let mut jar = crate::precise_chat::parse_cookie_jar(cookie_header);
    let http = client(30)?;
    let res = http
        .get(format!("{base}/api/session"))
        .header("User-Agent", MUSE_UA)
        .header("Origin", base)
        .header("Referer", format!("{base}/thread/new"))
        .header("Accept", "application/json")
        .header("Cookie", cookie_header)
        .send()
        .await
        .map_err(|e| upstream(format!("muse.ai session endpoint unreachable: {e}")))?;
    let status = res.status().as_u16();
    if status == 401 || status == 403 {
        return Err(TransportError::new(
            status,
            format!("muse.ai session rejected (HTTP {status}); cookies are no longer valid"),
        ));
    }
    if status >= 400 {
        return Err(TransportError::new(
            status,
            format!("muse.ai session endpoint returned HTTP {status}"),
        ));
    }
    for header in res.headers().get_all(reqwest::header::SET_COOKIE) {
        if let Ok(raw) = header.to_str()
            && let Some(pair) = raw.split(';').next()
            && let Some((name, value)) = pair.trim().split_once('=')
            && !value.trim().is_empty()
        {
            jar.retain(|(n, _)| n != name.trim());
            jar.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    let body: Value = read_json_capped(res, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or_else(|_| json!({}));
    let mut meta = json!({
        "session_status": body.get("status").cloned().unwrap_or(Value::Null),
        "vm_id": body.get("vm_id").cloned().unwrap_or(Value::Null),
        "vm_state": body.get("vm_state").cloned().unwrap_or(Value::Null),
    });
    let renewed = crate::precise_chat::build_cookie_header(&jar);
    if wake_vm
        && let Some(vm_id) = body.get("vm_id").and_then(Value::as_str)
        && body.get("vm_state").and_then(Value::as_str) != Some("DISABLED")
    {
        let wake = http
            .post(format!("{base}/api/hatch/vm/wake"))
            .header("User-Agent", MUSE_UA)
            .header("Origin", base)
            .header("Referer", format!("{base}/thread/new"))
            .header("Content-Type", "application/json")
            .header("Cookie", &renewed)
            .json(&json!({
                "vm_id": vm_id,
                "retry_count": 0,
                "connect_attempt_id": crate::entropy::random_uuid(),
            }))
            .send()
            .await;
        meta["vm_wake_ok"] = json!(matches!(wake, Ok(r) if r.status().as_u16() == 200));
    }
    if let Some(status) = body.get("status").and_then(Value::as_str)
        && status != "assigned"
    {
        meta["warning"] = json!(format!("session status \"{status}\""));
    }
    Ok(MuseSession {
        cookie_header: renewed,
        meta,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::precise_media::mock::{Mock, Route};

    #[test]
    fn cookie_normalize() {
        assert_eq!(
            normalize_cookie_header("a=1; Path=/; b=2; Secure", None),
            "a=1; b=2"
        );
        assert_eq!(
            normalize_cookie_header("baretoken", Some("__Secure-1PSID")),
            "__Secure-1PSID=baretoken"
        );
    }

    #[test]
    fn deepseek_parse_and_options() {
        let sse = "data: {\"v\":{\"response\":{\"thinking_enabled\":true,\"fragments\":[{\"type\":\"THINK\",\"content\":\"hmm \"}]}}}\n\ndata: {\"p\":\"response/fragments\",\"v\":[{\"type\":\"ANSWER\",\"content\":\"Hello\"}]}\n\ndata: {\"v\":\" world\"}\n\ndata: [DONE]\n\n";
        let outcome = deepseek_parse_sse(sse, "deepseek-r1");
        assert_eq!(outcome.content, "Hello world");
        assert_eq!(outcome.reasoning, "hmm ");
        let (kind, thinking, search) = deepseek_model_options("deepseek-pro-search", &json!({}));
        assert_eq!((kind, thinking, search), ("expert", false, true));
    }

    #[tokio::test]
    async fn deepseek_loopback_pow() {
        // difficulty 1 → only nonce 0; challenge is the
        // DeepSeekHashV1 (23-round Keccak) digest of
        // "salt123_9999999999_0" so the solver finds it.
        let challenge = json!({
            "code": 0,
            "data": {"biz_data": {"challenge": {
                "algorithm": "DeepSeekHashV1",
                "challenge": "6fd453058cd41b0f2179d2a3fc5017dfc2244ae846ed6ff2eb93ebc9e2098fc4",
                "salt": "salt123",
                "difficulty": 1,
                "expire_at": 9999999999i64,
                "signature": "sig"
            }}}
        });
        let sse = "data: {\"p\":\"response/fragments\",\"v\":[{\"type\":\"ANSWER\",\"content\":\"pong\"}]}\n\ndata: [DONE]\n\n";
        let mock = Mock::start(vec![
            Route::new(
                "/api/v0/users/current",
                br#"{"code":0,"data":{"biz_data":{"token":"access1"}}}"#.to_vec(),
            ),
            Route::new(
                "/api/v0/chat_session/create",
                br#"{"code":0,"data":{"biz_data":{"chat_session":{"id":"s1"}}}}"#.to_vec(),
            ),
            Route::new(
                "/api/v0/chat/create_pow_challenge",
                challenge.to_string().into_bytes(),
            ),
            Route::new("/api/v0/chat/completion", sse.as_bytes().to_vec())
                .content_type("text/event-stream"),
            Route::new("/api/v0/chat_session/delete", br#"{"code":0}"#.to_vec()),
        ]);
        let outcome = deepseek_web_chat(
            "user-tok",
            "deepseek-chat",
            &json!([{"role": "user", "content": "ping"}]),
            &json!({}),
            None,
            0.0,
            Some(&mock.base),
        )
        .await
        .unwrap();
        assert_eq!(outcome.content, "pong");
        assert!(mock.saw("x-ds-pow-response") || mock.saw("X-Ds-Pow-Response"));
        assert!(mock.saw("\"chat_session_id\":\"s1\""));
    }

    #[test]
    fn chatgpt_pow_and_flatten() {
        let token = chatgpt_solve_pow("seed", "f", CHATGPT_WEB_UA).unwrap();
        assert!(token.starts_with("gAAAAAB"));
        assert!(token.ends_with("~S"));
        assert!(chatgpt_prepare_token(CHATGPT_WEB_UA).starts_with("gAAAAAC"));
        let flat = chatgpt_flatten_messages(&[
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "hi"}),
            json!({"role": "assistant", "content": "yo"}),
        ]);
        assert_eq!(flat, "sys\n\nhi\n\nAssistant: yo");
    }

    #[tokio::test]
    async fn chatgpt_loopback_turn() {
        let conv_id = "123e4567-e89b-12d3-a456-426614174000";
        let sse = format!("data: {{\"conversation_id\":\"{conv_id}\"}}\n\n");
        let document = json!({
            "mapping": {
                "n1": {"message": {
                    "author": {"role": "assistant"},
                    "metadata": {"is_complete": true},
                    "content": {"content_type": "text", "parts": ["Hello from ChatGPT"]}
                }}
            }
        });
        let mock = Mock::start(vec![
            Route::new(
                "/backend-api/sentinel/chat-requirements/prepare",
                br#"{"prepare_token":"prep1"}"#.to_vec(),
            ),
            Route::new(
                "/backend-api/sentinel/chat-requirements",
                br#"{"token":"req1","proofofwork":{"required":true,"seed":"seed","difficulty":"f"}}"#
                    .to_vec(),
            ),
            Route::new(
                "/backend-api/f/conversation/prepare",
                br#"{"conduit_token":"cond1"}"#.to_vec(),
            ),
            Route::new(
                "/backend-api/f/conversation",
                sse.into_bytes(),
            )
            .content_type("text/event-stream"),
            Route::new(
                "/backend-api/conversation/123e4567",
                document.to_string().into_bytes(),
            ),
        ]);
        let outcome = chatgpt_web_chat(
            "access1",
            "session=abc",
            &[json!({"role": "user", "content": "hi"})],
            None,
            &ChatGptOptions {
                base_url: Some(mock.base.clone()),
                poll_interval: Duration::from_millis(1),
                poll_timeout: Duration::from_secs(5),
            },
        )
        .await
        .unwrap();
        assert_eq!(outcome.content, "Hello from ChatGPT");
        assert!(mock.saw("OpenAI-Sentinel-Proof-Token") || mock.saw("openai-sentinel-proof-token"));
        assert!(mock.saw("cond1"));
    }

    #[tokio::test]
    async fn chatgpt_turnstile_demand_is_precise_501() {
        // Mock sentinel demanding Turnstile: the HTTP transport
        // must not fabricate a token or proceed to conversation;
        // it reports the precise 501 the dispatcher keys the
        // browser fallback on.
        let mock = Mock::start(vec![
            Route::new(
                "/backend-api/sentinel/chat-requirements/prepare",
                br#"{"prepare_token":"prep1"}"#.to_vec(),
            ),
            Route::new(
                "/backend-api/sentinel/chat-requirements",
                br#"{"token":"req1","turnstile":{"required":true},"proofofwork":{"required":false}}"#
                    .to_vec(),
            ),
        ]);
        let error = chatgpt_web_chat(
            "access1",
            "session=abc",
            &[json!({"role": "user", "content": "hi"})],
            None,
            &ChatGptOptions {
                base_url: Some(mock.base.clone()),
                poll_interval: Duration::from_millis(1),
                poll_timeout: Duration::from_secs(5),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.status, 501);
        assert!(is_chatgpt_turnstile_error(&error));
        assert!(error.message.contains("browser path required"));
        assert!(!mock.saw("/backend-api/f/conversation"));
        assert!(chatgpt_turnstile_required(
            &json!({"turnstile": {"required": true}})
        ));
        assert!(!chatgpt_turnstile_required(
            &json!({"turnstile": {"required": false}})
        ));
        assert!(!is_chatgpt_turnstile_error(&TransportError::new(
            502,
            "Turnstile upstream exploded"
        )));
    }

    #[tokio::test]
    async fn muse_renew_loopback() {
        let mock = Mock::start(vec![
            Route::new(
                "/api/session",
                br#"{"status":"assigned","vm_id":"vm1","vm_state":"RUNNING"}"#.to_vec(),
            )
            .header("set-cookie", "hatch_gw=newgw; Path=/".to_string()),
            Route::new("/api/hatch/vm/wake", b"{}".to_vec()),
        ]);
        let session = muse_renew_session("hatch_sess=abc; hatch_gw=old", true, Some(&mock.base))
            .await
            .unwrap();
        assert!(session.cookie_header.contains("hatch_gw=newgw"));
        assert_eq!(session.meta["vm_wake_ok"], true);
    }
}
