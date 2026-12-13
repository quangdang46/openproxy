//! Qoder attachment rewrite (oracle
//! `open-sse/shared/qoder/attachments.js`
//! `rewriteQoderMessageAttachments`; round-7 port — round 6
//! passed data-URI images through `normalizeContent` verbatim,
//! which 413s upstream on large images).
//!
//! Native qodercli PUTs image bytes to
//! `/algo/api/v2/image/upload` (COSY-signed multipart) and sends
//! the returned OSS URL in `agent_chat_generation`. This module:
//! 1. uploads inlined images (per-request sha256 cache),
//! 2. replaces huge non-image file blocks with a short stub,
//! 3. caps leftover data-URIs so the chat JSON stays small
//!    (6 MiB payload budget, 512 KiB inline fallback, 10 MiB
//!    upload cap — oracle constants).
//!
//! Upload failure is never fatal (oracle warn-and-continue):
//! small images stay inline, large ones stub.

#![forbid(unsafe_code)]

use crate::precise_ide::QoderCredentials;
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::Digest as _;
use std::collections::HashMap;
use std::time::Duration;

pub const QODER_IMAGE_UPLOAD_SIG_PATH: &str = "/api/v2/image/upload";
pub const QODER_MAX_PAYLOAD_BYTES: usize = 6 * 1024 * 1024;
pub const QODER_INLINE_FALLBACK_MAX_BYTES: usize = 512 * 1024;
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QoderAttachmentStats {
    pub image_urls: Vec<String>,
    pub uploaded: usize,
    pub stubbed: usize,
}

fn mime_ext(mime: &str) -> &'static str {
    let m = mime.to_lowercase();
    if m.contains("png") {
        "png"
    } else if m.contains("jpeg") || m.contains("jpg") {
        "jpg"
    } else if m.contains("gif") {
        "gif"
    } else if m.contains("webp") {
        "webp"
    } else if m.contains("bmp") {
        "bmp"
    } else if m.contains("pdf") {
        "pdf"
    } else {
        "bin"
    }
}

fn decoded_bytes(b64: &str) -> usize {
    let compact_len = b64.chars().filter(|c| !c.is_whitespace()).count();
    compact_len * 3 / 4
}

fn stub_text(name: Option<&str>, mime: Option<&str>, bytes: usize, reason: &str) -> String {
    let label = name.or(mime).unwrap_or("attachment");
    let size = if bytes > 0 {
        format!(", {bytes} bytes")
    } else {
        String::new()
    };
    format!("[file omitted: {label}{size} — {reason}]")
}

/// Oracle `parseDataUri`: `/^data:([^;]+);base64,([\s\S]+)$/`.
pub fn parse_data_uri(raw: &str) -> Option<(String, String)> {
    let rest = raw.strip_prefix("data:")?;
    let (mime, data) = rest.split_once(";base64,")?;
    if mime.is_empty() || mime.contains(';') || data.is_empty() {
        return None;
    }
    Some((mime.to_string(), data.to_string()))
}

/// Oracle `extractUrlFromUploadResponse`.
pub fn extract_url_from_upload_response(json_value: &Value) -> Option<String> {
    if !json_value.is_object() {
        return None;
    }
    let result = json_value
        .get("result")
        .filter(|r| r.is_object())
        .unwrap_or(json_value);
    for holder in [result, json_value] {
        for key in ["imageUrls", "image_urls"] {
            if let Some(first) = holder
                .get(key)
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return Some(first.to_string());
            }
        }
    }
    for key in [
        "imageUrl",
        "image_url",
        "url",
        "ossUrl",
        "oss_url",
        "originalUrl",
        "originUrl",
        "link",
        "image",
    ] {
        for holder in [result, json_value] {
            if let Some(url) = holder
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return Some(url.to_string());
            }
        }
    }
    if let Some(body) = json_value.get("body").and_then(Value::as_str)
        && let Ok(inner) = serde_json::from_str::<Value>(body)
    {
        return extract_url_from_upload_response(&inner);
    }
    None
}

struct Uploader<'a> {
    creds: &'a QoderCredentials,
    base_override: Option<&'a str>,
    http: reqwest::Client,
    cache: HashMap<String, String>,
}

enum UploadOutcome {
    Url(String),
    Keep,
    Stub { bytes: usize },
}

impl Uploader<'_> {
    fn upload_url(&self) -> String {
        let base = match self.base_override {
            Some(base) => base.trim_end_matches('/').to_string(),
            None => {
                let credentials = json!({"accessToken": self.creds.access_token});
                let region = self.creds.region.as_ref().map(|r| Value::String(r.clone()));
                crate::qoder_constants::qoder_inference_base(&credentials, region.as_ref())
                    .unwrap_or("https://api3.qoder.sh")
                    .to_string()
            }
        };
        format!(
            "{base}/algo{QODER_IMAGE_UPLOAD_SIG_PATH}?request_id={}",
            crate::entropy::random_uuid()
        )
    }

    /// Oracle `defaultUploadImage`: COSY-signed multipart PUT.
    async fn upload(&self, buffer: &[u8], media_type: &str) -> Result<String, String> {
        let url = self.upload_url();
        let multipart = crate::qoder_attachments::build_multipart_file(
            json!({"$buffer": buffer.iter().map(|b| Value::from(*b)).collect::<Vec<_>>() }),
            json!({
                "fileName": format!("image.{}", mime_ext(media_type)),
                "mediaType": if media_type.is_empty() { "application/octet-stream" } else { media_type },
            }),
        )?;
        let boundary = multipart
            .get("boundary")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let body: Vec<u8> = multipart
            .pointer("/body/$buffer")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|n| n.as_u64().map(|b| b as u8))
                    .collect()
            })
            .unwrap_or_default();
        let machine_id = match &self.creds.machine_id {
            Some(m) if !m.is_empty() => Value::String(m.clone()),
            _ => crate::qoder_cosy::derive_machine_id(
                Value::String(self.creds.user_id.clone()),
                None,
            )
            .unwrap_or(Value::String(String::new())),
        };
        let cosy = crate::qoder_cosy::build_cosy_headers(
            json!({"$buffer": body.iter().map(|b| Value::from(*b)).collect::<Vec<_>>() }),
            Value::String(url.clone()),
            json!({
                "userId": self.creds.user_id,
                "authToken": self.creds.access_token,
                "name": self.creds.name,
                "email": self.creds.email,
                "machineId": machine_id,
            }),
            None,
        )?;
        let mut req = self
            .http
            .put(&url)
            .header("Accept", "application/json")
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .header("Content-Length", body.len().to_string())
            .header(
                "AI-CLIENT-TIMESTAMP",
                (crate::entropy::now_ms() / 1000).to_string(),
            )
            .header("Accept-Encoding", "identity")
            .body(body);
        if let Some(headers) = cosy.as_object() {
            for (name, value) in headers {
                if let Some(value) = value.as_str() {
                    req = req.header(name, value);
                }
            }
        }
        let res = req.send().await.map_err(|e| e.to_string())?;
        let status = res.status().as_u16();
        let text = res.text().await.map_err(|e| e.to_string())?;
        if !(200..300).contains(&status) {
            return Err(format!(
                "HTTP {status}{}",
                if text.is_empty() {
                    String::new()
                } else {
                    format!(": {}", &text[..text.len().min(180)])
                }
            ));
        }
        let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        extract_url_from_upload_response(&parsed)
            .ok_or_else(|| "upload response missing url".to_string())
    }

    /// Oracle `uploadImageData`.
    async fn upload_image_data(&mut self, base64_data: &str, media_type: &str) -> UploadOutcome {
        let compact: String = base64_data.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.is_empty() {
            return UploadOutcome::Stub { bytes: 0 };
        }
        let bytes = decoded_bytes(&compact);
        if bytes > MAX_IMAGE_BYTES {
            return UploadOutcome::Stub { bytes };
        }
        let buffer = match base64::engine::general_purpose::STANDARD.decode(&compact) {
            Ok(buffer) => buffer,
            Err(_) => return UploadOutcome::Stub { bytes },
        };
        let digest = format!("{:x}", sha2::Sha256::digest(&buffer));
        if let Some(url) = self.cache.get(&digest) {
            return UploadOutcome::Url(url.clone());
        }
        match self.upload(&buffer, media_type).await {
            Ok(url) => {
                self.cache.insert(digest, url.clone());
                UploadOutcome::Url(url)
            }
            Err(_) => {
                if bytes <= QODER_INLINE_FALLBACK_MAX_BYTES {
                    UploadOutcome::Keep
                } else {
                    UploadOutcome::Stub { bytes }
                }
            }
        }
    }
}

fn image_url_block(url: &str) -> Value {
    json!({"type": "image_url", "image_url": {"url": url}})
}
fn text_block(text: String) -> Value {
    json!({"type": "text", "text": text})
}

/// Replace oversized inlined data-URIs in free text (oracle
/// `DATA_URI_RE` pass; only when the text is > 8 KiB and contains
/// `data:`). `budget_stub` selects the payload-budget stub shape
/// (bytes = match length, no mime) vs the inline-cap shape.
fn strip_text_data_uris(text: &str, budget_stub: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find("data:") {
        // Match data:[^;]+;base64,[A-Za-z0-9+/=\s]+
        let candidate = &rest[idx..];
        let Some(semi) = candidate.find(';') else {
            break;
        };
        if !candidate[semi..].starts_with(";base64,") {
            out.push_str(&rest[..idx + 5]);
            rest = &rest[idx + 5..];
            continue;
        }
        let data_start = semi + ";base64,".len();
        let data_len = candidate[data_start..]
            .chars()
            .take_while(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=') || c.is_whitespace()
            })
            .map(char::len_utf8)
            .sum::<usize>();
        if data_len == 0 {
            out.push_str(&rest[..idx + 5]);
            rest = &rest[idx + 5..];
            continue;
        }
        let matched = &candidate[..data_start + data_len];
        out.push_str(&rest[..idx]);
        if budget_stub {
            out.push_str(&stub_text(
                None,
                None,
                matched.len(),
                "payload over Qoder size budget",
            ));
        } else {
            let parsed = parse_data_uri(matched.trim());
            let bytes = parsed
                .as_ref()
                .map(|(_, b64)| decoded_bytes(b64))
                .unwrap_or(matched.len());
            if bytes <= QODER_INLINE_FALLBACK_MAX_BYTES {
                out.push_str(matched);
            } else {
                out.push_str(&stub_text(
                    None,
                    parsed.as_ref().map(|(mime, _)| mime.as_str()),
                    bytes,
                    "inlined data URI stripped from Qoder context",
                ));
            }
        }
        rest = &candidate[data_start + data_len..];
    }
    out.push_str(rest);
    out
}

async fn rewrite_block(block: &Value, uploader: &mut Uploader<'_>) -> Option<Value> {
    if !block.is_object() {
        return Some(block.clone());
    }
    let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
    match block_type {
        "image_url" => {
            let raw = match block.get("image_url") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(obj) => obj.get("url").and_then(Value::as_str).map(str::to_string),
                None => None,
            };
            let raw = raw.filter(|s| !s.is_empty())?;
            if raw.starts_with("http://") || raw.starts_with("https://") {
                return Some(image_url_block(&raw));
            }
            let Some((mime, b64)) = parse_data_uri(&raw) else {
                return Some(text_block(stub_text(
                    Some("attachment"),
                    None,
                    0,
                    "unreadable data URI",
                )));
            };
            if !mime.to_lowercase().starts_with("image/") {
                return Some(text_block(stub_text(
                    Some("file"),
                    Some(&mime),
                    decoded_bytes(&b64),
                    "non-image bytes are not inlined into Qoder context",
                )));
            }
            Some(match uploader.upload_image_data(&b64, &mime).await {
                UploadOutcome::Url(url) => image_url_block(&url),
                UploadOutcome::Keep => image_url_block(&raw),
                UploadOutcome::Stub { bytes } => text_block(stub_text(
                    Some("image"),
                    Some(&mime),
                    bytes,
                    "upload failed; not inlined",
                )),
            })
        }
        "image" => {
            let source = block.get("source").cloned().unwrap_or(Value::Null);
            if source.get("type").and_then(Value::as_str) == Some("url")
                && let Some(url) = source.get("url").and_then(Value::as_str)
            {
                return Some(image_url_block(url));
            }
            if source.get("type").and_then(Value::as_str) == Some("base64")
                && let Some(data) = source.get("data").and_then(Value::as_str)
                && !data.is_empty()
            {
                let mime = source
                    .get("media_type")
                    .and_then(Value::as_str)
                    .unwrap_or("image/png")
                    .to_string();
                return Some(match uploader.upload_image_data(data, &mime).await {
                    UploadOutcome::Url(url) => image_url_block(&url),
                    UploadOutcome::Keep => image_url_block(&format!("data:{mime};base64,{data}")),
                    UploadOutcome::Stub { bytes } => text_block(stub_text(
                        Some("image"),
                        Some(&mime),
                        bytes,
                        "upload failed; not inlined",
                    )),
                });
            }
            Some(block.clone())
        }
        "file" if block.get("file").is_some_and(|f| !f.is_null()) => {
            let file = block.get("file").cloned().unwrap_or(Value::Null);
            let name = file
                .get("filename")
                .or_else(|| file.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("file")
                .to_string();
            let file_data = file.get("file_data").and_then(Value::as_str);
            let parsed = file_data.and_then(parse_data_uri);
            let b64 = parsed.as_ref().map(|(_, b64)| b64.clone()).or_else(|| {
                file_data
                    .filter(|d| !d.starts_with("data:"))
                    .map(str::to_string)
            });
            let mime = parsed
                .as_ref()
                .map(|(mime, _)| mime.clone())
                .or_else(|| {
                    file.get("format")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "application/octet-stream".to_string());
            if let Some(b64) = &b64
                && mime.to_lowercase().starts_with("image/")
                && let UploadOutcome::Url(url) = uploader.upload_image_data(b64, &mime).await
            {
                return Some(image_url_block(&url));
            }
            Some(text_block(stub_text(
                Some(&name),
                Some(&mime),
                decoded_bytes(b64.as_deref().unwrap_or("")),
                "Qoder reads documents via its file API, not inlined bytes",
            )))
        }
        "document" if block.get("source").is_some_and(|s| !s.is_null()) => {
            let source = block.get("source").cloned().unwrap_or(Value::Null);
            let name = block
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("document")
                .to_string();
            if source.get("type").and_then(Value::as_str) == Some("base64")
                && let Some(data) = source.get("data").and_then(Value::as_str)
                && !data.is_empty()
            {
                let mime = source
                    .get("media_type")
                    .and_then(Value::as_str)
                    .unwrap_or("application/pdf")
                    .to_string();
                if mime.to_lowercase().starts_with("image/")
                    && let UploadOutcome::Url(url) = uploader.upload_image_data(data, &mime).await
                {
                    return Some(image_url_block(&url));
                }
                return Some(text_block(stub_text(
                    Some(&name),
                    Some(&mime),
                    decoded_bytes(data),
                    "Qoder reads documents via its file API, not inlined bytes",
                )));
            }
            Some(block.clone())
        }
        _ => {
            if let Some(text) = block.get("text").and_then(Value::as_str)
                && text.contains("data:")
                && text.len() > 8192
            {
                let mut next = block.clone();
                next["text"] = Value::String(strip_text_data_uris(text, false));
                return Some(next);
            }
            Some(block.clone())
        }
    }
}

async fn rewrite_content(content: &Value, uploader: &mut Uploader<'_>) -> Value {
    match content {
        Value::String(text) => {
            if text.contains("data:") && text.len() > 8192 {
                Value::String(strip_text_data_uris(text, false))
            } else {
                content.clone()
            }
        }
        Value::Array(blocks) => {
            let mut out = Vec::new();
            for block in blocks {
                if let Some(next) = rewrite_block(block, uploader).await {
                    out.push(next);
                }
            }
            if out.is_empty() {
                Value::String(String::new())
            } else {
                Value::Array(out)
            }
        }
        other => other.clone(),
    }
}

fn strip_remaining_data_uris(messages: &mut [Value]) {
    for message in messages.iter_mut() {
        match message.get("content").cloned() {
            Some(Value::String(text)) if text.contains("data:") => {
                message["content"] = Value::String(strip_text_data_uris(&text, true));
            }
            Some(Value::Array(blocks)) => {
                let next: Vec<Value> = blocks
                    .iter()
                    .map(|block| {
                        if block.get("type").and_then(Value::as_str) == Some("image_url") {
                            let raw = match block.get("image_url") {
                                Some(Value::String(s)) => Some(s.as_str()),
                                Some(obj) => obj.get("url").and_then(Value::as_str),
                                None => None,
                            };
                            if raw.is_some_and(|r| r.starts_with("data:")) {
                                return text_block(stub_text(
                                    Some("image"),
                                    None,
                                    0,
                                    "payload over Qoder size budget",
                                ));
                            }
                        }
                        if let Some(text) = block.get("text").and_then(Value::as_str)
                            && text.contains("data:")
                        {
                            let mut next = block.clone();
                            next["text"] = Value::String(strip_text_data_uris(text, true));
                            return next;
                        }
                        block.clone()
                    })
                    .collect();
                message["content"] = Value::Array(next);
            }
            _ => {}
        }
    }
}

/// Oracle `rewriteQoderMessageAttachments`: rewrite messages in
/// place. Infallible — per-image failures stub/keep inline.
pub async fn rewrite_qoder_message_attachments(
    messages: &mut [Value],
    creds: &QoderCredentials,
    base_override: Option<&str>,
) -> QoderAttachmentStats {
    let mut stats = QoderAttachmentStats::default();
    if messages.is_empty() {
        return stats;
    }
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .unwrap_or_default();
    let mut uploader = Uploader {
        creds,
        base_override,
        http,
        cache: HashMap::new(),
    };
    for message in messages.iter_mut() {
        if !message.is_object() {
            continue;
        }
        // Ollama-style `images` sidecar folds into content.
        if let Some(images) = message.get("images").and_then(Value::as_array).cloned() {
            let extras: Vec<Value> = images
                .iter()
                .map(|url| {
                    let text = match url {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    image_url_block(&text)
                })
                .collect();
            let content = message.get("content").cloned().unwrap_or(Value::Null);
            message["content"] = match content {
                Value::Array(mut blocks) => {
                    blocks.extend(extras);
                    Value::Array(blocks)
                }
                Value::String(text) => {
                    let mut blocks = vec![text_block(text)];
                    blocks.extend(extras);
                    Value::Array(blocks)
                }
                _ => {
                    let mut blocks = vec![text_block(String::new())];
                    blocks.extend(extras);
                    Value::Array(blocks)
                }
            };
            if let Some(obj) = message.as_object_mut() {
                obj.remove("images");
            }
        }
        if let Some(content) = message.get("content").cloned() {
            message["content"] = rewrite_content(&content, &mut uploader).await;
        }
    }
    for message in messages.iter() {
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in blocks {
            if block.get("type").and_then(Value::as_str) == Some("image_url") {
                let url = match block.get("image_url") {
                    Some(Value::String(s)) => Some(s.as_str()),
                    Some(obj) => obj.get("url").and_then(Value::as_str),
                    None => None,
                };
                if let Some(url) = url
                    && (url.to_lowercase().starts_with("http://")
                        || url.to_lowercase().starts_with("https://"))
                {
                    stats.image_urls.push(url.to_string());
                }
            }
            if block.get("type").and_then(Value::as_str) == Some("text")
                && block
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.starts_with("[file omitted:"))
            {
                stats.stubbed += 1;
            }
        }
    }
    stats.uploaded = stats.image_urls.len();
    let payload_bytes = Value::Array(messages.to_vec()).to_string().len();
    if payload_bytes > QODER_MAX_PAYLOAD_BYTES {
        strip_remaining_data_uris(messages);
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::precise_media::mock::{Mock, Route};

    fn creds() -> QoderCredentials {
        QoderCredentials {
            user_id: "u1".into(),
            access_token: "tok".into(),
            name: "n".into(),
            email: "e@example.com".into(),
            machine_id: Some("m1".into()),
            region: None,
        }
    }

    fn png_data_uri(bytes: usize) -> String {
        let raw = vec![0x89u8; bytes];
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(raw)
        )
    }

    #[tokio::test]
    async fn uploads_data_uri_image_and_rewrites_to_oss_url() {
        let mock = Mock::start(vec![Route::new(
            "/algo/api/v2/image/upload",
            json!({"result": {"imageUrls": ["https://oss.example/img.png"]}}).to_string(),
        )]);
        let mut messages = vec![json!({
            "role": "user",
            "content": [
                {"type": "text", "text": "look"},
                {"type": "image_url", "image_url": {"url": png_data_uri(64)}},
                // Same image again: sha256 cache, still rewritten.
                {"type": "image", "source": {"type": "base64", "media_type": "image/png",
                    "data": base64::engine::general_purpose::STANDARD.encode(vec![0x89u8; 64])}},
            ]
        })];
        let stats =
            rewrite_qoder_message_attachments(&mut messages, &creds(), Some(&mock.base)).await;
        assert_eq!(stats.uploaded, 2);
        let blocks = messages[0]["content"].as_array().unwrap();
        assert_eq!(blocks[1]["image_url"]["url"], "https://oss.example/img.png");
        assert_eq!(blocks[2]["image_url"]["url"], "https://oss.example/img.png");
        assert_eq!(
            mock.count("/algo/api/v2/image/upload"),
            1,
            "second image served from cache"
        );
        assert!(mock.saw("PUT /algo/api/v2/image/upload?request_id="));
        assert!(mock.saw("filename=\"image.png\""));
        assert!(mock.saw("form-data"));
    }

    #[tokio::test]
    async fn upload_failure_keeps_small_stubs_large_and_stubs_files() {
        let mock = Mock::start(vec![
            Route::new("/algo/api/v2/image/upload", "boom").status(500),
        ]);
        let mut messages = vec![json!({
            "role": "user",
            "content": [
                {"type": "image_url", "image_url": {"url": png_data_uri(128)}},
                {"type": "file", "file": {"filename": "doc.pdf",
                    "file_data": "data:application/pdf;base64,JVBERi0="}},
                {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}},
                {"type": "image_url", "image_url": {"url": "data:application/pdf;base64,JVBERi0="}},
            ]
        })];
        let stats =
            rewrite_qoder_message_attachments(&mut messages, &creds(), Some(&mock.base)).await;
        let blocks = messages[0]["content"].as_array().unwrap();
        // Small image kept inline on upload failure.
        assert!(
            blocks[0]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png")
        );
        // PDF file stubbed, https passthrough, non-image data URI stubbed.
        assert!(blocks[1]["text"].as_str().unwrap().contains("doc.pdf"));
        assert_eq!(blocks[2]["image_url"]["url"], "https://example.com/a.png");
        assert!(blocks[3]["text"].as_str().unwrap().contains("non-image"));
        assert_eq!(stats.stubbed, 2);
    }

    #[tokio::test]
    async fn oversized_text_data_uri_stripped() {
        let big = png_data_uri(600 * 1024);
        let mut messages = vec![json!({
            "role": "user",
            "content": format!("prefix {big} suffix")
        })];
        // No upload needed: text pass only strips.
        let stats =
            rewrite_qoder_message_attachments(&mut messages, &creds(), Some("http://127.0.0.1:1"))
                .await;
        let content = messages[0]["content"].as_str().unwrap();
        assert!(content.contains("[file omitted:"), "{}", &content[..200]);
        assert!(!content.contains("base64,"));
        assert_eq!(stats.uploaded, 0);
    }

    #[test]
    fn extract_url_shapes() {
        assert_eq!(
            extract_url_from_upload_response(&json!({"result": {"url": "u1"}})).as_deref(),
            Some("u1")
        );
        assert_eq!(
            extract_url_from_upload_response(&json!({"body": "{\"ossUrl\":\"u2\"}"})).as_deref(),
            Some("u2")
        );
        assert_eq!(extract_url_from_upload_response(&json!({})), None);
        assert_eq!(
            parse_data_uri("data:image/png;base64,AAAA"),
            Some(("image/png".into(), "AAAA".into()))
        );
        assert_eq!(parse_data_uri("https://x"), None);
    }
}
