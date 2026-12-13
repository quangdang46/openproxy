#![forbid(unsafe_code)]

// crate cannot carry `#![forbid(unsafe_code)]` until that feature is gone.

use serde_json::{Map, Value, json};

const GROK_VIDEO_RESOLUTION: &str = "480p";
const DEFAULT_ASPECT_RATIO: &str = "16:9";
const DEFAULT_DURATION: f64 = 6.0;
const MAX_VIDEO_URL_CANDIDATES: usize = 9;

/// Input to [`build_grok_video_payload`]; models the JS destructuring
/// `{ prompt, size, duration }`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GrokVideoInput {
    /// Verbatim prompt value (JS original interpolates it with
    /// `String(prompt)` in `message` and inserts it raw in
    /// `mediaGenInput.textToVideo.prompt`).
    pub prompt: Option<Value>,
    /// Aspect-ratio candidate, e.g. `"16:9"`; JS `String(size || "")`.
    pub size: Option<Value>,
    /// Duration candidate; JS `Number(duration)` with a positive-finite
    /// guard and `6` fallback.
    pub duration: Option<Value>,
}

impl GrokVideoInput {
    /// Extract the three properties from a plain JS-shaped object.
    /// `None` models JS `undefined` for each member.
    pub fn from_value(value: &Value) -> Self {
        let object = value.as_object();
        Self {
            prompt: object.and_then(|o| o.get("prompt")).cloned(),
            size: object.and_then(|o| o.get("size")).cloned(),
            duration: object.and_then(|o| o.get("duration")).cloned(),
        }
    }
}

/// Typed result of [`build_grok_video_payload`].
#[derive(Debug, Clone, PartialEq)]
pub struct GrokVideoPayload {
    pub prompt: Option<Value>,
    pub message: String,
    pub aspect_ratio: String,
    pub duration: f64,
}

impl GrokVideoPayload {
    /// The JS-shaped request body, with the exact key insertion order of
    /// `oracle.mjs`.
    pub fn to_value(&self) -> Value {
        let mut text_to_video = Map::new();
        text_to_video.insert(
            "prompt".into(),
            self.prompt.clone().unwrap_or_else(undefined),
        );
        text_to_video.insert("aspectRatio".into(), json!(self.aspect_ratio));
        text_to_video.insert("duration".into(), js_number(self.duration));
        text_to_video.insert("resolutionName".into(), json!(GROK_VIDEO_RESOLUTION));

        let mut media_gen_input = Map::new();
        media_gen_input.insert("textToVideo".into(), Value::Object(text_to_video));

        let mut response_metadata = Map::new();
        response_metadata.insert("experiments".into(), json!([]));
        response_metadata.insert("modelConfigOverride".into(), json!({"modelMap": {}}));

        let mut out = Map::new();
        out.insert("modelName".into(), json!("imagine-video-gen"));
        out.insert("message".into(), json!(self.message));
        out.insert("enableImageStreaming".into(), json!(true));
        out.insert("enableSideBySide".into(), json!(true));
        out.insert("sendFinalMetadata".into(), json!(true));
        out.insert("responseMetadata".into(), Value::Object(response_metadata));
        out.insert("mediaGenInput".into(), Value::Object(media_gen_input));
        out.insert("kind".into(), json!("CONVERSATION_KIND_IMAGINE"));
        Value::Object(out)
    }
}

/// One chat message accepted by [`parse_open_ai_messages`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChatMessage {
    pub role: Option<String>,
    pub content: Option<MessageContent>,
}

/// `msg.content`: a string or an array of `{ type, text }` parts.
#[derive(Debug, Clone, PartialEq)]
pub enum MessageContent {
    Text(String),
    Parts(Vec<MessagePart>),
}

/// One array-content part. Only `type == "text"` parts contribute.
#[derive(Debug, Clone, PartialEq)]
pub struct MessagePart {
    pub part_type: Option<String>,
    pub text: Option<String>,
}

/// JS `String(v)` for the raw values the typed inputs carry.
fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| match x {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// JS `Number(v)`; only finite results matter for the duration guard.
fn js_number_value(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => js_string_to_number(s),
        // Number(array) = Number(array.join(",")); nested arrays recurse.
        Value::Array(items) => js_string_to_number(
            &items
                .iter()
                .map(|x| match x {
                    Value::Null => String::new(),
                    Value::String(s) => s.clone(),
                    other => js_string(other),
                })
                .collect::<Vec<_>>()
                .join(","),
        ),
        Value::Object(_) => f64::NAN,
    }
}

/// JS `Number(string)` with radix-literal handling; V8's exact grammar is
fn js_string_to_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    let radix_parsed = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        i128::from_str_radix(h, 16).ok().map(|v| v as f64)
    } else if let Some(b) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        i128::from_str_radix(b, 2).ok().map(|v| v as f64)
    } else if let Some(o) = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")) {
        i128::from_str_radix(o, 8).ok().map(|v| v as f64)
    } else {
        None
    };
    if let Some(v) = radix_parsed {
        return v;
    }
    let (neg, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    match rest.parse::<f64>() {
        Ok(v) => {
            if neg {
                -v
            } else {
                v
            }
        }
        Err(_) => f64::NAN,
    }
}

/// JS number as `serde_json::Value` with V8 integer rendering.
fn js_number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        Value::from(n as i64)
    } else {
        Value::from(n)
    }
}

fn undefined() -> Value {
    json!({"$undefined": true})
}

/// Whether `s` is a canonical `^\d{1,2}:\d{1,2}$` aspect ratio.
fn is_aspect_ratio(s: &str) -> bool {
    let mut parts = s.split(':');
    let valid_part = |p: Option<&str>| {
        p.is_some_and(|p| !p.is_empty() && p.len() <= 2 && p.bytes().all(|b| b.is_ascii_digit()))
    };
    valid_part(parts.next()) && valid_part(parts.next()) && parts.next().is_none()
}

/// Whether `s` contains `.mp4` followed by `?`, `#` or end (case-insensitive).
fn is_mp4_url(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower
        .match_indices(".mp4")
        .any(|(i, _)| matches!(lower.as_bytes().get(i + 4), None | Some(b'?') | Some(b'#')))
}

/// JS `String.prototype.trim` — WhiteSpace + LineTerminator + U+FEFF.
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// Build the Grok Imagine video request body.
pub fn build_grok_video_payload(input: &GrokVideoInput) -> GrokVideoPayload {
    let size_text = input
        .size
        .as_ref()
        .filter(|v| js_truthy(v))
        .map(js_string)
        .unwrap_or_default();
    let aspect_ratio = if is_aspect_ratio(&size_text) {
        input.size.as_ref().map(js_string).unwrap_or_default()
    } else {
        DEFAULT_ASPECT_RATIO.to_string()
    };

    let duration = input
        .duration
        .as_ref()
        .map(js_number_value)
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(DEFAULT_DURATION);

    let message = format!(
        "{} --mode=custom",
        input
            .prompt
            .as_ref()
            .map(js_string)
            .unwrap_or_else(|| "undefined".into())
    );
    GrokVideoPayload {
        prompt: input.prompt.clone(),
        message,
        aspect_ratio,
        duration,
    }
}

/// Plain-JSON JS truthiness.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Depth-first walk of the parsed NDJSON value; collects up to 9 mp4 URLs.
fn visit_video_url(value: &Value, found: &mut Vec<String>) {
    if found.len() > MAX_VIDEO_URL_CANDIDATES {
        return;
    }
    match value {
        Value::String(s) => {
            if is_mp4_url(s) {
                found.push(s.clone());
                return;
            }
            let trimmed = js_trim(s);
            if (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
            {
                visit_video_url(&parsed, found);
            }
        }
        Value::Array(items) => {
            for item in items {
                visit_video_url(item, found);
            }
        }
        Value::Object(o) => {
            // Object.values: canonical integer keys ascending, then the
            // remaining keys in insertion order (serde_json preserve_order).
            let mut indexed: Vec<(u64, &Value)> = Vec::new();
            let mut rest: Vec<&Value> = Vec::new();
            for (key, val) in o {
                if let Some(index) = canonical_array_index(key) {
                    indexed.push((index, val));
                } else {
                    rest.push(val);
                }
            }
            indexed.sort_by_key(|(index, _)| *index);
            for val in indexed.into_iter().map(|(_, val)| val).chain(rest) {
                visit_video_url(val, found);
            }
        }
        _ => {}
    }
}

fn canonical_array_index(key: &str) -> Option<u64> {
    if key.is_empty()
        || key.len() > 10
        || !key.bytes().all(|b| b.is_ascii_digit())
        || (key.len() > 1 && key.starts_with('0'))
    {
        return None;
    }
    key.parse().ok()
}

/// Find the last `.mp4` URL in the Grok NDJSON stream.
///
/// `None` is the JS `null` returned when no candidate exists. The result
/// borrows from `text` because every candidate comes from that text or a
/// JSON string nested inside it.
pub fn find_grok_video_url(text: &str) -> Option<String> {
    let mut found: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let trimmed = js_trim(line);
        if !trimmed.starts_with('{') {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
            visit_video_url(&parsed, &mut found);
        }
    }
    found.pop()
}

/// Render parsed chat messages in the compact Grok prompt format.
pub fn parse_open_ai_messages(messages: &[ChatMessage]) -> String {
    let mut extracted: Vec<(String, String)> = Vec::new();
    for msg in messages {
        let role = match msg.role.as_deref() {
            Some("developer") => "system",
            Some(role) if !role.is_empty() => role,
            _ => "user",
        };
        let content = match &msg.content {
            Some(MessageContent::Text(text)) => text.clone(),
            Some(MessageContent::Parts(parts)) => parts
                .iter()
                .filter(|p| p.part_type.as_deref() == Some("text"))
                .map(|p| p.text.as_deref().unwrap_or(""))
                .collect::<Vec<_>>()
                .join(" "),
            None => String::new(),
        };
        if js_trim(&content).is_empty() {
            continue;
        }
        extracted.push((role.to_string(), content));
    }

    let last_user_idx = extracted
        .iter()
        .rposition(|(role, _)| role == "user")
        .map(|i| i as i64)
        .unwrap_or(-1);

    extracted
        .iter()
        .enumerate()
        .map(|(i, (role, text))| {
            if i as i64 == last_user_idx {
                text.clone()
            } else {
                format!("{role}: {text}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

// ---- ported engine section ----
use std::sync::LazyLock;

use js_values::js;
static ASPECT_RATIO_PATTERN: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^\d{1,2}:\d{1,2}$").expect("valid regex"));

static MP4_PATTERN: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)\.mp4(\?|#|$)").expect("valid regex"));

// ─── buildGrokVideoPayload ───────────────────────────────────────────────────

/// Port of `buildGrokVideoPayload` (`oracle.mjs`): destructures
/// `{ prompt, size, duration }` (primitives box to `undefined` props; `null`/
/// `undefined` throw the V8 destructure TypeError).
pub fn build_grok_video_payload_value(arg0: Value) -> Result<Value, String> {
    // Object destructuring: `null`/`undefined` throw the V8 TypeError;
    // primitives and arrays box to objects with no own props → all `undefined`.
    if matches!(arg0, Value::Null) {
        return Err("Cannot destructure property 'prompt' of 'object null' as it is null.".into());
    }
    if js::is_undef(&arg0) {
        return Err(
            "Cannot destructure property 'prompt' of 'undefined' as it is undefined.".into(),
        );
    }
    let prompt = arg_prop(&arg0, "prompt")
        .cloned()
        .unwrap_or_else(js::undefined);
    let size = arg_prop(&arg0, "size")
        .cloned()
        .unwrap_or_else(js::undefined);
    let duration = arg_prop(&arg0, "duration")
        .cloned()
        .unwrap_or_else(js::undefined);

    // `aspectRatio = /^\d{1,2}:\d{1,2}$/.test(String(size || "")) ? String(size) : "16:9"`
    let size_string = if js::js_truthy(&size) {
        js::js_to_string(&size)
    } else {
        String::new()
    };
    let aspect_ratio = if ASPECT_RATIO_PATTERN.is_match(&size_string) {
        js::js_to_string(&size)
    } else {
        "16:9".to_string()
    };

    // `duration: Number.isFinite(Number(duration)) && Number(duration) > 0 ? Number(duration) : 6`
    let dur_num = js::to_number(&duration);
    let duration_out = if dur_num.is_finite() && dur_num > 0.0 {
        dur_num
    } else {
        6.0
    };

    let mut text_to_video = Map::new();
    text_to_video.insert("prompt".to_string(), prompt.clone());
    text_to_video.insert("aspectRatio".to_string(), json!(aspect_ratio));
    text_to_video.insert("duration".to_string(), js::number(duration_out));
    text_to_video.insert("resolutionName".to_string(), json!("480p"));

    let mut media_gen_input = Map::new();
    media_gen_input.insert("textToVideo".to_string(), Value::Object(text_to_video));

    let mut model_config_override = Map::new();
    model_config_override.insert("modelMap".to_string(), json!({}));
    let mut response_metadata = Map::new();
    response_metadata.insert("experiments".to_string(), json!([]));
    response_metadata.insert(
        "modelConfigOverride".to_string(),
        Value::Object(model_config_override),
    );

    let mut out = Map::new();
    out.insert("modelName".to_string(), json!("imagine-video-gen"));
    out.insert(
        "message".to_string(),
        json!(format!(
            "{} --mode=custom",
            js::js_to_string_opt(Some(&prompt))
        )),
    );
    out.insert("enableImageStreaming".to_string(), json!(true));
    out.insert("enableSideBySide".to_string(), json!(true));
    out.insert("sendFinalMetadata".to_string(), json!(true));
    out.insert(
        "responseMetadata".to_string(),
        Value::Object(response_metadata),
    );
    out.insert("mediaGenInput".to_string(), Value::Object(media_gen_input));
    out.insert("kind".to_string(), json!("CONVERSATION_KIND_IMAGINE"));
    Ok(Value::Object(out))
}

fn arg_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) if !js::is_undef(v) => o.get(key),
        _ => None,
    }
}

// ─── findGrokVideoUrl ────────────────────────────────────────────────────────

/// Port of `findGrokVideoUrl` (`oracle.mjs`).
pub fn find_grok_video_url_value(text: Value) -> Result<Value, String> {
    // `String(text)` — `undefined` → "undefined" (js_to_string has no case for
    // the marker and would say "[object Object]").
    let s = if js::is_undef(&text) {
        "undefined".to_string()
    } else {
        js::js_to_string(&text)
    };
    let mut found: Vec<String> = Vec::new();
    for line in s.split('\n') {
        let trimmed = js::js_trim(line);
        if !trimmed.starts_with('{') {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
            visit_grok(&parsed, &mut found);
        }
    }
    Ok(found
        .last()
        .map(|s| Value::String(s.clone()))
        .unwrap_or(Value::Null))
}

fn visit_grok(value: &Value, found: &mut Vec<String>) {
    if found.len() > 8 {
        return;
    }
    match value {
        Value::String(s) => {
            if MP4_PATTERN.is_match(s) {
                found.push(s.clone());
                return;
            }
            let trimmed = js::js_trim(s);
            if (trimmed.starts_with('{') || trimmed.starts_with('['))
                && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
            {
                visit_grok(&parsed, found);
            }
        }
        Value::Array(items) => {
            for item in items {
                visit_grok(item, found);
            }
        }
        Value::Object(o) => {
            // `Object.values` order: array-index keys first, then insertion.
            let mut indexed: Vec<(u64, &Value)> = Vec::new();
            let mut rest: Vec<&Value> = Vec::new();
            for (k, v) in o {
                match js::is_array_index_key(k) {
                    Some(n) => indexed.push((n, v)),
                    None => rest.push(v),
                }
            }
            indexed.sort_by_key(|(n, _)| *n);
            for (_, v) in indexed
                .into_iter()
                .chain(rest.into_iter().map(|v| (u64::MAX, v)))
            {
                visit_grok(v, found);
            }
        }
        _ => {}
    }
}

// ─── parseOpenAIMessages ─────────────────────────────────────────────────────

/// Port of `parseOpenAIMessages` (`oracle.mjs`).
pub fn parse_open_ai_messages_value(messages: Value) -> Result<Value, String> {
    let items = js::js_iterate(&messages)?;
    let mut extracted: Vec<(String, String)> = Vec::new();
    for msg in &items {
        // `msg.role` — null/undefined throw the V8 TypeError.
        let role_prop = prop_or_type_error(msg, "role")?;
        let role_raw = match role_prop {
            Some(r) if js::js_truthy(r) => js::js_to_string(r),
            _ => "user".to_string(),
        };
        let role = if role_raw == "developer" {
            "system".to_string()
        } else {
            role_raw
        };

        let content_prop = prop_or_type_error(msg, "content")?;
        let mut content = String::new();
        if let Some(c) = content_prop {
            if js::js_is_string(c) {
                content = js::string_text(c).unwrap_or_default();
            } else if let Value::Array(parts_arr) = c {
                let mut parts: Vec<String> = Vec::new();
                for part in parts_arr {
                    // `c.type === "text"` — null/undefined elements throw.
                    let t = prop_or_type_error(part, "type")?;
                    if js::strict_eq_str(t, "text") {
                        let txt = prop_or_type_error(part, "text")?;
                        let s = match txt {
                            Some(v) if js::js_truthy(v) => js::js_to_string(v),
                            _ => String::new(),
                        };
                        parts.push(s);
                    }
                }
                content = parts.join(" ");
            }
        }
        if js::js_trim(&content).is_empty() {
            continue;
        }
        extracted.push((role, content));
    }

    let mut last_user_idx: i64 = -1;
    for (i, (role, _)) in extracted.iter().enumerate().rev() {
        if role == "user" {
            last_user_idx = i as i64;
            break;
        }
    }

    let mut parts: Vec<String> = Vec::with_capacity(extracted.len());
    for (i, (role, text)) in extracted.iter().enumerate() {
        if i as i64 == last_user_idx {
            parts.push(text.clone());
        } else {
            parts.push(format!("{role}: {text}"));
        }
    }
    Ok(Value::String(parts.join("\n\n")))
}

/// `obj[key]` on a JS value: `null`/`undefined` throw the V8 TypeError,
/// primitives yield `undefined`.
fn prop_or_type_error<'a>(obj: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    match obj {
        Value::Object(o) if !js::is_undef(obj) => Ok(o.get(key)),
        Value::Null => Err(format!("Cannot read properties of null (reading '{key}')")),
        v if js::is_undef(v) => Err(format!(
            "Cannot read properties of undefined (reading '{key}')"
        )),
        _ => Ok(None),
    }
}
