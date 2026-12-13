//! Helpers ported from
//! `src/app/api/v1beta/models/[...path]/route.js` (path/action parsing
//! `:54-84`, native-model normalization `:138`, the model-id pattern
//! `:17`, `convertGeminiToInternal` `:380`, `transformOpenAISSEToGeminiSSE`
//! `:433`, `convertOpenAIResponseToGemini` `:529`, Gemini-native TTS
//! detection `:153-167`). The server route (`v1_extra_routes::
//! v1beta_models_post`) wires these to the chat pipeline; this core
//! also offers [`post_with_upstream`] against an injected transport
//! for the direct-to-Gemini leg (incl. `:streamGenerateContent`).

use serde_json::{Map, Value, json};

/// `GEMINI_NATIVE_BASE_URL` (`route.js:15`).
pub const GEMINI_NATIVE_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/models";

/// `GEMINI_NATIVE_MODEL_PATTERN` (`route.js:17`):
/// `/^[a-zA-Z0-9_.:-]+$/`.
pub fn is_valid_native_model(model_id: &str) -> bool {
    !model_id.is_empty()
        && model_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

/// Resolves `{ provider, model, action }` from the path segments
/// (`route.js:64-84`): with ≥2 segments the model is
/// `` `${provider}/${modelName}` ``; the action is
/// `":streamGenerateContent"` when the model-action segment contains
/// it, else `":generateContent"`; both suffixes are stripped from the
/// model name (first occurrence each, in that order).
pub fn parse_path(path: &[String]) -> (String, String, bool) {
    let (provider, model_action) = if path.len() >= 2 {
        (Some(path[0].clone()), path[1].clone())
    } else {
        (None, path.first().cloned().unwrap_or_default())
    };
    let stream = model_action.contains(":streamGenerateContent");
    let action = if stream {
        ":streamGenerateContent"
    } else {
        ":generateContent"
    };
    let model_name = model_action
        .replacen(":streamGenerateContent", "", 1)
        .replacen(":generateContent", "", 1);
    let model = match provider {
        Some(p) => format!("{p}/{model_name}"),
        None => model_name,
    };
    (model, action.to_string(), stream)
}

/// `normalizeGeminiNativeModel` (`route.js:138-142`): strips a leading
/// `models/` then a leading `gemini/` prefix.
pub fn normalize_native_model(model: &str) -> String {
    let step = model.strip_prefix("models/").unwrap_or(model);
    step.strip_prefix("gemini/").unwrap_or(step).to_string()
}

/// `FINISH_REASON_MAP` (`route.js:413-418`); unknown finish reasons
/// map to `"STOP"` (call sites at `route.js:487,563`).
pub fn finish_reason(finish: Option<&str>) -> &'static str {
    match finish {
        Some("stop") | Some("tool_calls") => "STOP",
        Some("length") => "MAX_TOKENS",
        Some("content_filter") => "SAFETY",
        _ => "STOP",
    }
}

fn truthy_str(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

/// The `{ text, thought? }` parts list from a message-ish value
/// (`route.js:557-561`): a truthy `reasoning_content` first (with
/// `thought: true`), then the content (missing → `""`).
pub fn message_parts(message: &Value, content_key: &str) -> Vec<Value> {
    let mut parts = Vec::new();
    if let Some(rc) = message.get("reasoning_content").and_then(truthy_str) {
        parts.push(json!({ "text": rc, "thought": true }));
    }
    let content = message
        .get(content_key)
        .and_then(Value::as_str)
        .unwrap_or_default();
    parts.push(json!({ "text": content }));
    parts
}

fn usage_metadata(usage: &Value) -> Map<String, Value> {
    let num = |k: &str| usage.get(k).and_then(Value::as_i64).unwrap_or(0);
    let mut m = Map::new();
    m.insert("promptTokenCount".into(), json!(num("prompt_tokens")));
    m.insert(
        "candidatesTokenCount".into(),
        json!(num("completion_tokens")),
    );
    m.insert("totalTokenCount".into(), json!(num("total_tokens")));
    if let Some(rt) = usage
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        && !matches!(rt, Value::Null | Value::Bool(false))
    {
        m.insert("thoughtsTokenCount".into(), rt.clone());
    }
    m
}

/// `convertOpenAIResponseToGemini` shaping (`route.js:565-586`):
/// `{ candidates: [{ content: { role: "model", parts }, finishReason,
/// index: 0 }], modelVersion }` plus `usageMetadata` when the body
/// carries `usage`.
pub fn gemini_response(body: &Value, model: &str) -> Value {
    let choice = body
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first());
    let (parts, finish) = match choice {
        Some(ch) => {
            let message = ch.get("message").cloned().unwrap_or(Value::Null);
            let p = message_parts(&message, "content");
            let f = ch
                .get("finish_reason")
                .and_then(Value::as_str)
                .map(|fr| finish_reason(Some(fr)))
                .unwrap_or("STOP");
            (p, f)
        }
        None => (vec![json!({ "text": "" })], "STOP"),
    };
    let mut out = json!({
        "candidates": [{
            "content": { "role": "model", "parts": parts },
            "finishReason": finish,
            "index": 0,
        }],
        "modelVersion": body.get("model").and_then(truthy_str).unwrap_or(model),
    });
    if let Some(usage) = body.get("usage")
        && !matches!(usage, Value::Null)
    {
        out["usageMetadata"] = Value::Object(usage_metadata(usage));
    }
    out
}

/// CORS headers (`route.js` OPTIONS).
pub fn cors_headers() -> Value {
    json!({
        "Access-Control-Allow-Origin": "*",
        "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
        "Access-Control-Allow-Headers": "*",
    })
}

/// OPTIONS handler — Response with CORS headers.
pub async fn options() -> Result<Value, String> {
    Ok(json!({"status": 200, "headers": cors_headers()}))
}

/// Non-streaming Gemini-native POST via the injected upstream.
///
/// The oracle route (`route.js`) has two legs: a Gemini-native body
/// (`contents`/`systemInstruction`) is forwarded as-is to
/// `{GEMINI_NATIVE_BASE_URL}/models/{modelId}{action}` with
/// `x-goog-api-key` (`forwardGeminiNativeRequest`); an OpenAI-shaped
/// body goes through the chat pipeline and the response is converted
/// with `convertOpenAIResponseToGemini` ([`gemini_response`]). This
/// core implements the direct legs without the pipeline detour: the
/// OpenAI leg translates with `openai_to_gemini_request` and posts
/// straight to Gemini, and the upstream Gemini response is returned
/// as-is in both legs (Gemini shape — the same shape the oracle's
/// pipeline leg produces after conversion). The pipeline leg itself
/// (OpenAI request → `v1_post_chat` → [`gemini_response`]) belongs in
/// the server, not this core. Streaming (`:streamGenerateContent`)
/// is an explicit error — the OpenAI↔Gemini SSE transform
/// (`transformOpenAISSEToGeminiSSE`) is not wired in this core.
/// `config.base_url` overrides `GEMINI_NATIVE_BASE_URL` (tests);
/// `config.api_key` is sent as `x-goog-api-key`.
pub async fn post_with_upstream<U: crate::v1_messages::UpstreamTransport>(
    request: Value,
    path: &[String],
    config: &crate::v1_messages::UpstreamConfig,
    transport: &U,
) -> Result<Value, String> {
    let (model, action, stream) = parse_path(path);
    let model_id = normalize_native_model(&model);
    if !is_valid_native_model(&model_id) {
        return Err("Invalid model".to_string());
    }
    let base = if config.base_url.trim().is_empty() {
        GEMINI_NATIVE_BASE_URL.to_string()
    } else {
        config.base_url.trim().trim_end_matches('/').to_string()
    };
    let url = format!("{base}/{model_id}{action}");
    let mut headers: Vec<(&str, &str)> = vec![("Content-Type", "application/json")];
    let api_key;
    if !config.api_key.trim().is_empty() {
        api_key = config.api_key.trim().to_string();
        headers.push(("x-goog-api-key", api_key.as_str()));
    }
    let is_gemini_native =
        request.get("contents").is_some() || request.get("systemInstruction").is_some();
    let gemini_body = if is_gemini_native {
        // Forward the native body as-is (oracle `forwardGeminiNativeRequest`).
        request.clone()
    } else {
        // OpenAI-shaped body → Gemini generateContent request.
        openproxy_translate::gemini::openai_to_gemini_request::openai_to_gemini_request(
            &json!(model_id),
            &request,
            &json!(false),
            &json!({}),
            &json!({}),
        )
        .map_err(|e| format!("OpenAI→Gemini request translation failed: {e}"))?
    };
    let resp = transport.post_json(&url, &headers, &gemini_body).await?;
    if stream && (200..300).contains(&resp.status) {
        // Gemini SSE passes through; OpenAI SSE is translated
        // (oracle `transformOpenAISSEToGeminiSSE`, route.js:433).
        let body = if resp.body.contains("\"candidates\"") {
            resp.body.clone()
        } else {
            transform_openai_sse_to_gemini_sse(&resp.body, &model)
        };
        return Ok(json!({
            "status": resp.status,
            "headers": {"Content-Type": "text/event-stream", "Cache-Control": "no-cache",
                        "Access-Control-Allow-Origin": "*"},
            "body": body,
        }));
    }
    let payload: Value = match serde_json::from_str(&resp.body) {
        Ok(v) => v,
        Err(_) => {
            if (200..300).contains(&resp.status) {
                return Err("Upstream returned a non-JSON response".to_string());
            }
            json!({"error": resp.body})
        }
    };
    // Both legs return the upstream Gemini response as-is (Gemini shape).
    Ok(json!({
        "status": resp.status,
        "headers": cors_headers(),
        "body": payload,
    }))
}

/// POST handler — upstream translator/auth/streaming/fetch not wired.
/// Use [`post_with_upstream`] with an injected transport.
pub async fn post(request: Value, arg1: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = (&request, &arg1, stdout);
    Err(
        "upstream Gemini fetch not wired without an injected transport: use post_with_upstream"
            .to_string(),
    )
}

// ---------------------------------------------------------------------------
// convertGeminiToInternal (route.js:380-411) + SSE transform (:433-527)
// ---------------------------------------------------------------------------

/// `convertGeminiToInternal`: Gemini `contents`/`systemInstruction` ->
/// OpenAI `{model, messages, stream, max_tokens, temperature, top_p}`.
/// Text parts only, exactly as the oracle (non-text parts contribute
/// empty strings to the `\n` join).
pub fn convert_gemini_to_internal(gemini: &Value, model: &str, stream: bool) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    if let Some(si) = gemini.get("systemInstruction") {
        let text = si
            .get("parts")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .map(|p| p.get("text").and_then(Value::as_str).unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        if !text.is_empty() {
            messages.push(json!({"role": "system", "content": text}));
        }
    }
    if let Some(contents) = gemini.get("contents").and_then(Value::as_array) {
        for content in contents {
            let role = if content.get("role").and_then(Value::as_str) == Some("model") {
                "assistant"
            } else {
                "user"
            };
            let text = content
                .get("parts")
                .and_then(Value::as_array)
                .map(|parts| {
                    parts
                        .iter()
                        .map(|p| p.get("text").and_then(Value::as_str).unwrap_or(""))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            messages.push(json!({"role": role, "content": text}));
        }
    }
    let gc = gemini
        .get("generationConfig")
        .cloned()
        .unwrap_or(Value::Null);
    let mut out = json!({"model": model, "messages": messages, "stream": stream});
    if let Some(v) = gc.get("maxOutputTokens") {
        out["max_tokens"] = v.clone();
    }
    if let Some(v) = gc.get("temperature") {
        out["temperature"] = v.clone();
    }
    if let Some(v) = gc.get("topP") {
        out["top_p"] = v.clone();
    }
    out
}

/// `hasAudioResponseModality` (`route.js:153-157`).
pub fn has_audio_response_modality(body: &Value) -> bool {
    body.get("generationConfig")
        .and_then(|g| g.get("responseModalities"))
        .and_then(Value::as_array)
        .is_some_and(|ms| {
            ms.iter()
                .any(|m| m.as_str().is_some_and(|s| s.eq_ignore_ascii_case("AUDIO")))
        })
}

/// Exact Gemini TTS model ids (`getGeminiTtsModelIds`, route.js:146-152:
/// `PROVIDER_MODELS.gemini` kind=tts ∪ `gemini-tts-models`; registry
/// `open-sse/providers/registry/gemini.js:63-65`).
pub const GEMINI_TTS_MODEL_IDS: &[&str] = &[
    "gemini-3.1-flash-tts-preview",
    "gemini-2.5-flash-preview-tts",
    "gemini-2.5-pro-preview-tts",
];

/// `GEMINI_NATIVE_TTS_FETCH_TIMEOUT_MS` (runtimeConfig.js:114, env
/// overridable in the oracle; default 45s).
pub const GEMINI_NATIVE_TTS_TIMEOUT_MS: u64 = 45_000;

/// Why a request takes the Gemini-native TTS path (for logging/tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeTtsReason {
    /// `generationConfig.responseModalities` contains `AUDIO`.
    AudioModality,
    /// Model id is a known Gemini TTS model.
    TtsModel,
    /// Not a native TTS request: chat pipeline.
    NotTts,
}

/// Classify a v1beta request (`isGeminiNativeTtsRequest`,
/// route.js:159-167). A non-gemini provider prefix never forwards
/// natively — even with AUDIO modality or a TTS-looking id
/// (`openai/gpt-4o-tts` stays on the chat pipeline). The previous
/// `-tts`/`tts-` substring heuristic over-matched (bare `tts-1`,
/// `gemini-foo-tts` forwarded to Google and errored); the oracle
/// checks the exact registry id set, with AUDIO modality as the
/// format signal for unlisted/future TTS models.
pub fn classify_native_tts_request(model: &str, body: &Value) -> NativeTtsReason {
    if model.contains('/') && !model.starts_with("gemini/") && !model.starts_with("models/") {
        return NativeTtsReason::NotTts;
    }
    if has_audio_response_modality(body) {
        return NativeTtsReason::AudioModality;
    }
    let model_id = normalize_native_model(model);
    if GEMINI_TTS_MODEL_IDS.contains(&model_id.as_str()) {
        return NativeTtsReason::TtsModel;
    }
    NativeTtsReason::NotTts
}

/// `isGeminiNativeTtsRequest` (`route.js:159-167`).
pub fn is_gemini_native_tts_request(model: &str, body: &Value) -> bool {
    classify_native_tts_request(model, body) != NativeTtsReason::NotTts
}

/// Whether a failed native-TTS attempt should fall back to the next
/// gemini account (`forwardGeminiNativeRequest` loop, route.js:262-373:
/// `markAccountUnavailable(...).shouldFallback`, i.e.
/// `checkFallbackError`'s credential-fault verdict — request-scoped
/// 4xx do NOT rotate accounts). Returns `(should_fallback, cooldown_ms)`.
pub fn native_tts_fallback_decision(status: u16, error_text: &str) -> (bool, f64) {
    let d = openproxy_usage::account::check_fallback_error(
        status as f64,
        error_text,
        0.0,
        Some("gemini"),
    );
    (d.should_fallback, d.cooldown_ms)
}

/// `buildGeminiNativeAuthHeaders` (route.js:196-200): apiKey wins
/// (`x-goog-api-key`), else Bearer access token, else `None`
/// (→ 404 "No Gemini API key configured").
pub fn native_tts_auth_header(api_key: &str, access_token: &str) -> Option<(&'static str, String)> {
    if !api_key.is_empty() {
        Some(("x-goog-api-key", api_key.to_string()))
    } else if !access_token.is_empty() {
        Some(("Authorization", format!("Bearer {access_token}")))
    } else {
        None
    }
}

/// `buildGeminiNativeUrl` (route.js:169-179): `{base}/{modelId}{action}`
/// with the client's query params forwarded in order (duplicates kept)
/// except `key` (the client's key must never reach Google; the
/// connection credential rides in the header instead).
pub fn build_native_url(
    base: &str,
    model: &str,
    action: &str,
    query: &[(String, String)],
) -> String {
    let mut url = format!(
        "{}/{}{}",
        base.trim_end_matches('/'),
        normalize_native_model(model),
        action
    );
    let forwarded: Vec<String> = query
        .iter()
        .filter(|(k, _)| k != "key")
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect();
    if !forwarded.is_empty() {
        url = format!("{url}?{}", forwarded.join("&"));
    }
    url
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// One OpenAI chunk -> Gemini SSE chunk (`route.js:465-518`), or
/// `None` for role-only/empty deltas with no finish signal.
pub fn openai_chunk_to_gemini_chunk(chunk: &Value, model: &str) -> Option<Value> {
    let choice = chunk.get("choices").and_then(Value::as_array)?.first()?;
    let delta = choice.get("delta").cloned().unwrap_or(Value::Null);
    let mut parts: Vec<Value> = Vec::new();
    if let Some(rc) = delta.get("reasoning_content").and_then(truthy_str) {
        parts.push(json!({"text": rc, "thought": true}));
    }
    if let Some(c) = delta.get("content").and_then(truthy_str) {
        parts.push(json!({"text": c}));
    }
    let finish = choice.get("finish_reason").and_then(truthy_str);
    if parts.is_empty() && finish.is_none() {
        return None;
    }
    if parts.is_empty() {
        parts.push(json!({"text": ""}));
    }
    let mut candidate = json!({
        "content": {"role": "model", "parts": parts},
        "index": 0,
    });
    if let Some(f) = finish {
        candidate["finishReason"] = json!(finish_reason(Some(f)));
    }
    let mut out = json!({"candidates": [candidate]});
    if finish.is_some()
        && let Some(usage) = chunk.get("usage").filter(|u| !u.is_null())
    {
        out["usageMetadata"] = Value::Object(usage_metadata(usage));
        out["modelVersion"] = json!(chunk.get("model").and_then(truthy_str).unwrap_or(model));
    }
    Some(out)
}

/// `transformOpenAISSEToGeminiSSE` over a whole body: `data:` lines,
/// `[DONE]` dropped, `\r\n\r\n` framing, no sentinel (stream close
/// ends it). The server uses the same per-chunk fn incrementally.
pub fn transform_openai_sse_to_gemini_sse(body: &str, model: &str) -> String {
    let mut out = String::new();
    for line in body.lines() {
        let Some(data) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if let Some(g) = openai_chunk_to_gemini_chunk(&chunk, model) {
            out.push_str(&format!("data: {g}\r\n\r\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_response_shapes_openai_body() {
        let openai = json!({
            "model": "gemini-2.0-flash",
            "choices": [{
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop",
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3},
        });
        let out = gemini_response(&openai, "gemini-2.0-flash");
        assert_eq!(out["candidates"][0]["content"]["role"], "model");
        assert_eq!(out["candidates"][0]["content"]["parts"][0]["text"], "hi");
        assert_eq!(out["candidates"][0]["finishReason"], "STOP");
        assert_eq!(out["usageMetadata"]["promptTokenCount"], 1);
        assert_eq!(out["usageMetadata"]["totalTokenCount"], 3);
        assert_eq!(out["modelVersion"], "gemini-2.0-flash");
    }

    #[test]
    fn openai_request_translates_to_gemini() {
        let body = openproxy_translate::gemini::openai_to_gemini_request::openai_to_gemini_request(
            &json!("gemini-2.0-flash"),
            &json!({
                "model": "gemini-2.0-flash",
                "messages": [{"role": "user", "content": "hi"}],
            }),
            &json!(false),
            &json!({}),
            &json!({}),
        )
        .unwrap();
        assert!(body.get("contents").is_some(), "gemini body: {body}");
    }

    #[test]
    fn parse_path_forms() {
        assert_eq!(
            parse_path(&["gemini-2.0-flash:generateContent".into()]),
            ("gemini-2.0-flash".into(), ":generateContent".into(), false)
        );
        assert_eq!(
            parse_path(&["openai".into(), "gpt-4o:streamGenerateContent".into()]),
            (
                "openai/gpt-4o".into(),
                ":streamGenerateContent".into(),
                true
            )
        );
        assert_eq!(
            parse_path(&["models".into(), "gemini-x:generateContent".into()]).0,
            "models/gemini-x"
        );
    }

    #[test]
    fn gemini_to_internal_and_sse_transform() {
        let internal = convert_gemini_to_internal(
            &json!({
                "systemInstruction": {"parts": [{"text": "be nice"}]},
                "contents": [
                    {"role": "user", "parts": [{"text": "hi"}]},
                    {"role": "model", "parts": [{"text": "hello"}]},
                ],
                "generationConfig": {"maxOutputTokens": 64, "temperature": 0.5, "topP": 0.9},
            }),
            "gemini/gemini-2.0-flash",
            true,
        );
        assert_eq!(internal["messages"][0]["role"], "system");
        assert_eq!(internal["messages"][2]["role"], "assistant");
        assert_eq!(internal["max_tokens"], 64);
        assert_eq!(internal["stream"], true);

        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}]}\n\n",
            "data: {\"model\":\"m\",\"choices\":[{\"delta\":{\"content\":\"Hi\"},\"finish_reason\":null}]}\n\n",
            "data: {\"model\":\"m\",\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":2,\"total_tokens\":3}}\n\n",
            "data: [DONE]\n\n",
        );
        let out = transform_openai_sse_to_gemini_sse(sse, "m");
        assert!(out.contains("\"text\":\"Hi\""), "{out}");
        assert!(out.contains("\"finishReason\":\"MAX_TOKENS\""), "{out}");
        assert!(out.contains("\"totalTokenCount\":3"), "{out}");
        assert!(!out.contains("[DONE]"));
        assert_eq!(out.matches("data: ").count(), 2, "{out}");
    }

    #[test]
    fn tts_detection() {
        // Exact registry ids, bare / gemini/ / models/ forms.
        for id in GEMINI_TTS_MODEL_IDS {
            assert!(is_gemini_native_tts_request(id, &json!({})), "{id}");
            assert!(is_gemini_native_tts_request(
                &format!("gemini/{id}"),
                &json!({})
            ));
            assert!(is_gemini_native_tts_request(
                &format!("models/{id}"),
                &json!({})
            ));
            assert_eq!(
                classify_native_tts_request(id, &json!({})),
                NativeTtsReason::TtsModel
            );
        }
        // AUDIO modality is the format signal (case-insensitive,
        // mixed with TEXT), even for unlisted models.
        assert_eq!(
            classify_native_tts_request(
                "gemini-2.0-flash",
                &json!({"generationConfig": {"responseModalities": ["TEXT", "audio"]}})
            ),
            NativeTtsReason::AudioModality
        );
        // Non-gemini prefix never forwards natively, modality or not.
        assert!(!is_gemini_native_tts_request(
            "openai/gpt-4o-tts",
            &json!({"generationConfig": {"responseModalities": ["AUDIO"]}})
        ));
        // Substring heuristic regressions: not Gemini TTS models.
        assert!(!is_gemini_native_tts_request("tts-1", &json!({})));
        assert!(!is_gemini_native_tts_request("gemini-foo-tts", &json!({})));
        assert!(!is_gemini_native_tts_request(
            "gemini-2.0-flash",
            &json!({"generationConfig": {"responseModalities": ["TEXT"]}})
        ));
        assert!(!is_gemini_native_tts_request(
            "gemini-2.0-flash",
            &json!({})
        ));
    }

    #[test]
    fn tts_fallback_decision_and_url() {
        // Credential-fault statuses rotate accounts; request-scoped
        // 400 does not (oracle markAccountUnavailable).
        assert!(native_tts_fallback_decision(429, "quota").0);
        assert!(native_tts_fallback_decision(401, "bad key").0);
        assert!(native_tts_fallback_decision(502, "fetch failed").0);
        assert!(!native_tts_fallback_decision(400, "invalid argument").0);
        // Auth header precedence.
        assert_eq!(
            native_tts_auth_header("k", "t"),
            Some(("x-goog-api-key", "k".to_string()))
        );
        assert_eq!(
            native_tts_auth_header("", "t"),
            Some(("Authorization", "Bearer t".to_string()))
        );
        assert_eq!(native_tts_auth_header("", ""), None);
        // URL: key dropped, order/duplicates kept, values encoded.
        let url = build_native_url(
            "https://generativelanguage.googleapis.com/v1beta/models/",
            "gemini/gemini-2.5-flash-preview-tts",
            ":generateContent",
            &[
                ("key".into(), "secret".into()),
                ("alt".into(), "sse".into()),
                ("alt".into(), "json".into()),
                ("q".into(), "a b".into()),
            ],
        );
        assert_eq!(
            url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash-preview-tts:generateContent?alt=sse&alt=json&q=a%20b"
        );
    }
}
