//! `api.chat` / `responses` / `videos/edits` route cores.
//!
//! The POST handlers proxy an OpenAI-compatible request body to an
//! upstream through an injected [`UpstreamTransport`] — the server crate
//! supplies a `reqwest` adapter; unit tests use a fake. No network, no
//! credentials and no provider defaults live here: the caller resolves
//! the provider/model and the upstream base URL first (see
//! `crates/server/src/lib.rs` `resolve_v1_target`), then hands the
//! already-resolved base URL + API key to these cores.
//!
//! Oracle: `js/9router/src/app/api/v1/api/chat/route.js`,
//! `js/9router/src/app/api/v1/responses/route.js`,
//! `js/9router/src/app/api/v1/videos/edits/route.js`
//! (all three delegate to the `open-sse` chat/video pipelines; the
//! cores below implement the OpenAI-compatible passthrough subset
//! those pipelines perform for OpenAI-compatible upstreams —
//! non-streaming JSON, `stream:true` SSE passthrough, upstream error
//! passthrough. Anthropic-native translation lives in the server
//! (`v1_post_chat_anthropic_native`) and in
//! `openproxy_gateway::chat_core::translate_non_streaming_response`).

use serde_json::{Value, json};
use std::future::Future;

/// A single upstream HTTP round-trip result: raw status, headers and
/// body text. The core parses JSON itself so streaming (`stream:true`)
/// SSE text can pass through untouched.
#[derive(Clone, Debug)]
pub struct UpstreamResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

/// Minimal upstream transport for the v1 POST cores. Implemented by
/// the server crate with `reqwest`; tests use an in-memory fake.
/// `Sync` is a supertrait so the `impl Future + Send` returns below
/// stay `Send` for axum handlers.
pub trait UpstreamTransport: Sync {
    fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> impl Future<Output = Result<UpstreamResponse, String>> + Send;

    fn get(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> impl Future<Output = Result<UpstreamResponse, String>> + Send;
}

/// Upstream endpoint config for a v1 POST core.
#[derive(Clone, Debug, Default)]
pub struct UpstreamConfig {
    /// Base URL: a full endpoint (`…/chat/completions`), a version
    /// prefix (`…/v1`) or a host root — the `*_url` helpers normalize
    /// it to the concrete endpoint.
    pub base_url: String,
    /// Bearer token; empty means no `Authorization` header is sent.
    pub api_key: String,
}

fn join_endpoint(base_url: &str, full_suffix: &str, v1_suffix: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with(full_suffix) {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}{v1_suffix}")
    } else {
        format!("{base}/v1{full_suffix}")
    }
}

/// `…/chat/completions` for a base URL (mirrors the OpenAI-compatible
/// branch of `resolve_v1_target` in `crates/server/src/lib.rs`).
pub fn chat_completions_url(base_url: &str) -> String {
    join_endpoint(base_url, "/chat/completions", "/chat/completions")
}

/// `…/responses` for a base URL.
pub fn responses_url(base_url: &str) -> String {
    join_endpoint(base_url, "/responses", "/responses")
}

/// `…/videos/edits` for a base URL.
pub fn videos_edits_url(base_url: &str) -> String {
    join_endpoint(base_url, "/videos/edits", "/videos/edits")
}

fn auth_headers(config: &UpstreamConfig) -> Vec<(&'static str, String)> {
    let mut headers = vec![("Content-Type", "application/json".to_string())];
    if !config.api_key.trim().is_empty() {
        headers.push(("Authorization", format!("Bearer {}", config.api_key.trim())));
    }
    headers
}

fn header_refs<'a>(headers: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    headers.iter().map(|(k, v)| (*k, v.as_str())).collect()
}

fn shape_response(resp: UpstreamResponse, stream: bool) -> Result<Value, String> {
    let mut header_map = serde_json::Map::new();
    for (k, v) in &resp.headers {
        header_map
            .entry(k.clone())
            .or_insert_with(|| Value::String(v.clone()));
    }
    if stream {
        // SSE passthrough: the raw event stream is the body.
        return Ok(json!({
            "status": resp.status,
            "headers": header_map,
            "body": resp.body,
        }));
    }
    match openproxy_core::json_depth::parse_guarded_json_str(&resp.body) {
        Ok(payload) => Ok(json!({
            "status": resp.status,
            "headers": header_map,
            "body": payload,
        })),
        Err(_) => {
            if (200..300).contains(&resp.status) {
                Err("Upstream returned a non-JSON response".to_string())
            } else {
                Ok(json!({
                    "status": resp.status,
                    "headers": header_map,
                    "body": {"error": resp.body},
                }))
            }
        }
    }
}

/// The upstream model id for a request `model` value: `provider/model`
/// resolves to the bare `model` (matching
/// `openproxy_core::models_util::parse_model`); a bare id passes
/// through. Empty → `Err`.
pub fn upstream_model(request: &Value) -> Result<String, String> {
    let model = request
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Model is required".to_string())?;
    Ok(match model.split_once('/') {
        Some((_, rest)) if !rest.is_empty() => rest.to_string(),
        _ => model.to_string(),
    })
}

/// Validate a chat request and build the upstream body: the caller's
/// `model` value is replaced by its bare upstream id; every other
/// field passes through untouched.
pub fn build_chat_request_body(request: &Value) -> Result<Value, String> {
    let model = upstream_model(request)?;
    if !request.get("messages").is_some_and(Value::is_array) {
        return Err("messages is required".to_string());
    }
    let mut body = request.clone();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("model".to_string(), Value::String(model));
    }
    Ok(body)
}

/// POST handler (chat) — OpenAI-compatible passthrough to the injected
/// upstream. `stream:true` returns the raw SSE text as `body`;
/// otherwise `body` is the parsed upstream JSON. Upstream error
/// statuses pass through unchanged.
pub async fn post_chat<U: UpstreamTransport>(
    request: Value,
    config: &UpstreamConfig,
    transport: &U,
) -> Result<Value, String> {
    let body = build_chat_request_body(&request)?;
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let url = chat_completions_url(&config.base_url);
    let headers = auth_headers(config);
    let refs = header_refs(&headers);
    let resp = transport.post_json(&url, &refs, &body).await?;
    shape_response(resp, stream)
}

/// POST handler (responses) — OpenAI Responses API passthrough to the
/// injected upstream. Validates `model` only; `input` may be a string,
/// array or object, matching the Responses API.
pub async fn post_responses<U: UpstreamTransport>(
    request: Value,
    config: &UpstreamConfig,
    transport: &U,
) -> Result<Value, String> {
    let model = upstream_model(&request)?;
    let mut body = request.clone();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("model".to_string(), Value::String(model));
    }
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let url = responses_url(&config.base_url);
    let headers = auth_headers(config);
    let refs = header_refs(&headers);
    let resp = transport.post_json(&url, &refs, &body).await?;
    shape_response(resp, stream)
}

/// POST handler (videos edits) — JSON passthrough to the injected
/// upstream `…/videos/edits`. The real OpenAI videos/edits endpoint
/// is multipart file upload; that path is the server's
/// `v1_video_create_handler` (raw multipart proxy). This core covers
/// the JSON-metadata shape only.
pub async fn post_videos_edits<U: UpstreamTransport>(
    request: Value,
    config: &UpstreamConfig,
    transport: &U,
) -> Result<Value, String> {
    let model = upstream_model(&request)?;
    let mut body = request.clone();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("model".to_string(), Value::String(model));
    }
    let url = videos_edits_url(&config.base_url);
    let headers = auth_headers(config);
    let refs = header_refs(&headers);
    let resp = transport.post_json(&url, &refs, &body).await?;
    shape_response(resp, false)
}

/// CORS headers — `api/v1/api/chat/route.js:14` (GET, POST, OPTIONS).
pub fn cors_headers_chat() -> Value {
    json!({
        "Access-Control-Allow-Origin": "*",
        "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
        "Access-Control-Allow-Headers": "*",
    })
}

/// CORS headers — `api/v1/responses/route.js:13` (GET, POST, OPTIONS).
pub fn cors_headers_responses() -> Value {
    json!({
        "Access-Control-Allow-Origin": "*",
        "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
        "Access-Control-Allow-Headers": "*",
    })
}

/// CORS headers — `api/v1/videos/edits/route.js:6-8` (POST, OPTIONS).
pub fn cors_headers_videos_edits() -> Value {
    json!({
        "Access-Control-Allow-Origin": "*",
        "Access-Control-Allow-Methods": "POST, OPTIONS",
        "Access-Control-Allow-Headers": "*",
    })
}

/// OPTIONS handler (chat) — `api/v1/api/chat/route.js`.
pub async fn options_chat() -> Result<Value, String> {
    Ok(json!({"status": 200, "headers": cors_headers_chat()}))
}

/// OPTIONS handler (responses).
pub async fn options_responses() -> Result<Value, String> {
    Ok(json!({"status": 200, "headers": cors_headers_responses()}))
}

/// OPTIONS handler (videos edits).
pub async fn options_videos_edits() -> Result<Value, String> {
    Ok(json!({"status": 200, "headers": cors_headers_videos_edits()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::sync::Mutex;

    /// Drive a future to completion without tokio (this crate has no
    /// tokio dependency; the fake transport below never pends, so a
    /// noop-waker poll loop is sufficient — it panics rather than
    /// spinning forever if a future ever does pend).
    fn block_on<F: Future>(fut: F) -> F::Output {
        use std::task::{Context, Poll};
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut fut = Box::pin(fut);
        for _ in 0..10_000 {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(v) => return v,
                Poll::Pending => std::hint::spin_loop(),
            }
        }
        panic!("block_on: future pended (no executor in this crate)");
    }

    /// In-memory fake upstream: returns a canned response and records
    /// the last call. No network.
    struct FakeUpstream {
        canned: Mutex<UpstreamResponse>,
        last_url: Mutex<String>,
        last_body: Mutex<Value>,
        last_headers: Mutex<Vec<(String, String)>>,
    }

    impl FakeUpstream {
        fn new(status: u16, body: &str) -> Self {
            Self {
                canned: Mutex::new(UpstreamResponse {
                    status,
                    headers: vec![("content-type".to_string(), "application/json".to_string())],
                    body: body.to_string(),
                }),
                last_url: Mutex::new(String::new()),
                last_body: Mutex::new(Value::Null),
                last_headers: Mutex::new(Vec::new()),
            }
        }
    }

    impl UpstreamTransport for FakeUpstream {
        async fn post_json(
            &self,
            url: &str,
            headers: &[(&str, &str)],
            body: &Value,
        ) -> Result<UpstreamResponse, String> {
            *self.last_url.lock().unwrap() = url.to_string();
            *self.last_body.lock().unwrap() = body.clone();
            *self.last_headers.lock().unwrap() = headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            Ok(self.canned.lock().unwrap().clone())
        }

        async fn get(
            &self,
            url: &str,
            headers: &[(&str, &str)],
        ) -> Result<UpstreamResponse, String> {
            *self.last_url.lock().unwrap() = url.to_string();
            *self.last_headers.lock().unwrap() = headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            Ok(self.canned.lock().unwrap().clone())
        }
    }

    fn config() -> UpstreamConfig {
        UpstreamConfig {
            base_url: "http://127.0.0.1:9/v1".to_string(),
            api_key: "test-key".to_string(),
        }
    }

    #[test]
    fn endpoint_urls_normalize() {
        assert_eq!(
            chat_completions_url("http://h:1/v1"),
            "http://h:1/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("http://h:1/v1/chat/completions"),
            "http://h:1/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("http://h:1/"),
            "http://h:1/v1/chat/completions"
        );
        assert_eq!(responses_url("http://h:1/v1"), "http://h:1/v1/responses");
        assert_eq!(
            responses_url("http://h:1/v1/responses"),
            "http://h:1/v1/responses"
        );
        assert_eq!(videos_edits_url("http://h:1"), "http://h:1/v1/videos/edits");
    }

    #[test]
    fn upstream_model_strips_provider_prefix() {
        assert_eq!(
            upstream_model(&json!({"model": "openai/gpt-4o"})).unwrap(),
            "gpt-4o"
        );
        assert_eq!(
            upstream_model(&json!({"model": "gpt-4o"})).unwrap(),
            "gpt-4o"
        );
        assert!(upstream_model(&json!({})).is_err());
        assert!(upstream_model(&json!({"model": "  "})).is_err());
    }

    #[test]
    fn build_chat_request_body_validates() {
        assert!(build_chat_request_body(&json!({})).is_err());
        assert!(build_chat_request_body(&json!({"model": "m"})).is_err());
        let body = build_chat_request_body(
            &json!({"model": "p/m", "messages": [{"role": "user", "content": "hi"}]}),
        )
        .unwrap();
        assert_eq!(body["model"], "m");
        assert_eq!(body["messages"][0]["content"], "hi");
    }

    #[test]
    fn post_chat_success_passthrough() {
        let fake = FakeUpstream::new(
            200,
            r#"{"id":"chatcmpl-mock","object":"chat.completion","choices":[{"message":{"role":"assistant","content":"Hello from mock"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":2,"total_tokens":3}}"#,
        );
        let out = block_on(post_chat(
            json!({"model": "mock/gpt-4o", "messages": [{"role": "user", "content": "hi"}]}),
            &config(),
            &fake,
        ))
        .unwrap();
        assert_eq!(out["status"], 200);
        assert_eq!(
            out["body"]["choices"][0]["message"]["content"],
            "Hello from mock"
        );
        assert_eq!(
            fake.last_url.lock().unwrap().as_str(),
            "http://127.0.0.1:9/v1/chat/completions"
        );
        // Bare model reaches the upstream; bearer auth is sent.
        assert_eq!(fake.last_body.lock().unwrap()["model"], "gpt-4o");
        assert!(
            fake.last_headers
                .lock()
                .unwrap()
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "Bearer test-key"),
            "auth header: {:?}",
            fake.last_headers.lock().unwrap()
        );
    }

    #[test]
    fn post_chat_stream_returns_raw_sse_text() {
        let fake = FakeUpstream::new(
            200,
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\ndata: [DONE]\n\n",
        );
        let out = block_on(post_chat(
            json!({"model": "m", "messages": [{"role": "user", "content": "hi"}], "stream": true}),
            &config(),
            &fake,
        ))
        .unwrap();
        assert_eq!(out["status"], 200);
        assert_eq!(
            out["body"].as_str().unwrap(),
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\ndata: [DONE]\n\n"
        );
    }

    #[test]
    fn post_chat_upstream_error_passthrough() {
        let fake = FakeUpstream::new(401, r#"{"error":{"message":"bad key","type":"auth"}}"#);
        let out = block_on(post_chat(
            json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]}),
            &config(),
            &fake,
        ))
        .unwrap();
        assert_eq!(out["status"], 401);
        assert_eq!(out["body"]["error"]["message"], "bad key");
    }

    #[test]
    fn post_chat_deeply_nested_upstream_rejected_not_crash() {
        // Hostile upstream: nesting past MAX_JSON_DEPTH must take the
        // existing non-JSON branch, never recurse in serde_json.
        let deep = format!(
            "{{\"choices\":{}}}",
            "[".repeat(100_000) + &"]".repeat(100_000)
        );
        let fake = FakeUpstream::new(200, &deep);
        assert_eq!(
            block_on(post_chat(
                json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]}),
                &config(),
                &fake,
            ))
            .unwrap_err(),
            "Upstream returned a non-JSON response"
        );
        // Deep error-status body keeps the error-text passthrough shape.
        let fake = FakeUpstream::new(500, &deep);
        let out = block_on(post_chat(
            json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]}),
            &config(),
            &fake,
        ))
        .unwrap();
        assert_eq!(out["status"], 500);
        assert_eq!(out["body"]["error"].as_str().unwrap(), deep);
    }

    #[test]
    fn post_chat_validation_errors() {
        let fake = FakeUpstream::new(200, "{}");
        assert_eq!(
            block_on(post_chat(json!({}), &config(), &fake)).unwrap_err(),
            "Model is required"
        );
        assert_eq!(
            block_on(post_chat(json!({"model": "m"}), &config(), &fake)).unwrap_err(),
            "messages is required"
        );
    }

    #[test]
    fn post_responses_success() {
        let fake = FakeUpstream::new(
            200,
            r#"{"id":"resp-mock","object":"response","output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}]}"#,
        );
        let out = block_on(post_responses(
            json!({"model": "mock/gpt-4o", "input": "hi"}),
            &config(),
            &fake,
        ))
        .unwrap();
        assert_eq!(out["status"], 200);
        assert_eq!(out["body"]["id"], "resp-mock");
        assert_eq!(
            fake.last_url.lock().unwrap().as_str(),
            "http://127.0.0.1:9/v1/responses"
        );
        assert_eq!(fake.last_body.lock().unwrap()["model"], "gpt-4o");
    }

    #[test]
    fn post_videos_edits_success() {
        let fake = FakeUpstream::new(200, r#"{"id":"vid-mock","status":"queued"}"#);
        let out = block_on(post_videos_edits(
            json!({"model": "mock/sora", "prompt": "a cat"}),
            &config(),
            &fake,
        ))
        .unwrap();
        assert_eq!(out["status"], 200);
        assert_eq!(out["body"]["status"], "queued");
        assert_eq!(
            fake.last_url.lock().unwrap().as_str(),
            "http://127.0.0.1:9/v1/videos/edits"
        );
    }

    #[test]
    fn options_cores_still_ok() {
        assert_eq!(block_on(options_chat()).unwrap()["status"], 200);
        assert_eq!(block_on(options_responses()).unwrap()["status"], 200);
        assert_eq!(block_on(options_videos_edits()).unwrap()["status"], 200);
    }
}
