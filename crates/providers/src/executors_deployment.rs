#![forbid(unsafe_code)]

//! Executor support for the five LLM providers the OpenProxy UI catalog
//! (`web/src/shared/constants/providers.ts:231-240`) lists but the 9Router
//! oracle does not carry: there is no `registry/{modal,nlpcloud,
//! completions,enally,predibase}.js` under
//! `js/9router/open-sse/providers/registry/` and no executor for them in
//! `js/9router/open-sse/executors/index.js:38-92`, so this module is an
//! OpenProxy extension, not an oracle port. `executors_index` stays
//! oracle-faithful and does not list them as specialized.
//!
//! Wire shapes (verified 2026-12-12 against vendor pages/docs, mocked
//! tests only — no live credential verification):
//! - `completions`: OpenAI-compatible, `POST
//!   https://completions.me/api/v1/chat/completions`, Bearer key
//!   (vendor homepage documents `base_url="https://completions.me/api/v1"`).
//! - `modal`: no shared endpoint. A Modal deployment is a per-user
//!   `https://<workspace>--<app>.modal.run` host serving an
//!   OpenAI-compatible `/v1/chat/completions` (Modal vLLM example); the
//!   connection must carry `providerSpecificData.baseUrl` (and optionally
//!   `providerSpecificData.model`), mirroring the Azure per-connection
//!   pattern (`js/9router/open-sse/executors/azure.js:8-23`, registry
//!   `baseUrl: ""`).
//! - `predibase`: per-deployment LoRAX endpoint
//!   `https://api.app.predibase.com/v1/llms/{deployment}` (lorax-client
//!   docs) serving OpenAI-compatible chat under `/v1/chat/completions`,
//!   Bearer key; the `model` field carries the adapter id. Connection
//!   config: `providerSpecificData.deployment` or an explicit
//!   `providerSpecificData.baseUrl`.
//! - `nlpcloud`: proprietary chatbot API, `POST
//!   https://api.nlpcloud.io/v1/gpu/{model}/chatbot`,
//!   `Authorization: Token <key>`, body `{text, context, history}` where
//!   history entries are `{input, response}` pairs, reply `{response}`
//!   (official nlpcloud clients). No streaming/tool support upstream.
//! - `enally`: proprietary action API, `POST
//!   https://enally.in/enallyai/api-backend.php`, `X-API-Key` header plus
//!   a whitelisted `Origin`, body `{action: "chat", messages}` (vendor
//!   homepage demo). Connection config: `providerSpecificData.origin`
//!   (or `domain`). The reply shape is not documented; translation
//!   accepts an OpenAI-shaped reply or a plain text field and errors on
//!   anything else instead of inventing content.
//!
//! Audio (re-verified 2026-12-12, evidence in
//! `docs/migration/deployment-audio-evidence.md`): only `nlpcloud`
//! has a vendor audio API — speech synthesis
//! (`POST /v1/gpu/{model}/speech-synthesis`, model `speech-t5`,
//! voices `woman`/`man`) and ASR (`POST /v1/gpu/{model}/asr`, model
//! `whisper`, `url` or base64 `encoded_file`, optional
//! `input_language`), per the vendor playground and official
//! clients. The other four are chat-only: no oracle registry entry,
//! no catalog `tts`/`stt` serviceKinds, and no vendor audio endpoint
//! (modal/predibase are per-deployment LLM serving; a user-deployed
//! OpenAI-compatible audio server belongs on an
//! `openai-compatible-*` node or `selfhosted-tts`/`selfhosted-stt`,
//! not derived from the chat deployment URL).

use serde_json::{Map, Value, json};

/// Providers handled by this module.
pub const DEPLOYMENT_PROVIDERS: &[&str] =
    &["completions", "enally", "modal", "nlpcloud", "predibase"];

/// A fully-resolved upstream chat request (transport is the caller's job).
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequestPlan {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
    /// True when the upstream cannot stream and the caller must not ask
    /// it to (nlpcloud/enally); the plan body already drops `stream`.
    pub force_non_stream: bool,
}

fn psd<'a>(credentials: &'a Value, key: &str) -> Option<&'a str> {
    credentials
        .get("providerSpecificData")
        .and_then(|p| p.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn api_key(credentials: &Value) -> Option<&str> {
    ["apiKey", "accessToken"]
        .iter()
        .find_map(|k| credentials.get(k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Join an OpenAI-compatible base (host, `.../v1`, or full chat URL) to
/// the chat-completions path, same normalization the server applies to
/// `openai-compatible-*` nodes.
fn openai_chat_url(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}/chat/completions")
    } else {
        format!("{base}/v1/chat/completions")
    }
}

fn bearer_headers(credentials: &Value) -> Vec<(String, String)> {
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    if let Some(key) = api_key(credentials) {
        headers.push(("Authorization".to_string(), format!("Bearer {key}")));
    }
    headers
}

fn openai_body(model: &str, body: &Value) -> Value {
    let mut out = match body {
        Value::Object(m) => m.clone(),
        _ => Map::new(),
    };
    out.insert("model".to_string(), Value::String(model.to_string()));
    Value::Object(out)
}

fn message_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// Build the upstream request for one of [`DEPLOYMENT_PROVIDERS`].
/// `body` is the client OpenAI-shaped chat body; `credentials` is the
/// stored connection (`apiKey`/`accessToken` + `providerSpecificData`).
pub fn build_chat_request(
    provider: &str,
    model: &str,
    body: &Value,
    credentials: &Value,
) -> Result<ChatRequestPlan, String> {
    match provider {
        "completions" => Ok(ChatRequestPlan {
            url: psd(credentials, "baseUrl")
                .map(openai_chat_url)
                .unwrap_or_else(|| "https://completions.me/api/v1/chat/completions".to_string()),
            headers: bearer_headers(credentials),
            body: openai_body(model, body),
            force_non_stream: false,
        }),
        "modal" => {
            let base = psd(credentials, "baseUrl").ok_or_else(|| {
                "Provider 'modal' requires providerSpecificData.baseUrl \
                 (your deployment's https://<workspace>--<app>.modal.run URL); \
                 Modal has no shared endpoint."
                    .to_string()
            })?;
            let effective_model = psd(credentials, "model").unwrap_or(model);
            Ok(ChatRequestPlan {
                url: openai_chat_url(base),
                headers: bearer_headers(credentials),
                body: openai_body(effective_model, body),
                force_non_stream: false,
            })
        }
        "predibase" => {
            let base = match psd(credentials, "baseUrl") {
                Some(b) => b.to_string(),
                None => {
                    let deployment = psd(credentials, "deployment").ok_or_else(|| {
                        "Provider 'predibase' requires providerSpecificData.deployment \
                         (or providerSpecificData.baseUrl); inference is per-deployment."
                            .to_string()
                    })?;
                    format!("https://api.app.predibase.com/v1/llms/{deployment}")
                }
            };
            Ok(ChatRequestPlan {
                url: openai_chat_url(&base),
                headers: bearer_headers(credentials),
                body: openai_body(model, body),
                force_non_stream: false,
            })
        }
        "nlpcloud" => {
            let key = api_key(credentials)
                .ok_or_else(|| "Provider 'nlpcloud' requires an API key.".to_string())?;
            let host = psd(credentials, "baseUrl")
                .map(|b| b.trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://api.nlpcloud.io".to_string());
            let messages = body
                .get("messages")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut context = String::new();
            let mut history: Vec<Value> = Vec::new();
            let mut pending_input: Option<String> = None;
            let mut text = String::new();
            for msg in &messages {
                let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
                let content = message_text(msg.get("content"));
                match role {
                    "system" | "developer" => {
                        if !context.is_empty() {
                            context.push('\n');
                        }
                        context.push_str(&content);
                    }
                    "user" => {
                        if let Some(prev) = pending_input.take() {
                            history.push(json!({"input": prev, "response": ""}));
                        }
                        pending_input = Some(content);
                    }
                    "assistant" => {
                        let input = pending_input.take().unwrap_or_default();
                        history.push(json!({"input": input, "response": content}));
                    }
                    _ => {}
                }
            }
            if let Some(last) = pending_input {
                text = last;
            }
            if text.is_empty() {
                return Err("Provider 'nlpcloud' requires a final user message.".to_string());
            }
            Ok(ChatRequestPlan {
                url: format!("{host}/v1/gpu/{model}/chatbot"),
                headers: vec![
                    ("Content-Type".to_string(), "application/json".to_string()),
                    ("Authorization".to_string(), format!("Token {key}")),
                ],
                body: json!({"text": text, "context": context, "history": history}),
                force_non_stream: true,
            })
        }
        "enally" => {
            let key = api_key(credentials)
                .ok_or_else(|| "Provider 'enally' requires an API key.".to_string())?;
            let origin = psd(credentials, "origin")
                .or_else(|| psd(credentials, "domain"))
                .ok_or_else(|| {
                    "Provider 'enally' requires providerSpecificData.origin \
                     (the whitelisted domain registered for the API key)."
                        .to_string()
                })?;
            let origin = if origin.starts_with("http://") || origin.starts_with("https://") {
                origin.to_string()
            } else {
                format!("https://{origin}")
            };
            let messages = body.get("messages").cloned().unwrap_or_else(|| json!([]));
            Ok(ChatRequestPlan {
                url: psd(credentials, "baseUrl")
                    .map(str::to_string)
                    .unwrap_or_else(|| "https://enally.in/enallyai/api-backend.php".to_string()),
                headers: vec![
                    ("Content-Type".to_string(), "application/json".to_string()),
                    ("X-API-Key".to_string(), key.to_string()),
                    ("Origin".to_string(), origin),
                ],
                body: json!({"action": "chat", "messages": messages}),
                force_non_stream: true,
            })
        }
        other => Err(format!(
            "Provider '{other}' is not a deployment-configured provider."
        )),
    }
}

fn openai_completion(model: &str, content: &str) -> Value {
    json!({
        "id": "chatcmpl-deployment",
        "object": "chat.completion",
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop"
        }]
    })
}

/// Translate an upstream reply to OpenAI chat-completion shape.
/// OpenAI-compatible providers pass through untouched; nlpcloud's
/// `{response}` and enally's text-field replies are wrapped; unknown
/// shapes error rather than fabricate a completion.
pub fn translate_chat_response(
    provider: &str,
    model: &str,
    payload: &Value,
) -> Result<Value, String> {
    match provider {
        "completions" | "modal" | "predibase" => Ok(payload.clone()),
        "nlpcloud" => payload
            .get("response")
            .and_then(Value::as_str)
            .map(|text| openai_completion(model, text))
            .ok_or_else(|| "nlpcloud reply has no string 'response' field.".to_string()),
        "enally" => translate_enally_response(model, payload),
        other => Err(format!(
            "Provider '{other}' is not a deployment-configured provider."
        )),
    }
}

/// Enally reply translation. The upstream shape is undocumented
/// (vendor homepage demo only), so parse defensively across the
/// plausible envelopes a PHP action API returns, but never fake
/// success: error envelopes, empty/non-string content, and
/// unrecognized shapes are `Err`, not an invented completion.
///
/// Accepted, in order:
/// - error first: `{error: "…"|{message}}`, `{success:false,…}`,
///   `{status:"error"|"failed",…}` -> `Err` with the upstream text.
/// - OpenAI shape: `{choices:[{message:{content:"…"}}]}` or
///   `{choices:[{text:"…"}]}` (content parts arrays flattened);
///   passed through only when the first choice really carries
///   string content — an empty `choices` array is not success.
/// - text fields: `response|content|reply|text|answer|output_text`
///   as a non-empty string, `message` as string or `{content}`,
///   `content` as a parts array.
/// - envelopes: `{data:…}`, `{result:…}`, `{output:…}` wrapping any
///   of the above (one level, plus a bare string payload), and a
///   top-level bare JSON string.
fn translate_enally_response(model: &str, payload: &Value) -> Result<Value, String> {
    if let Some(text) = enally_text(payload, 0) {
        return Ok(openai_completion(model, &text));
    }
    if let Some(err) = enally_error(payload) {
        return Err(err);
    }
    Err("enally reply shape is undocumented and unrecognized; \\
         expected OpenAI choices or a text field."
        .to_string())
}

/// Upstream error text when the payload is an error envelope.
fn enally_error(payload: &Value) -> Option<String> {
    let obj = payload.as_object()?;
    let failed = obj.get("success") == Some(&Value::Bool(false))
        || obj.get("status").and_then(Value::as_str).is_some_and(|s| {
            matches!(s.to_ascii_lowercase().as_str(), "error" | "failed" | "fail")
        });
    if let Some(error) = obj.get("error") {
        let text = match error {
            Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
            Value::Object(e) => e
                .get("message")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string),
            _ => None,
        };
        if let Some(text) = text {
            return Some(format!("enally upstream error: {text}"));
        }
        if failed {
            return Some("enally upstream error".to_string());
        }
        // `{error: null}` alongside content is not an error.
        return None;
    }
    if failed {
        let text = ["message", "error_message", "detail"]
            .iter()
            .find_map(|f| obj.get(*f).and_then(Value::as_str))
            .filter(|s| !s.trim().is_empty());
        return Some(match text {
            Some(t) => format!("enally upstream error: {t}"),
            None => "enally upstream error".to_string(),
        });
    }
    None
}

/// Extract assistant text from a plausible enally payload.
/// `depth` bounds envelope unwrapping (`data`/`result`/`output`).
fn enally_text(payload: &Value, depth: usize) -> Option<String> {
    // An error envelope never yields success text, even if it also
    // carries a message field describing the failure.
    if enally_error(payload).is_some() {
        return None;
    }
    match payload {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Object(obj) => {
            if let Some(first) = obj
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|choices| choices.first())
                && let Some(text) = first
                    .get("message")
                    .and_then(|m| content_text(m.get("content")))
                    .or_else(|| content_text(first.get("text")))
                    .or_else(|| content_text(first.get("content")))
            {
                return Some(text);
            }
            for field in ["response", "reply", "answer", "output_text", "text"] {
                if let Some(text) = content_text(obj.get(field)) {
                    return Some(text);
                }
            }
            if let Some(text) = content_text(obj.get("content")) {
                return Some(text);
            }
            if let Some(message) = obj.get("message") {
                if let Some(text) = content_text(Some(message)) {
                    return Some(text);
                }
                if let Some(text) = content_text(message.get("content")) {
                    return Some(text);
                }
            }
            if depth < 2 {
                for field in ["data", "result", "output"] {
                    if let Some(inner) = obj.get(field)
                        && let Some(text) = enally_text(inner, depth + 1)
                    {
                        return Some(text);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// String content, or a parts array (`[{type:"text",text:"…"}]`
/// flattened). Empty/whitespace-only and non-string scalars are
/// not content.
fn content_text(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(Value::Array(parts)) => {
            let text: String = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str).or_else(|| p.as_str()))
                .collect();
            (!text.trim().is_empty()).then_some(text)
        }
        _ => None,
    }
}

/// Deployment providers with a vendor audio API (see module docs).
pub const AUDIO_PROVIDERS: &[&str] = &["nlpcloud"];

/// True when `provider` serves speech/transcription upstream.
/// The other deployment providers are chat-only and the server
/// keeps its precise 501 for them.
pub fn supports_audio(provider: &str) -> bool {
    AUDIO_PROVIDERS.contains(&provider)
}

/// Voice ids the provider's speech endpoint accepts (empty when
/// chat-only). NLP Cloud speech-t5: `woman` (default) / `man`
/// (vendor playground, speech-synthesis page).
pub fn deployment_voices(provider: &str) -> &'static [&'static str] {
    match provider {
        "nlpcloud" => &["woman", "man"],
        _ => &[],
    }
}

fn chat_only_audio_error(provider: &str, what: &str) -> String {
    format!(
        "Provider '{provider}' is chat-only; no {what} service declared \
         (deployment provider with no vendor audio endpoint)."
    )
}

fn nlpcloud_host(credentials: &Value) -> String {
    psd(credentials, "baseUrl")
        .map(|b| b.trim_end_matches('/').to_string())
        .unwrap_or_else(|| "https://api.nlpcloud.io".to_string())
}

fn nlpcloud_headers(credentials: &Value) -> Result<Vec<(String, String)>, String> {
    let key = api_key(credentials)
        .ok_or_else(|| "Provider 'nlpcloud' requires an API key.".to_string())?;
    Ok(vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Authorization".to_string(), format!("Token {key}")),
    ])
}

/// Build the upstream speech (TTS) request. `body` is the client
/// OpenAI-shaped `/v1/audio/speech` body (`input`, optional
/// `voice`); only nlpcloud is supported, the rest error with the
/// precise chat-only message the server surfaces as 501 detail.
/// NLP Cloud voices are `woman`/`man` only — an OpenAI voice name
/// is an error here rather than a silently invented mapping; the
/// caller may map before calling.
pub fn build_speech_request(
    provider: &str,
    model: &str,
    body: &Value,
    credentials: &Value,
) -> Result<ChatRequestPlan, String> {
    if provider != "nlpcloud" {
        return Err(chat_only_audio_error(provider, "TTS"));
    }
    let text = body
        .get("input")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Provider 'nlpcloud' speech requires non-empty 'input'.".to_string())?;
    let voice = match body.get("voice").and_then(Value::as_str) {
        None | Some("") => "woman",
        Some(v @ ("woman" | "man")) => v,
        Some(other) => {
            return Err(format!(
                "Provider 'nlpcloud' speech voice must be 'woman' or 'man' \
                 (got '{other}'); speech-t5 has no other voices."
            ));
        }
    };
    let model = if model.trim().is_empty() {
        "speech-t5"
    } else {
        model
    };
    Ok(ChatRequestPlan {
        url: format!(
            "{}/v1/gpu/{model}/speech-synthesis",
            nlpcloud_host(credentials)
        ),
        headers: nlpcloud_headers(credentials)?,
        body: json!({"text": text, "voice": voice}),
        force_non_stream: true,
    })
}

/// Where synthesized audio lives in the upstream reply. Vendor docs
/// (docs.nlpcloud.com/#speech-synthesis, re-verified 2026-12-12):
/// the reply is `{"url": "https://…cloudfront.net/….wav"}` — the
/// generated .wav is stored on a CloudFront CDN and its URL returned
/// (output table: `url` = "The URL to the generated audio file").
/// Translation therefore reads `url` first; the `audio_url`/base64
/// fallbacks are defensive only (undocumented shapes some deployments
/// return), and anything else errors instead of fabricating audio.
#[derive(Debug, Clone, PartialEq)]
pub enum SpeechAudio {
    Url(String),
    Base64(String),
}

/// Extract synthesized audio from an nlpcloud speech reply.
pub fn translate_speech_response(provider: &str, payload: &Value) -> Result<SpeechAudio, String> {
    if provider != "nlpcloud" {
        return Err(chat_only_audio_error(provider, "TTS"));
    }
    for field in ["url", "audio_url", "audioUrl"] {
        if let Some(url) = payload.get(field).and_then(Value::as_str)
            && (url.starts_with("https://") || url.starts_with("http://"))
        {
            return Ok(SpeechAudio::Url(url.to_string()));
        }
    }
    for field in ["encoded_file", "encodedFile", "audio", "base64"] {
        if let Some(data) = payload.get(field).and_then(Value::as_str)
            && !data.trim().is_empty()
        {
            return Ok(SpeechAudio::Base64(data.to_string()));
        }
    }
    if let Some(detail) = payload.get("detail").and_then(Value::as_str) {
        return Err(format!("nlpcloud upstream error: {detail}"));
    }
    Err("nlpcloud speech reply has no 'url' field          (documented shape: {\"url\": \"https://…cloudfront.net/….wav\"})."
        .to_string())
}

/// Build the upstream transcription (ASR) request. Exactly one of
/// `encoded_file_b64` (the uploaded file, base64 — the official
/// clients' `encodedFile`) or `url` must be set; `language` is the
/// optional ISO input language. JSON keys are the snake_case forms
/// of the official clients' parameters (`input_language` in the
/// Python client), matching the chatbot body's convention.
pub fn build_transcription_request(
    provider: &str,
    model: &str,
    encoded_file_b64: Option<&str>,
    url: Option<&str>,
    language: Option<&str>,
    credentials: &Value,
) -> Result<ChatRequestPlan, String> {
    if provider != "nlpcloud" {
        return Err(chat_only_audio_error(provider, "STT"));
    }
    let encoded = encoded_file_b64.map(str::trim).filter(|s| !s.is_empty());
    let url = url.map(str::trim).filter(|s| !s.is_empty());
    let mut body = Map::new();
    match (encoded, url) {
        (Some(data), None) => {
            body.insert("encoded_file".to_string(), Value::String(data.to_string()));
        }
        (None, Some(u)) => {
            body.insert("url".to_string(), Value::String(u.to_string()));
        }
        _ => {
            return Err(
                "Provider 'nlpcloud' ASR requires exactly one of encoded file or url.".to_string(),
            );
        }
    }
    if let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty()) {
        body.insert(
            "input_language".to_string(),
            Value::String(lang.to_string()),
        );
    }
    let model = if model.trim().is_empty() {
        "whisper"
    } else {
        model
    };
    Ok(ChatRequestPlan {
        url: format!("{}/v1/gpu/{model}/asr", nlpcloud_host(credentials)),
        headers: nlpcloud_headers(credentials)?,
        body: Value::Object(body),
        force_non_stream: true,
    })
}

/// Translate an nlpcloud ASR reply (`{text, duration, language,
/// segments}` per the official Go client) to the OpenAI
/// transcription shape. Unknown/missing text errors.
pub fn translate_transcription_response(provider: &str, payload: &Value) -> Result<Value, String> {
    if provider != "nlpcloud" {
        return Err(chat_only_audio_error(provider, "STT"));
    }
    if let Some(detail) = payload.get("detail").and_then(Value::as_str) {
        return Err(format!("nlpcloud upstream error: {detail}"));
    }
    let text = payload
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| "nlpcloud ASR reply has no string 'text' field.".to_string())?;
    let mut out = Map::new();
    out.insert("text".to_string(), Value::String(text.to_string()));
    for field in ["duration", "language", "segments"] {
        if let Some(v) = payload.get(field)
            && !v.is_null()
        {
            out.insert(field.to_string(), v.clone());
        }
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds(psd: Value) -> Value {
        json!({"apiKey": "test-key", "providerSpecificData": psd})
    }

    #[test]
    fn completions_fixed_openai_endpoint() {
        let plan = build_chat_request(
            "completions",
            "gpt-5.2",
            &json!({"messages": [{"role": "user", "content": "hi"}]}),
            &creds(json!({})),
        )
        .unwrap();
        assert_eq!(plan.url, "https://completions.me/api/v1/chat/completions");
        assert!(
            plan.headers
                .contains(&("Authorization".into(), "Bearer test-key".into()))
        );
        assert_eq!(plan.body["model"], "gpt-5.2");
        assert!(!plan.force_non_stream);
    }

    #[test]
    fn modal_requires_and_uses_deployment_base_url() {
        let err = build_chat_request("modal", "m", &json!({}), &creds(json!({}))).unwrap_err();
        assert!(err.contains("providerSpecificData.baseUrl"), "{err}");
        for (base, want) in [
            (
                "https://ws--app.modal.run",
                "https://ws--app.modal.run/v1/chat/completions",
            ),
            (
                "https://ws--app.modal.run/v1/",
                "https://ws--app.modal.run/v1/chat/completions",
            ),
            (
                "https://ws--app.modal.run/v1/chat/completions",
                "https://ws--app.modal.run/v1/chat/completions",
            ),
        ] {
            let plan = build_chat_request(
                "modal",
                "served-model",
                &json!({"messages": []}),
                &creds(json!({"baseUrl": base})),
            )
            .unwrap();
            assert_eq!(plan.url, want);
            assert_eq!(plan.body["model"], "served-model");
        }
        // Per-connection model override wins over the requested alias.
        let plan = build_chat_request(
            "modal",
            "alias",
            &json!({}),
            &creds(json!({"baseUrl": "https://ws--app.modal.run", "model": "real"})),
        )
        .unwrap();
        assert_eq!(plan.body["model"], "real");
    }

    #[test]
    fn predibase_deployment_and_base_url_paths() {
        let err = build_chat_request("predibase", "m", &json!({}), &creds(json!({}))).unwrap_err();
        assert!(err.contains("providerSpecificData.deployment"), "{err}");
        let plan = build_chat_request(
            "predibase",
            "repo/adapter",
            &json!({"messages": []}),
            &creds(json!({"deployment": "llama-3-8b"})),
        )
        .unwrap();
        assert_eq!(
            plan.url,
            "https://api.app.predibase.com/v1/llms/llama-3-8b/v1/chat/completions"
        );
        assert_eq!(plan.body["model"], "repo/adapter");
        let plan = build_chat_request(
            "predibase",
            "m",
            &json!({}),
            &creds(json!({"baseUrl": "https://api.app.predibase.com/v1/llms/x/v1"})),
        )
        .unwrap();
        assert_eq!(
            plan.url,
            "https://api.app.predibase.com/v1/llms/x/v1/chat/completions"
        );
    }

    #[test]
    fn nlpcloud_translates_messages_and_reply() {
        let plan = build_chat_request(
            "nlpcloud",
            "dolphin",
            &json!({"messages": [
                {"role": "system", "content": "Be terse."},
                {"role": "user", "content": "Hi"},
                {"role": "assistant", "content": "Hello"},
                {"role": "user", "content": "Bye"}
            ], "stream": true}),
            &creds(json!({})),
        )
        .unwrap();
        assert_eq!(plan.url, "https://api.nlpcloud.io/v1/gpu/dolphin/chatbot");
        assert!(
            plan.headers
                .contains(&("Authorization".into(), "Token test-key".into()))
        );
        assert_eq!(
            plan.body,
            json!({"text": "Bye", "context": "Be terse.",
                   "history": [{"input": "Hi", "response": "Hello"}]})
        );
        assert!(plan.force_non_stream);
        let out = translate_chat_response("nlpcloud", "dolphin", &json!({"response": "Goodbye"}))
            .unwrap();
        assert_eq!(out["choices"][0]["message"]["content"], "Goodbye");
        assert!(translate_chat_response("nlpcloud", "dolphin", &json!({})).is_err());
    }

    #[test]
    fn enally_requires_origin_and_translates_reply() {
        let err = build_chat_request("enally", "m", &json!({"messages": []}), &creds(json!({})))
            .unwrap_err();
        assert!(err.contains("providerSpecificData.origin"), "{err}");
        let plan = build_chat_request(
            "enally",
            "m",
            &json!({"messages": [{"role": "user", "content": "hi"}]}),
            &creds(json!({"domain": "example.com"})),
        )
        .unwrap();
        assert_eq!(plan.url, "https://enally.in/enallyai/api-backend.php");
        assert!(
            plan.headers
                .contains(&("X-API-Key".into(), "test-key".into()))
        );
        assert!(
            plan.headers
                .contains(&("Origin".into(), "https://example.com".into()))
        );
        assert_eq!(plan.body["action"], "chat");
        let out = translate_chat_response("enally", "m", &json!({"response": "yo"})).unwrap();
        assert_eq!(out["choices"][0]["message"]["content"], "yo");
        assert!(translate_chat_response("enally", "m", &json!({"weird": 1})).is_err());
    }

    #[test]
    fn enally_defensive_reply_shapes() {
        let ok = |payload: Value| {
            translate_chat_response("enally", "m", &payload)
                .unwrap_or_else(|e| panic!("{payload}: {e}"))["choices"][0]["message"]["content"]
                .as_str()
                .unwrap()
                .to_string()
        };
        // OpenAI-shaped (validated, not blindly passed through).
        assert_eq!(
            ok(json!({"choices": [{"message": {"role": "assistant", "content": "hi"}}]})),
            "hi"
        );
        assert_eq!(ok(json!({"choices": [{"text": "hi"}]})), "hi");
        assert_eq!(
            ok(json!({"choices": [{"message": {"content": [
                {"type": "text", "text": "a"}, {"type": "text", "text": "b"}]}}]})),
            "ab"
        );
        // Text fields and message objects.
        for payload in [
            json!({"content": "hi"}),
            json!({"reply": "hi"}),
            json!({"answer": "hi"}),
            json!({"output_text": "hi"}),
            json!({"message": "hi"}),
            json!({"message": {"content": "hi"}}),
            json!({"content": [{"type": "text", "text": "hi"}]}),
            json!("hi"),
        ] {
            assert_eq!(ok(payload), "hi");
        }
        // Envelopes.
        for payload in [
            json!({"success": true, "data": {"response": "hi"}}),
            json!({"data": "hi"}),
            json!({"result": {"content": "hi"}}),
            json!({"output": {"choices": [{"message": {"content": "hi"}}]}}),
            json!({"error": null, "response": "hi"}),
        ] {
            assert_eq!(ok(payload), "hi");
        }
        // Never fake success: errors, empties, wrong types, junk.
        for payload in [
            json!({"error": "bad key"}),
            json!({"error": {"message": "quota"}}),
            json!({"success": false, "message": "nope"}),
            json!({"status": "error", "message": "nope", "response": "hi"}),
            json!({"choices": []}),
            json!({"choices": [{"message": {"content": ""}}]}),
            json!({"response": ""}),
            json!({"response": "   "}),
            json!({"response": 42}),
            json!({"response": true}),
            json!({"data": {"weird": 1}}),
            json!(null),
            json!([]),
            json!(""),
        ] {
            assert!(
                translate_chat_response("enally", "m", &payload).is_err(),
                "should error: {payload}"
            );
        }
        let err = translate_chat_response("enally", "m", &json!({"error": "bad key"})).unwrap_err();
        assert!(err.contains("bad key"), "{err}");
    }

    #[test]
    fn only_nlpcloud_supports_audio() {
        assert_eq!(AUDIO_PROVIDERS, ["nlpcloud"]);
        for provider in DEPLOYMENT_PROVIDERS {
            assert_eq!(
                supports_audio(provider),
                *provider == "nlpcloud",
                "{provider}"
            );
        }
        assert_eq!(deployment_voices("nlpcloud"), ["woman", "man"]);
        for provider in ["completions", "enally", "modal", "predibase"] {
            assert!(deployment_voices(provider).is_empty(), "{provider}");
            // Precise chat-only errors (server 501 detail), never a
            // derived audio URL from the chat deployment endpoint.
            let err = build_speech_request(
                provider,
                "m",
                &json!({"input": "hi"}),
                &creds(json!({"baseUrl": "https://ws--app.modal.run"})),
            )
            .unwrap_err();
            assert!(err.contains("chat-only") && err.contains("TTS"), "{err}");
            let err = build_transcription_request(
                provider,
                "m",
                Some("aGk="),
                None,
                None,
                &creds(json!({})),
            )
            .unwrap_err();
            assert!(err.contains("chat-only") && err.contains("STT"), "{err}");
            assert!(
                translate_speech_response(provider, &json!({"url": "https://x/a.wav"})).is_err()
            );
            assert!(translate_transcription_response(provider, &json!({"text": "hi"})).is_err());
        }
    }

    #[test]
    fn nlpcloud_speech_plan_and_reply() {
        let plan = build_speech_request(
            "nlpcloud",
            "speech-t5",
            &json!({"input": "Hello there", "voice": "man"}),
            &creds(json!({})),
        )
        .unwrap();
        assert_eq!(
            plan.url,
            "https://api.nlpcloud.io/v1/gpu/speech-t5/speech-synthesis"
        );
        assert!(
            plan.headers
                .contains(&("Authorization".into(), "Token test-key".into()))
        );
        assert_eq!(plan.body, json!({"text": "Hello there", "voice": "man"}));
        assert!(plan.force_non_stream);
        // Default voice + default model.
        let plan = build_speech_request("nlpcloud", "", &json!({"input": "hi"}), &creds(json!({})))
            .unwrap();
        assert!(plan.url.ends_with("/gpu/speech-t5/speech-synthesis"));
        assert_eq!(plan.body["voice"], "woman");
        // OpenAI voice names are not silently mapped.
        let err = build_speech_request(
            "nlpcloud",
            "speech-t5",
            &json!({"input": "hi", "voice": "alloy"}),
            &creds(json!({})),
        )
        .unwrap_err();
        assert!(err.contains("woman") && err.contains("alloy"), "{err}");
        assert!(
            build_speech_request(
                "nlpcloud",
                "speech-t5",
                &json!({"input": "  "}),
                &creds(json!({}))
            )
            .is_err()
        );
        assert!(
            build_speech_request(
                "nlpcloud",
                "speech-t5",
                &json!({"input": "hi"}),
                &json!({"providerSpecificData": {}})
            )
            .is_err()
        );
        // Reply translation: documented {url: cloudfront .wav} shape
        // (docs.nlpcloud.com/#speech-synthesis), defensive base64,
        // upstream error, junk.
        assert_eq!(
            translate_speech_response("nlpcloud", &json!({"url": "https://x/a.wav"})).unwrap(),
            SpeechAudio::Url("https://x/a.wav".into())
        );
        assert_eq!(
            translate_speech_response("nlpcloud", &json!({"encoded_file": "UklGRg=="})).unwrap(),
            SpeechAudio::Base64("UklGRg==".into())
        );
        let err =
            translate_speech_response("nlpcloud", &json!({"detail": "bad token"})).unwrap_err();
        assert!(err.contains("bad token"), "{err}");
        assert!(translate_speech_response("nlpcloud", &json!({"weird": 1})).is_err());
        assert!(translate_speech_response("nlpcloud", &json!({"url": "not-a-url"})).is_err());
    }

    #[test]
    fn nlpcloud_transcription_plan_and_reply() {
        let plan = build_transcription_request(
            "nlpcloud",
            "whisper",
            Some("aGk="),
            None,
            Some("en"),
            &creds(json!({})),
        )
        .unwrap();
        assert_eq!(plan.url, "https://api.nlpcloud.io/v1/gpu/whisper/asr");
        assert!(
            plan.headers
                .contains(&("Authorization".into(), "Token test-key".into()))
        );
        assert_eq!(
            plan.body,
            json!({"encoded_file": "aGk=", "input_language": "en"})
        );
        let plan = build_transcription_request(
            "nlpcloud",
            "",
            None,
            Some("https://example.com/a.mp3"),
            None,
            &creds(json!({})),
        )
        .unwrap();
        assert!(plan.url.ends_with("/gpu/whisper/asr"));
        assert_eq!(plan.body, json!({"url": "https://example.com/a.mp3"}));
        // Exactly one source.
        for (encoded, url) in [(None, None), (Some("aGk="), Some("https://x/a.mp3"))] {
            assert!(
                build_transcription_request(
                    "nlpcloud",
                    "whisper",
                    encoded,
                    url,
                    None,
                    &creds(json!({}))
                )
                .is_err()
            );
        }
        let out = translate_transcription_response(
            "nlpcloud",
            &json!({"text": "hello", "duration": 3, "language": "en",
                    "segments": [{"start": 0, "end": 3, "text": "hello"}]}),
        )
        .unwrap();
        assert_eq!(out["text"], "hello");
        assert_eq!(out["duration"], 3);
        assert_eq!(out["language"], "en");
        assert_eq!(out["segments"][0]["text"], "hello");
        assert!(translate_transcription_response("nlpcloud", &json!({})).is_err());
        let err = translate_transcription_response("nlpcloud", &json!({"detail": "too long"}))
            .unwrap_err();
        assert!(err.contains("too long"), "{err}");
    }
}
