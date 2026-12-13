#![forbid(unsafe_code)]

// The real API is unsafe-free; the compat bridge retains the scaffold's
// unsafe wire-buffer access, so no crate-level `#![forbid(unsafe_code)]`.

use serde_json::{Map, Value, json};

/// The wire values accepted by Zed's `POST /completions` `provider` field
/// (`js/9router/open-sse/executors/zed.js:39-44`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZedProvider {
    Anthropic,
    OpenAi,
    Google,
    XAi,
}

impl ZedProvider {
    /// The exact string sent to `cloud.zed.dev`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "open_ai",
            Self::Google => "google",
            Self::XAi => "x_ai",
        }
    }

    /// JSON string result, matching the JS return value.
    pub fn to_value(self) -> Value {
        Value::String(self.as_str().to_string())
    }
}

/// One decoded NDJSON line from the Zed completion stream, or `None` for
/// a blank/unparseable line (`unwrapZedLine` returns JS `null`).
#[derive(Debug, Clone, PartialEq)]
pub enum ZedLine {
    Done,
    Event(Value),
    Status(Value),
}

impl ZedLine {
    /// The JS-shaped `{done:true}` / `{event:…}` / `{status:…}` object.
    pub fn to_value(&self) -> Value {
        let key = match self {
            Self::Done => return json!({ "done": true }),
            Self::Event(_) => "event",
            Self::Status(_) => "status",
        };
        let value = match self {
            Self::Event(v) | Self::Status(v) => v,
            Self::Done => unreachable!(),
        };
        let mut out = Map::new();
        out.insert(key.to_string(), value.clone());
        Value::Object(out)
    }
}

/// Error from `.replace` on a non-string `line`, with the V8 message
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnwrapError {
    Null,
    Undefined,
    NotAString,
}

impl UnwrapError {
    /// The bare `Error.message` from the JS original.
    pub fn message(self) -> &'static str {
        match self {
            Self::Null => "Cannot read properties of null (reading 'replace')",
            Self::Undefined => "Cannot read properties of undefined (reading 'replace')",
            Self::NotAString => "line.replace is not a function",
        }
    }
}

impl std::fmt::Display for UnwrapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for UnwrapError {}

/// A normalized Zed NDJSON status frame.
#[derive(Debug, Clone, PartialEq)]
pub enum ZedStatus {
    /// JS `null` (falsy input, number/boolean, or absent).
    None,
    /// `{type: s}` for string statuses.
    Typed(String),
    /// The original object, unchanged (`Object.keys` empty or first key
    /// non-object-valued).
    Object(Value),
    /// `{type: key, ...status[key]}`.
    Spreading { key: String, spread: Value },
}

impl ZedStatus {
    /// The JS-shaped result, including spread key order.
    pub fn to_value(&self) -> Value {
        match self {
            Self::None => Value::Null,
            Self::Typed(s) => {
                let mut out = Map::new();
                out.insert("type".into(), Value::String(s.clone()));
                Value::Object(out)
            }
            Self::Object(v) => v.clone(),
            Self::Spreading { key, spread } => {
                let mut out = Map::new();
                out.insert("type".into(), Value::String(key.clone()));
                if let Some(entries) = spread_entries(spread) {
                    for (k, v) in entries {
                        out.insert(k, v);
                    }
                }
                Value::Object(out)
            }
        }
    }
}

/// `String(v || "").toLowerCase()` for plain JSON. `None` is JS
/// `undefined`; `Some(Null)` is falsy → `""`.
fn lowered_string(v: Option<&Value>) -> String {
    let s = match v {
        Some(v @ Value::String(s)) if truthy(v) => s.clone(),
        Some(v) if truthy(v) => js_string(v),
        _ => String::new(),
    };
    s.to_lowercase()
}

/// JS truthiness on plain JSON.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// JS `String(v)` for the plain JSON value kinds. Object coercion (custom
/// `toString`/`valueOf`) is unrepresentable; plain objects →
/// `[object Object]`.
fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(_) => serde_json::to_string(v).unwrap_or_default(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `normalizeZedProvider(value, model)` — explicit provider spelling wins,
/// otherwise infer from the model name (`zed.js:46-58`).
///
/// `None` models the JS `undefined` (e.g. a missing catalog `raw.provider`).
pub fn normalize_zed_provider(value: Option<&Value>, model: Option<&Value>) -> ZedProvider {
    let raw = lowered_string(value);
    match raw.as_str() {
        "anthropic" => return ZedProvider::Anthropic,
        "openai" | "open_ai" => return ZedProvider::OpenAi,
        "google" | "gemini" => return ZedProvider::Google,
        "xai" | "x_ai" | "x-ai" => return ZedProvider::XAi,
        _ => {}
    }
    let m = lowered_string(model);
    if m.contains("claude") {
        ZedProvider::Anthropic
    } else if m.contains("gemini") {
        ZedProvider::Google
    } else if m.contains("grok") || m.contains("xai") {
        ZedProvider::XAi
    } else {
        ZedProvider::OpenAi
    }
}

/// JS `String.prototype.trim` whitespace set (includes U+FEFF, excludes
/// U+0085), used by both `trim()` and `trimStart()` in the source.
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| {
        c.is_ascii_whitespace()
            || matches!(
                c,
                '\u{feff}' | '\u{1680}' | '\u{2000}'
                    ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
            )
    })
}

/// `unwrapZedLine(line)` — decode one line of the Zed NDJSON stream
/// (`zed.js:118-135`). A `None` argument models JS `undefined` (which
/// throws on `.replace`).
pub fn unwrap_zed_line(line: Option<&Value>) -> Result<Option<ZedLine>, UnwrapError> {
    let Value::String(line) = line.ok_or(UnwrapError::Undefined)? else {
        return Err(match line {
            Some(Value::Null) => UnwrapError::Null,
            Some(_) => UnwrapError::NotAString,
            None => UnwrapError::Undefined,
        });
    };
    // `line.replace(/\r$/, "")` — exactly one trailing CR, not a trim of all.
    let text = line.strip_suffix('\r').unwrap_or(line);
    let mut text = js_trim(text);
    if text.is_empty() {
        return Ok(None);
    }
    if let Some(rest) = text.strip_prefix("data:") {
        text = js_trim(rest);
    }
    if text == "[DONE]" {
        return Ok(Some(ZedLine::Done));
    }
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return Ok(None);
    };
    if let Value::Object(o) = &parsed
        && truthy(&parsed)
    {
        if let Some(v) = o.get("event") {
            return Ok(Some(ZedLine::Event(v.clone())));
        }
        if let Some(v) = o.get("status") {
            return Ok(Some(ZedLine::Status(v.clone())));
        }
    }
    Ok(Some(ZedLine::Event(parsed)))
}

/// `Object.keys` order: canonical array-index keys ascending, then the
/// remaining keys in insertion order. `serde_json` with `preserve_order`
/// keeps insertion order in the `Map`.
fn first_key_js_order(map: &Map<String, Value>) -> Option<(&str, &Value)> {
    let mut indexed: Option<(u64, &str, &Value)> = None;
    let mut first_rest: Option<(&str, &Value)> = None;
    for (k, v) in map {
        match array_index_key(k) {
            Some(n) if indexed.is_none_or(|(best, _, _)| n < best) => indexed = Some((n, k, v)),
            Some(_) => {}
            None if first_rest.is_none() => first_rest = Some((k, v)),
            None => {}
        }
    }
    indexed.map(|(_, k, v)| (k, v)).or(first_rest)
}

/// Canonical array-index key (JS `ToString(ToUint32(n)) === key`), with
/// `n < 2^32-1`.
fn array_index_key(key: &str) -> Option<u64> {
    if key.is_empty() || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    let n = key.parse::<u64>().ok()?;
    (n < u32::MAX as u64).then_some(n)
}

/// `{...src}` object spread over plain JSON: objects use JS key order,
/// arrays spread to index keys; other values (including `null`) spread to
/// nothing but still count as `typeof "object"` in `normalize_status`.
fn spread_entries(src: &Value) -> Option<Vec<(String, Value)>> {
    match src {
        Value::Object(o) => Some(
            first_key_js_order(o)
                .map(|_| {
                    // Reuse JS ordering for the whole map, not just the first key.
                    let mut indexed: Vec<(u64, &String, &Value)> = Vec::new();
                    let mut rest: Vec<(&String, &Value)> = Vec::new();
                    for (k, v) in o {
                        match array_index_key(k) {
                            Some(n) => indexed.push((n, k, v)),
                            None => rest.push((k, v)),
                        }
                    }
                    indexed.sort_by_key(|(n, _, _)| *n);
                    indexed
                        .into_iter()
                        .map(|(_, k, v)| (k.clone(), v.clone()))
                        .chain(rest.into_iter().map(|(k, v)| (k.clone(), v.clone())))
                        .collect()
                })
                .unwrap_or_default(),
        ),
        Value::Array(a) => Some(
            a.iter()
                .enumerate()
                .map(|(i, v)| (i.to_string(), v.clone()))
                .collect(),
        ),
        _ => None,
    }
}

/// `typeof v === "object"` for plain JSON — `null` and arrays count.
fn is_js_object(v: &Value) -> bool {
    matches!(v, Value::Object(_) | Value::Array(_) | Value::Null)
}

/// `normalizeStatus(status)` — normalize a Zed NDJSON status frame
/// (`zed.js:137-146`).
pub fn normalize_status(status: &Value) -> ZedStatus {
    if !truthy(status) {
        return ZedStatus::None;
    }
    if let Value::String(s) = status {
        return ZedStatus::Typed(s.clone());
    }
    if !matches!(status, Value::Object(_) | Value::Array(_)) {
        return ZedStatus::None;
    }
    let keys: Map<String, Value> = match status {
        Value::Object(o) => o.clone(),
        Value::Array(a) => a
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        _ => unreachable!(),
    };
    if let Some((key, value)) = first_key_js_order(&keys)
        && !key.is_empty()
        && is_js_object(value)
    {
        return ZedStatus::Spreading {
            key: key.to_string(),
            spread: value.clone(),
        };
    }
    ZedStatus::Object(status.clone())
}

// ---- ported engine section ----

use js_values::js;
// ─── normalizeZedProvider ────────────────────────────────────────────────────

/// Port of `normalizeZedProvider` (`oracle.mjs`).
pub fn normalize_zed_provider_value(value: Value, model: Value) -> Result<Value, String> {
    // `String(value || "").toLowerCase()`
    let raw = lowered_string_value(&value);
    let provider = if raw == "anthropic" {
        "anthropic"
    } else if raw == "openai" || raw == "open_ai" {
        "open_ai"
    } else if raw == "google" || raw == "gemini" {
        "google"
    } else if raw == "xai" || raw == "x_ai" || raw == "x-ai" {
        "x_ai"
    } else {
        let m = lowered_string_value(&model);
        if m.contains("claude") {
            "anthropic"
        } else if m.contains("gemini") {
            "google"
        } else if m.contains("grok") || m.contains("xai") {
            "x_ai"
        } else {
            "open_ai"
        }
    };
    Ok(json!(provider))
}

/// `String(v || "").toLowerCase()`.
fn lowered_string_value(v: &Value) -> String {
    let s = if js::js_truthy(v) {
        js::js_to_string(v)
    } else {
        String::new()
    };
    s.to_lowercase()
}

// ─── unwrapZedLine ───────────────────────────────────────────────────────────

/// Port of `unwrapZedLine` (`oracle.mjs`).
pub fn unwrap_zed_line_value(line: Value) -> Result<Value, String> {
    if matches!(line, Value::Null) {
        return Err("Cannot read properties of null (reading 'replace')".into());
    }
    if js::is_undef(&line) {
        return Err("Cannot read properties of undefined (reading 'replace')".into());
    }
    if !js::js_is_string(&line) {
        return Err("line.replace is not a function".into());
    }
    let mut text = js::string_text(&line).unwrap_or_default();
    // `line.replace(/\r$/, "")` — one trailing CR.
    if text.ends_with('\r') {
        text.pop();
    }
    // `.trim()`
    let trimmed = js::js_trim(&text).to_string();
    if trimmed.is_empty() {
        return Ok(Value::Null);
    }
    let mut text = trimmed;
    if text.starts_with("data:") {
        // `text.slice(5).trimStart()` — leading whitespace only.
        let rest = &text[5..];
        text = rest
            .trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
            .to_string();
    }
    if text == "[DONE]" {
        let mut out = Map::new();
        out.insert("done".to_string(), json!(true));
        return Ok(Value::Object(out));
    }
    let parsed = match serde_json::from_str::<Value>(&text) {
        Ok(p) => p,
        Err(_) => return Ok(Value::Null),
    };
    let mut out = Map::new();
    if js::js_truthy(&parsed)
        && let Value::Object(o) = &parsed
    {
        if o.contains_key("event") {
            out.insert(
                "event".to_string(),
                o.get("event").cloned().unwrap_or(Value::Null),
            );
            return Ok(Value::Object(out));
        }
        if o.contains_key("status") {
            out.insert(
                "status".to_string(),
                o.get("status").cloned().unwrap_or(Value::Null),
            );
            return Ok(Value::Object(out));
        }
    }
    out.insert("event".to_string(), parsed);
    Ok(Value::Object(out))
}

// ─── normalizeStatus ─────────────────────────────────────────────────────────

/// `Object.keys(v)` first key in JS order: canonical array-index keys
/// ascending, then insertion order.
fn first_key_js_order_value(map: &Map<String, Value>) -> Option<&String> {
    let mut best_index: Option<(u64, &String)> = None;
    let mut first_rest: Option<&String> = None;
    for k in map.keys() {
        match js::is_array_index_key(k) {
            Some(n) => {
                if best_index.is_none_or(|(bn, _)| n < bn) {
                    best_index = Some((n, k));
                }
            }
            None => {
                if first_rest.is_none() {
                    first_rest = Some(k);
                }
            }
        }
    }
    best_index.map(|(_, k)| k).or(first_rest)
}

/// Single-key transport marker name, if `v` is one.
fn marker_kind(v: &Value) -> Option<&str> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    [
        "$undefined",
        "$utf16",
        "$num",
        "$bigint",
        "$date",
        "$map",
        "$set",
        "$bytes",
        "$buffer",
    ]
    .iter()
    .find(|k| o.contains_key(**k))
    .copied()
}

/// `typeof v === "object"` for values that may carry transport markers:
/// Map/Set/Date/typed-array markers are objects; undefined/number/bigint/
/// string markers are not.
fn is_js_object_type(v: &Value) -> bool {
    match marker_kind(v) {
        Some("$map") | Some("$set") | Some("$date") | Some("$bytes") | Some("$buffer") => true,
        Some(_) => false,
        None => matches!(v, Value::Object(_) | Value::Array(_)),
    }
}

/// Entries of a spreadable JS value in `Object.keys` order: plain objects use
/// JS key order; arrays yield `"0".."n-1"`; Map/Set/Date markers yield none;
/// typed-array markers yield byte indices; `null`/`undefined` yield none.
fn spread_entries_value(v: &Value) -> Vec<(String, Value)> {
    match marker_kind(v) {
        Some("$map") | Some("$set") | Some("$date") => return Vec::new(),
        Some("$bytes") | Some("$buffer") => {
            if let Some(items) = v
                .as_object()
                .and_then(|o| o.values().next())
                .and_then(|x| x.as_array())
            {
                return items
                    .iter()
                    .enumerate()
                    .map(|(i, b)| (i.to_string(), b.clone()))
                    .collect();
            }
            return Vec::new();
        }
        Some(_) => return Vec::new(),
        None => {}
    }
    match v {
        Value::Object(o) if !js::is_undef(v) => {
            // Marker objects for non-plain JS types have no spreadable keys
            // in the recorded domain ($map/$set/$date → {}, typed arrays →
            // indices — handled by callers before reaching here).
            let mut indexed: Vec<(u64, String, Value)> = Vec::new();
            let mut rest: Vec<(String, Value)> = Vec::new();
            for (k, val) in o {
                match js::is_array_index_key(k) {
                    Some(n) => indexed.push((n, k.clone(), val.clone())),
                    None => rest.push((k.clone(), val.clone())),
                }
            }
            indexed.sort_by_key(|(n, _, _)| *n);
            indexed
                .into_iter()
                .map(|(_, k, v)| (k, v))
                .chain(rest)
                .collect()
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        _ => Vec::new(),
    }
}

/// Port of `normalizeStatus` (`oracle.mjs`).
pub fn normalize_status_value(status: Value) -> Result<Value, String> {
    if !js::js_truthy(&status) {
        return Ok(Value::Null);
    }
    // Transport markers for non-plain JS types.
    if let Value::Object(o) = &status
        && o.len() == 1
    {
        if o.contains_key("$num") || o.contains_key("$bigint") {
            // number / bigint → falls through both typeof checks → null.
            return Ok(Value::Null);
        }
        if o.contains_key("$map")
            || o.contains_key("$set")
            || o.contains_key("$date")
            || o.contains_key("$bytes")
            || o.contains_key("$buffer")
        {
            // Map/Set/Date: `Object.keys` is `[]` → `return status`.
            // Typed arrays: index keys hold numbers → `return status`.
            return Ok(status.clone());
        }
    }
    if js::js_is_string(&status) {
        let mut out = Map::new();
        out.insert("type".to_string(), status.clone());
        return Ok(Value::Object(out));
    }
    if js::js_truthy(&status) && matches!(status, Value::Object(_) | Value::Array(_)) {
        // `typeof status === "object"` — arrays included.
        let keys_owner: Option<Map<String, Value>> = match &status {
            Value::Object(o) => Some(o.clone()),
            Value::Array(items) => {
                let mut m = Map::new();
                for (i, v) in items.iter().enumerate() {
                    m.insert(i.to_string(), v.clone());
                }
                Some(m)
            }
            _ => None,
        };
        let owner = keys_owner.unwrap_or_default();
        let first = first_key_js_order_value(&owner).cloned();
        if let Some(key) = first
            && !key.is_empty()
            && let Some(val) = owner.get(&key)
        {
            // `typeof status[key] === "object"` — null counts,
            // marker objects map to their JS typeof.
            let is_object = is_js_object_type(val) || matches!(val, Value::Null);
            if is_object {
                let mut out = Map::new();
                out.insert("type".to_string(), json!(key));
                // `{ type: key, ...status[key] }` — spread may
                // override `type` (value updated, position kept).
                for (k, v) in spread_entries_value(val) {
                    out.insert(k, v);
                }
                return Ok(Value::Object(out));
            }
        }
        return Ok(status.clone());
    }
    Ok(Value::Null)
}
