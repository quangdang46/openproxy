#![forbid(unsafe_code)]

use serde_json::{Map, Value};

// ---- JS-semantics helpers ---------------------------------------------------

fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if js_values::js::string_units(v).is_some() {
                "string"
            } else if js_values::js::as_number(v).is_some() {
                "number"
            } else {
                "object"
            }
        }
    }
}

fn is_undefined(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

/// `typeof value === "object" && value !== null && !Array.isArray(value)`
/// (marker objects that stand in for strings/numbers are not records).
fn is_record(v: &Value) -> bool {
    js_typeof(v) == "object" && !v.is_null() && !matches!(v, Value::Array(_))
}

fn value_units(v: &Value) -> Option<Vec<u16>> {
    if js_typeof(v) == "string" {
        js_values::js::string_units(v)
    } else {
        None
    }
}

fn units_to_string(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// JS `String.prototype.trim` whitespace set (WhiteSpace + LineTerminator).
fn is_js_trim_ws(u: u16) -> bool {
    matches!(
        u,
        0x0009 | 0x000A | 0x000B | 0x000C | 0x000D | 0x0020 | 0x00A0 | 0x1680 | 0x2000
            ..=0x200A | 0x2028 | 0x2029 | 0x202F | 0x205F | 0x3000 | 0xFEFF
    )
}

fn trim_units(units: &[u16]) -> &[u16] {
    let mut start = 0;
    let mut end = units.len();
    while start < end && is_js_trim_ws(units[start]) {
        start += 1;
    }
    while end > start && is_js_trim_ws(units[end - 1]) {
        end -= 1;
    }
    &units[start..end]
}

/// `optionalString`: string && trim() truthy -> trimmed value, else undefined.
fn optional_string(v: Option<&Value>) -> Option<String> {
    let v = v?;
    let units = value_units(v)?;
    let trimmed = trim_units(&units);
    if trimmed.is_empty() {
        None
    } else {
        Some(units_to_string(trimmed))
    }
}

fn attachment_error(message: &str) -> String {
    // ChatGptWebAttachmentError — custom class, message text identical.
    format!("ChatGptWebAttachmentError: {message}")
}

// ---- filename / mime helpers -------------------------------------------------

const MAX_FILENAME_CHARS: usize = 180;

/// `sanitizeFilename(value, fallback)` — basename after `/` or `\`, control
/// chars stripped, trimmed, capped at 180 UTF-16 units.
fn sanitize_filename(value: Option<&str>, fallback: &str) -> String {
    // `(value ?? "").split(/[\\/]/).pop()` — last path segment.
    let raw = value.unwrap_or("");
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or("");
    // `.replace(/[\u0000-\u001f\u007f]/g, "").trim()`
    let cleaned: String = leaf
        .chars()
        .filter(|c| !(*c <= '\u{1f}' || *c == '\u{7f}'))
        .collect();
    let trimmed = cleaned.trim();
    let safe = if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    };
    // `.slice(0, MAX_FILENAME_CHARS)` — UTF-16 code units.
    let units: Vec<u16> = safe.encode_utf16().collect();
    let capped = if units.len() > MAX_FILENAME_CHARS {
        &units[..MAX_FILENAME_CHARS]
    } else {
        &units[..]
    };
    units_to_string(capped)
}

const IMAGE_EXTENSIONS: [(&str, &str); 5] = [
    ("image/gif", "gif"),
    ("image/jpeg", "jpg"),
    ("image/jpg", "jpg"),
    ("image/png", "png"),
    ("image/webp", "webp"),
];

/// `mimeFromDataUrl`: /^data:([^;,]+);base64,/i -> mime (trimmed, lowercased).
fn mime_from_data_url(reference: &str) -> Option<String> {
    let bytes = reference.as_bytes();
    if bytes.len() < 5 || !bytes[..5].eq_ignore_ascii_case(b"data:") {
        return None;
    }
    // `[^;,]+` — one or more chars that are neither ';' nor ','.
    let mut i = 5;
    while i < bytes.len() && bytes[i] != b';' && bytes[i] != b',' {
        i += 1;
    }
    if i == 5 || i >= bytes.len() || bytes[i] != b';' {
        return None;
    }
    // literal `;base64,` (case-insensitive), 8 bytes.
    if i + 8 > bytes.len() || !bytes[i..i + 8].eq_ignore_ascii_case(b";base64,") {
        return None;
    }
    let mime = reference[5..i].trim().to_lowercase();
    Some(mime)
}

/// `new URL(ref).pathname` for the shapes image refs take (absolute URLs and
/// `data:`/`blob:`-style non-special schemes). Returns None where
/// `new URL` would throw.
fn url_pathname(reference: &str) -> Option<String> {
    let s = reference;
    // Scheme: [A-Za-z][A-Za-z0-9+.-]*:
    let colon = s.find(':')?;
    let scheme = &s[..colon];
    if scheme.is_empty()
        || !scheme.chars().next()?.is_ascii_alphabetic()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let rest = &s[colon + 1..];
    let special = matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "ws" | "wss" | "ftp" | "file"
    );
    if special {
        // authority = after optional "//" up to '/', '?', '#'
        let after_slashes = rest.strip_prefix("//").unwrap_or(rest);
        let auth_end = after_slashes
            .find(['/', '?', '#'])
            .unwrap_or(after_slashes.len());
        let _authority = &after_slashes[..auth_end];
        let tail = &after_slashes[auth_end..];
        // pathname: '/' .. until '?' or '#'; absent -> "/"
        if let Some(stripped) = tail.strip_prefix('/') {
            let end = stripped.find(['?', '#']).unwrap_or(stripped.len());
            Some(format!("/{}", &stripped[..end]))
        } else if tail.starts_with('?') || tail.starts_with('#') || tail.is_empty() {
            Some("/".to_string())
        } else {
            // e.g. "https:foo" — WHATWG reparses; treat rest as path.
            let end = tail.find(['?', '#']).unwrap_or(tail.len());
            Some(format!("/{}", &tail[..end]))
        }
    } else {
        // Non-special scheme: pathname is everything after ':' up to ?/#.
        let end = rest.find(['?', '#']).unwrap_or(rest.len());
        Some(rest[..end].to_string())
    }
}

/// `extensionForImageRef` — mime map first, then URL path extension, else png.
fn extension_for_image_ref(reference: &str) -> String {
    if let Some(mime) = mime_from_data_url(reference)
        && let Some((_, ext)) = IMAGE_EXTENSIONS.iter().find(|(m, _)| *m == mime)
    {
        return (*ext).to_string();
    }
    if let Some(pathname) = url_pathname(reference) {
        // /\.([a-zA-Z0-9]{2,5})$/ on the pathname.
        if let Some(dot) = pathname.rfind('.') {
            let ext = &pathname[dot + 1..];
            if (2..=5).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()) {
                let lower = ext.to_lowercase();
                if ["gif", "jpeg", "jpg", "png", "webp"].contains(&lower.as_str()) {
                    return lower.replace("jpeg", "jpg");
                }
            }
        }
    }
    "png".to_string()
}

// ---- extraction ---------------------------------------------------------------

/// `extractImageAttachmentSources(messages)` — image_url/input_image/image
/// parts → `{kind:"image", ref, name, mimeType?, messageIndex, partIndex}`.
fn extract_image_attachment_sources(messages: &[Value]) -> Result<Vec<Value>, String> {
    let mut sources: Vec<Value> = Vec::new();
    for (message_index, message) in messages.iter().enumerate() {
        let content = match message.get("content") {
            Some(Value::Array(items)) => items,
            _ => continue,
        };
        for (part_index, part) in content.iter().enumerate() {
            if !is_record(part) {
                continue;
            }
            let part_type = optional_string(part.get("type"))
                .map(|t| t.to_lowercase())
                .unwrap_or_default();
            let reference: Option<String> = if part_type == "image_url"
                && is_record(part.get("image_url").unwrap_or(&Value::Null))
            {
                optional_string(part.get("image_url").and_then(|iu| iu.get("url")))
            } else if part_type == "input_image" {
                // `part.image_url ?? part.url`
                let iu = part
                    .get("image_url")
                    .filter(|v| !is_undefined(v) && !v.is_null());
                optional_string(iu.or_else(|| part.get("url")))
            } else if part_type == "image"
                && part
                    .get("source")
                    .map(|s| js_typeof(s) == "string")
                    .unwrap_or(false)
            {
                optional_string(part.get("source"))
            } else {
                None
            };
            let Some(reference) = reference else { continue };

            // `part.filename ?? part.name`
            let explicit_name = {
                let f = part
                    .get("filename")
                    .filter(|v| !is_undefined(v) && !v.is_null());
                optional_string(f.or_else(|| part.get("name")))
            };
            let index = sources.len() + 1;
            let mime_type = mime_from_data_url(&reference).filter(|m| !m.is_empty());
            let fallback = format!("image-{index}.{}", extension_for_image_ref(&reference));
            let name = sanitize_filename(explicit_name.as_deref(), &fallback);

            let mut entry = Map::new();
            entry.insert("kind".into(), Value::String("image".into()));
            entry.insert("ref".into(), Value::String(reference));
            entry.insert("name".into(), Value::String(name));
            if let Some(mime) = mime_type {
                entry.insert("mimeType".into(), Value::String(mime));
            }
            entry.insert("messageIndex".into(), Value::from(message_index as u64));
            entry.insert("partIndex".into(), Value::from(part_index as u64));
            sources.push(Value::Object(entry));
        }
    }
    Ok(sources)
}

/// `fileSourceFromPart(part)` — file/input_file parts → file descriptor.
fn file_source_from_part(part: &Value) -> Result<Value, String> {
    // `filePayload`: isRecord(part.file) ? part.file : part
    let file = match part.get("file") {
        Some(f) if is_record(f) => f,
        _ => part,
    };
    // `file.file_data ?? part.file_data`
    let file_data = {
        let fd = file
            .get("file_data")
            .filter(|v| !is_undefined(v) && !v.is_null());
        fd.or_else(|| part.get("file_data"))
    };
    // `file.mime_type ?? part.mime_type`
    let mime_type = {
        let mt = file
            .get("mime_type")
            .filter(|v| !is_undefined(v) && !v.is_null());
        optional_string(mt.or_else(|| part.get("mime_type"))).map(|m| m.to_lowercase())
    };
    let Some(mut reference) = optional_string(file_data) else {
        return Err(attachment_error(
            "ChatGPT Web file input requires base64 file_data",
        ));
    };
    if !reference.to_lowercase().starts_with("data:") {
        let base = mime_type
            .clone()
            .unwrap_or_else(|| "application/octet-stream".to_string());
        reference = format!("data:{base};base64,{reference}");
    }
    // `file.filename ?? part.filename`
    let explicit_name = {
        let f = file
            .get("filename")
            .filter(|v| !is_undefined(v) && !v.is_null());
        optional_string(f.or_else(|| part.get("filename")))
    };
    let name = sanitize_filename(explicit_name.as_deref(), "attachment.bin");

    let mut entry = Map::new();
    entry.insert("kind".into(), Value::String("file".into()));
    entry.insert("ref".into(), Value::String(reference));
    entry.insert("name".into(), Value::String(name));
    if let Some(mime) = mime_type {
        entry.insert("mimeType".into(), Value::String(mime));
    }
    Ok(Value::Object(entry))
}

/// `extractFileAttachmentSources(messages)`.
fn extract_file_attachment_sources(messages: &[Value]) -> Result<Vec<Value>, String> {
    let mut sources: Vec<Value> = Vec::new();
    for message in messages {
        let content = match message.get("content") {
            Some(Value::Array(items)) => items,
            _ => continue,
        };
        for part in content {
            if !is_record(part) {
                continue;
            }
            let part_type = optional_string(part.get("type"))
                .map(|t| t.to_lowercase())
                .unwrap_or_default();
            if part_type == "file" || part_type == "input_file" {
                sources.push(file_source_from_part(part)?);
            }
        }
    }
    Ok(sources)
}

// ---- public exports ------------------------------------------------------------

/// Port of `isChatGptWebAttachmentContentPart`
/// (`open-sse/executors/chatgpt-web/attachments.js:92`).
pub fn is_chat_gpt_web_attachment_content_part(
    value: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // `typeof value === "string"` — marker strings count.
    if js_typeof(&value) == "string" {
        let units = value_units(&value).unwrap_or_default();
        let lowered = units_to_string(&units).to_lowercase();
        return Ok(Value::Bool(lowered.starts_with("data:image/")));
    }
    if !is_record(&value) {
        return Ok(Value::Bool(false));
    }
    let part_type = optional_string(value.get("type"))
        .map(|t| t.to_lowercase())
        .unwrap_or_default();
    Ok(Value::Bool(
        ["file", "image", "image_url", "input_file", "input_image"].contains(&part_type.as_str()),
    ))
}

/// Port of `extractChatGptWebAttachmentSources`
/// (`open-sse/executors/chatgpt-web/attachments.js:140`).
///
/// `(messages || []).entries()` — only a real JS Array has `.entries()`;
/// every other truthy value raises the recorded TypeError.
pub fn extract_chat_gpt_web_attachment_sources(
    messages: serde_json::Value,
) -> Result<serde_json::Value, String> {
    const MAX_ATTACHMENTS: usize = 10;
    // `messages || []` then `.entries()` — falsy -> empty array; anything
    // truthy that is not an Array has no `.entries` method.
    let list: &[Value] = if js_falsy(&messages) {
        &[]
    } else {
        match &messages {
            Value::Array(items) => items,
            _ => {
                return Err(
                    "TypeError: (messages || []).entries is not a function or its return value is not iterable"
                        .to_string(),
                )
            }
        }
    };

    let mut sources = extract_image_attachment_sources(list)?;
    sources.extend(extract_file_attachment_sources(list)?);
    if sources.len() > MAX_ATTACHMENTS {
        return Err(attachment_error(&format!(
            "ChatGPT Web accepts at most {MAX_ATTACHMENTS} attachments per request"
        )));
    }
    Ok(Value::Array(sources))
}

/// JS truthiness for the `messages || []` guard.
fn js_falsy(v: &Value) -> bool {
    match js_typeof(v) {
        "undefined" => true,
        "object" => v.is_null(),
        "boolean" => !v.as_bool().unwrap_or(false),
        "number" => {
            let n = js_values::js::as_number(v).unwrap_or(f64::NAN);
            n == 0.0 || n.is_nan()
        }
        "string" => value_units(v).map(|u| u.is_empty()).unwrap_or(false),
        _ => false,
    }
}
