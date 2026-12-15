#![forbid(unsafe_code)]

// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::{Map, Value, json};
use std::sync::LazyLock;

// ---- JS-semantics helpers (plain JSON only) --------------------------------

/// JS truthiness for plain JSON values.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Property read: objects only.
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key),
        _ => None,
    }
}

/// `String(v)` for object-key coercion (`PROVIDERS[v]`), plain JSON.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    js_to_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// String value of a plain-JSON string (the only string-like type in
/// the typed domain).
fn js_str(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s.as_str()),
        _ => None,
    }
}

/// JS strict equality `===` on plain JSON: same-type primitives compare
/// by value; objects/arrays compare by reference identity (`std::ptr`),
/// matching JS semantics for distinct JSON subtrees.
fn strict_eq_val(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(_), _) | (Value::Object(_), _) => std::ptr::eq(a, b),
        _ => false,
    }
}

/// `prop(v,key) === b` where an absent property models JS `undefined`
/// (never `===` a defined value).
fn js_strict_eq(a: Option<&Value>, b: &Value) -> bool {
    a.is_some_and(|x| strict_eq_val(x, b))
}

fn type_error_reading(recv: &str, key: &str) -> String {
    format!("TypeError: Cannot read properties of {recv} (reading '{key}')")
}

fn type_error_not_fn(recv: &str) -> String {
    format!("TypeError: {recv} is not a function")
}

// ---- embedded PROVIDERS -----------------------------------------------------

static PROVIDERS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../providers.json")).expect("providers.json")
});

/// The parsed `providers.json` transport catalog — the single embedded
/// copy. The typed and JS-value lookups below share it, and the server
/// crate reads it through here instead of `include_str!`-ing the same
/// file again (round 54 dedup: each re-embed cost its full size in
/// the binary).
pub fn providers_table() -> &'static Value {
    &PROVIDERS
}

/// `PROVIDERS[key]` — own properties only (see crate docs for the
/// prototype-member note).
fn providers_get(key: &str) -> Option<&Value> {
    PROVIDERS.get(key).filter(|v| !v.is_null())
}

fn providers_lookup(v: &Value) -> Option<Value> {
    providers_get(&js_to_string(v)).cloned()
}

// ---- exports -----------------------------------------------------------------

/// The API type of an `openai-compatible-*` node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiType {
    /// `"chat"` — Chat Completions upstream.
    Chat,
    /// `"responses"` — Responses API upstream.
    Responses,
}

impl ApiType {
    /// The JS string value (`"chat"` / `"responses"`).
    pub fn as_str(self) -> &'static str {
        match self {
            ApiType::Chat => "chat",
            ApiType::Responses => "responses",
        }
    }
}

/// `resolveOpenAICompatibleApiType(provider, credentials)`.
///
/// The stored `credentials.providerSpecificData.apiType` (`"chat"` /
/// `"responses"`, strict string) is authoritative; otherwise a provider
/// string containing `"responses"` selects [`ApiType::Responses`].
/// Everything else is [`ApiType::Chat`].
pub fn resolve_openai_compatible_api_type(
    provider: &Value,
    credentials: &Value,
) -> Result<ApiType, String> {
    // `credentials?.providerSpecificData?.apiType`
    let stored = prop(credentials, "providerSpecificData").and_then(|psd| prop(psd, "apiType"));
    if let Some(s) = stored
        && let Value::String(s) = s
        && (s == "chat" || s == "responses")
    {
        return Ok(if s == "responses" {
            ApiType::Responses
        } else {
            ApiType::Chat
        });
    }
    // `typeof provider === "string" && provider.includes("responses")`
    if let Some(p) = js_str(provider)
        && p.contains("responses")
    {
        return Ok(ApiType::Responses);
    }
    Ok(ApiType::Chat)
}

/// `detectFormat(body)` — sniff the client request format.
///
/// `body` must be a plain JSON object; `null` reproduces the JS
/// `TypeError` (see crate docs for the `undefined` divergence).
pub fn detect_format(body: &Value) -> Result<String, String> {
    if body.is_null() {
        return Err(type_error_reading("null", "input"));
    }

    // `body.input && (Array.isArray || typeof string) && !body.messages`
    if let Some(inp) = prop(body, "input")
        && js_truthy(inp)
        && (inp.is_array() || js_str(inp).is_some())
        && !prop(body, "messages").is_some_and(js_truthy)
    {
        return Ok("openai-responses".to_string());
    }

    // `body.request?.contents && body.userAgent === "antigravity"`
    if let Some(rc) = prop(body, "request").and_then(|r| prop(r, "contents"))
        && js_truthy(rc)
        && js_strict_eq(prop(body, "userAgent"), &json!("antigravity"))
    {
        return Ok("antigravity".to_string());
    }

    // `body.contents && Array.isArray(body.contents)`
    if let Some(c) = prop(body, "contents")
        && js_truthy(c)
        && c.is_array()
    {
        return Ok("gemini".to_string());
    }

    // OpenAI-specific indicators — mixed truthy / !==undefined checks.
    let openai_indicators = [
        ("stream_options", true),
        ("response_format", true),
        ("logprobs", false),
        ("top_logprobs", false),
        ("n", false),
        ("presence_penalty", false),
        ("frequency_penalty", false),
        ("logit_bias", true),
        ("user", true),
    ];
    for (key, truthy_check) in openai_indicators {
        let v = prop(body, key);
        let hit = if truthy_check {
            v.is_some_and(js_truthy)
        } else {
            v.is_some()
        };
        if hit {
            return Ok("openai".to_string());
        }
    }

    // Claude block.
    if let Some(m) = prop(body, "messages")
        && js_truthy(m)
        && let Value::Array(arr) = m
    {
        let first = arr.first();
        if let Some(fc) = first.and_then(|f| prop(f, "content"))
            && js_truthy(fc)
            && let Value::Array(content) = fc
        {
            let fc_type = content.first().and_then(|c| prop(c, "type"));
            if js_strict_eq(fc_type, &json!("text")) && !model_includes_slash(body)? {
                if prop(body, "system").is_some_and(js_truthy)
                    || prop(body, "anthropic_version").is_some_and(js_truthy)
                {
                    return Ok("claude".to_string());
                }
                // Three eager `.some()` passes — each stops at first
                // match, each throws on a null element it reaches.
                let has_claude_image = some_pass(content, |c| {
                    js_strict_eq(prop(c, "type"), &json!("image"))
                        && js_strict_eq(
                            prop(prop(c, "source").unwrap_or(&Value::Null), "type"),
                            &json!("base64"),
                        )
                })?;
                let has_openai_image = some_pass(content, |c| {
                    js_strict_eq(prop(c, "type"), &json!("image_url"))
                        && prop(c, "image_url")
                            .and_then(|iu| prop(iu, "url"))
                            .is_some_and(js_truthy)
                })?;
                let has_claude_tool = some_pass(content, |c| {
                    js_strict_eq(prop(c, "type"), &json!("tool_use"))
                        || js_strict_eq(prop(c, "type"), &json!("tool_result"))
                })?;
                if has_claude_image {
                    return Ok("claude".to_string());
                }
                if has_openai_image {
                    return Ok("openai".to_string());
                }
                if has_claude_tool {
                    return Ok("claude".to_string());
                }
            }
        }
        // `body.system !== undefined || body.anthropic_version` (truthy)
        if prop(body, "system").is_some() || prop(body, "anthropic_version").is_some_and(js_truthy)
        {
            return Ok("claude".to_string());
        }
    }

    Ok("openai".to_string())
}

/// `arr.some(pred)` with `c.type` throwing on null elements (V8 message).
fn some_pass(arr: &[Value], pred: impl Fn(&Value) -> bool) -> Result<bool, String> {
    for c in arr {
        if c.is_null() {
            return Err(type_error_reading("null", "type"));
        }
        if pred(c) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `body.model?.includes("/")` — absent/`null` → false; strings search;
/// arrays use `Array.prototype.includes`; other values throw
/// `includes is not a function`.
fn model_includes_slash(body: &Value) -> Result<bool, String> {
    let Some(model) = prop(body, "model") else {
        return Ok(false);
    };
    if model.is_null() {
        return Ok(false);
    }
    if let Value::String(s) = model {
        return Ok(s.contains('/'));
    }
    if let Value::Array(a) = model {
        // Array.prototype.includes — SameValueZero vs "/"
        return Ok(a.iter().any(|x| matches!(x, Value::String(s) if s == "/")));
    }
    // V8 reports the optional-chain call site verbatim.
    Err(type_error_not_fn("body.model?.includes"))
}

/// `isLastMessageFromUser(body)`.
pub fn is_last_message_from_user(body: &Value) -> Result<bool, String> {
    if body.is_null() {
        return Err(type_error_reading("null", "messages"));
    }
    // `body.messages || body.contents`
    let messages = {
        let m = prop(body, "messages");
        match m {
            Some(v) if js_truthy(v) => v,
            _ => match prop(body, "contents") {
                Some(v) => v,
                None => &Value::Null,
            },
        }
    };
    // `!messages?.length` — length read on any value
    let len = js_length(messages);
    if !len.as_ref().is_some_and(js_truthy) {
        return Ok(true);
    }
    // `messages[messages.length - 1]`
    let last = index_get(messages, len_index(messages)?);
    // `lastMsg?.role === "user"`
    Ok(js_strict_eq(
        last.and_then(|l| prop(l, "role")),
        &json!("user"),
    ))
}

/// JS `.length` as a Value-ish: strings→UTF-16 unit count, arrays→len,
/// objects→`length` property, others→`None` (JS `undefined`).
fn js_length(v: &Value) -> Option<Value> {
    match v {
        Value::String(s) => Some(json!(s.encode_utf16().count())),
        Value::Array(a) => Some(json!(a.len())),
        Value::Object(m) => m.get("length").cloned(),
        _ => None,
    }
}

/// `messages.length - 1` as a usize index; NaN/negative/non-integer →
/// `None` (JS yields an absent element → `lastMsg?.role` → false).
fn len_index(messages: &Value) -> Result<Option<usize>, String> {
    let Some(lv) = js_length(messages) else {
        return Ok(None);
    };
    let n = js_to_number(&lv);
    if n.is_nan() || n < 1.0 || n.fract() != 0.0 {
        return Ok(None);
    }
    Ok(Some((n - 1.0) as usize))
}

/// JS `Number(v)` approximation shared with the scaffold port: null→0,
/// bool→0/1, number→f64, trimmed string→parse, else NaN.
fn js_to_number(v: &Value) -> f64 {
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
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        _ => f64::NAN,
    }
}

/// `messages[i]` — arrays by index, objects by property `"i"`, others →
/// absent (a string element's `.role` is `undefined` anyway).
fn index_get(v: &Value, i: Option<usize>) -> Option<&Value> {
    let i = i?;
    match v {
        Value::Array(a) => a.get(i),
        Value::Object(m) => m.get(&i.to_string()),
        _ => None,
    }
}

/// `hasThinkingConfig(body)`.
pub fn has_thinking_config(body: &Value) -> Result<bool, String> {
    if body.is_null() {
        return Err(type_error_reading("null", "reasoning_effort"));
    }
    let re = prop(body, "reasoning_effort");
    let thinking_type = prop(body, "thinking").and_then(|t| prop(t, "type"));
    Ok(re.is_some_and(js_truthy) || js_strict_eq(thinking_type, &json!("enabled")))
}

/// `normalizeThinkingConfig(body)` — returns the body with `thinking`
/// deleted when the last message is neither from the user nor a tool
/// result. (The JS original mutates `body` in place; see crate docs.)
pub fn normalize_thinking_config(body: &Value) -> Result<Value, String> {
    if body.is_null() {
        return Err(type_error_reading("null", "messages"));
    }
    // `body.messages?.[body.messages.length - 1]` — `messages` only,
    // no `contents` fallback (unlike `is_last_message_from_user`).
    let last_message = {
        let msgs = prop(body, "messages");
        match msgs {
            Some(m) => {
                let idx = len_index(m)?;
                index_get(m, idx)
            }
            None => None,
        }
    };
    let last_role_tool = last_message
        .and_then(|m| prop(m, "role"))
        .is_some_and(|r| js_str(r) == Some("tool"));
    // `!isLastMessageFromUser(body) && lastMessage?.role !== "tool"`
    let is_last = is_last_message_from_user(body)?;
    let mut work = body.clone();
    if !is_last && !last_role_tool {
        // `delete body.thinking` — rebuild preserving key order.
        if let Value::Object(m) = &mut work
            && m.contains_key("thinking")
        {
            let mut nm = Map::with_capacity(m.len());
            for (k, v) in m.iter() {
                if k != "thinking" {
                    nm.insert(k.clone(), v.clone());
                }
            }
            *m = nm;
        }
    }
    Ok(work)
}

/// `getTargetFormat(provider, credentials)` — the wire format id for a
/// provider (`"openai"`, `"claude"`, `"openai-responses"`, …).
pub fn get_target_format(provider: &Value, credentials: &Value) -> Result<String, String> {
    let p_str = js_str(provider);
    let is_openai_compat = p_str.is_some_and(|s| s.starts_with("openai-compatible-"));
    if is_openai_compat {
        let api = resolve_openai_compatible_api_type(provider, credentials)?;
        return Ok(if api == ApiType::Responses {
            "openai-responses".to_string()
        } else {
            "openai".to_string()
        });
    }
    let is_anthropic_compat = p_str.is_some_and(|s| s.starts_with("anthropic-compatible-"));
    if is_anthropic_compat {
        return Ok("claude".to_string());
    }
    // `PROVIDERS[provider] || PROVIDERS.openai` → `.format || "openai"`
    let entry = providers_lookup(provider).or_else(|| providers_get("openai").cloned());
    let fmt = entry.as_ref().and_then(|e| prop(e, "format"));
    match fmt {
        Some(f) if js_truthy(f) => Ok(js_to_string(f)),
        _ => Ok("openai".to_string()),
    }
}

/// `resolveTransport(provider, sourceFormat)` — the provider's transport
/// entry matching `source_format`, or `None` (JS `null`).
pub fn resolve_transport(provider: &Value, source_format: &Value) -> Result<Option<Value>, String> {
    let config = providers_lookup(provider);
    let transports = config.as_ref().and_then(|c| prop(c, "transports"));
    let Some(Value::Array(ts)) = transports else {
        return Ok(None);
    };
    if ts.is_empty() {
        return Ok(None);
    }
    for t in ts {
        if t.is_null() {
            return Err(type_error_reading("null", "format"));
        }
        if js_strict_eq(prop(t, "format"), source_format) {
            return Ok(Some(t.clone()));
        }
    }
    Ok(None)
}

// ---- ported engine section ----

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn js_truthy_value(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => {
            if let Some(f) = js_values::js::as_number(v) {
                return f != 0.0 && !f.is_nan();
            }
            if let Some(u) = js_values::js::string_units(v) {
                return !u.is_empty();
            }
            !is_undef(v)
        }
    }
}

/// Property read: objects only; `undefined`-valued keys read as absent
/// (matches `obj.k !== undefined` checks used throughout).
fn prop_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !is_undef(x)),
        _ => None,
    }
}

fn js_str_value(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        _ => js_values::js::string_units(v).map(|u| String::from_utf16_lossy(&u)),
    }
}

fn js_strict_eq_value(a: Option<&Value>, b: &Value) -> bool {
    match a {
        None => is_undef(b),
        Some(x) => strict_eq_val_value(x, b),
    }
}

fn strict_eq_val_value(a: &Value, b: &Value) -> bool {
    if is_undef(a) || is_undef(b) {
        return is_undef(a) && is_undef(b);
    }
    match (js_values::js::as_number(a), js_values::js::as_number(b)) {
        (Some(x), Some(y)) => return x == y,
        (Some(_), None) | (None, Some(_)) => return false,
        (None, None) => {}
    }
    match (js_str_value(a), js_str_value(b)) {
        (Some(x), Some(y)) => return x == y,
        (Some(_), None) | (None, Some(_)) => return false,
        (None, None) => {}
    }
    a == b
}

/// JS `String(v)` for object-key coercion (`PROVIDERS_ENGINE[v]`).
fn js_key_string(v: &Value) -> String {
    js_to_string_value(v)
}

fn js_to_string_value(v: &Value) -> String {
    if is_undef(v) {
        return "undefined".to_string();
    }
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() || is_undef(x) {
                    String::new()
                } else {
                    js_to_string_value(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(x) = js_values::js::as_number(v) {
                    return js_values::js::number_to_string(x);
                }
                if let Some(u) = js_values::js::string_units(v) {
                    return String::from_utf16_lossy(&u);
                }
            }
            "[object Object]".to_string()
        }
    }
}

fn type_error_reading_value(recv: &str, key: &str) -> String {
    format!("TypeError: Cannot read properties of {recv} (reading '{key}')")
}

fn type_error_not_fn_value(recv: &str) -> String {
    format!("TypeError: {recv} is not a function")
}

// ---- embedded PROVIDERS_ENGINE -----------------------------------------------------
//
// Same table as the typed `PROVIDERS` above: `js_values::js::from_json`
// on this file produced the identical `Value` (it is a plain
// `serde_json` parse with the recursion limit disabled; the file is
// neither deeply nested nor the `$undefined` marker), so the JS-value
// lookups share the one embedded copy instead of embedding and
// parsing `providers.json` a second time (round 54 dedup). Lookups
// clone out of the table, so sharing it changes no identity
// (`strict_eq_val_value` pointer) semantics.

/// `PROVIDERS_ENGINE[key]` — JS semantics: inherited props (`__proto__`, `constructor`,
/// …) yield the prototype/function, which always has `undefined` `.format` /
/// `.transports`, coincidentally matching the `PROVIDERS_ENGINE.openai` fallback for
/// `getTargetFormat` and `null` for `resolveTransport`. Own keys only here.
fn providers_get_value(key: &str) -> Option<&Value> {
    PROVIDERS.get(key).filter(|v| !v.is_null())
}

fn providers_lookup_value(v: &Value) -> Option<Value> {
    providers_get_value(&js_key_string(v)).cloned()
}

// ---- exports -----------------------------------------------------------------

/// `resolveOpenAICompatibleApiType(provider, credentials)`.
pub fn resolve_openai_compatible_api_type_value(
    provider: Value,
    credentials: Value,
) -> Result<Value, String> {
    // `credentials?.providerSpecificData?.apiType`
    let stored = prop_value(
        prop_value(&credentials, "providerSpecificData").unwrap_or(&Value::Null),
        "apiType",
    );
    if let Some(s) = stored
        && (js_str_value(s).as_deref() == Some("chat")
            || js_str_value(s).as_deref() == Some("responses"))
    {
        return Ok(s.clone());
    }
    // `typeof provider === "string" && provider.includes("responses")`
    let is_str = js_str_value(&provider).is_some();
    if is_str {
        let p = js_str_value(&provider).unwrap_or_default();
        if p.contains("responses") {
            return Ok(json!("responses"));
        }
    }
    Ok(json!("chat"))
}

/// `detectFormat(body)`.
pub fn detect_format_value(body: Value) -> Result<Value, String> {
    if body.is_null() {
        return Err(type_error_reading_value("null", "input"));
    }
    if is_undef(&body) {
        return Err(type_error_reading_value("undefined", "input"));
    }

    // `body.input && (Array.isArray || typeof string) && !body.messages`
    let input = prop_value(&body, "input");
    if let Some(inp) = input
        && js_truthy_value(inp)
        && (matches!(inp, Value::Array(_)) || js_str_value(inp).is_some())
        && !prop_value(&body, "messages").is_some_and(js_truthy)
    {
        return Ok(json!("openai-responses"));
    }

    // `body.request?.contents && body.userAgent === "antigravity"`
    let req_contents = prop_value(&body, "request").and_then(|r| prop_value(r, "contents"));
    if let Some(rc) = req_contents
        && js_truthy_value(rc)
        && js_strict_eq_value(prop_value(&body, "userAgent"), &json!("antigravity"))
    {
        return Ok(json!("antigravity"));
    }

    // `body.contents && Array.isArray(body.contents)`
    if let Some(c) = prop_value(&body, "contents")
        && js_truthy_value(c)
        && matches!(c, Value::Array(_))
    {
        return Ok(json!("gemini"));
    }

    // OpenAI-specific indicators — mixed truthy / !==undefined checks.
    let openai_indicators = [
        ("stream_options", Check::Truthy),
        ("response_format", Check::Truthy),
        ("logprobs", Check::Defined),
        ("top_logprobs", Check::Defined),
        ("n", Check::Defined),
        ("presence_penalty", Check::Defined),
        ("frequency_penalty", Check::Defined),
        ("logit_bias", Check::Truthy),
        ("user", Check::Truthy),
    ];
    for (key, chk) in openai_indicators {
        let v = prop_value(&body, key);
        let hit = match chk {
            Check::Truthy => v.is_some_and(js_truthy),
            Check::Defined => v.is_some(),
        };
        if hit {
            return Ok(json!("openai"));
        }
    }

    // Claude block.
    let msgs = prop_value(&body, "messages");
    if let Some(m) = msgs
        && js_truthy_value(m)
        && let Value::Array(arr) = m
    {
        let first = arr.first();
        let fcontent = first.and_then(|f| prop_value(f, "content"));
        if let Some(fc) = fcontent
            && js_truthy_value(fc)
            && let Value::Array(content) = fc
        {
            let first_content = content.first();
            let fc_type = first_content.and_then(|c| prop_value(c, "type"));
            if js_strict_eq_value(fc_type, &json!("text")) && !model_includes_slash_value(&body)? {
                if prop_value(&body, "system").is_some_and(js_truthy)
                    || prop_value(&body, "anthropic_version").is_some_and(js_truthy)
                {
                    return Ok(json!("claude"));
                }
                // Three eager `.some()` passes — each stops at first match,
                // each throws on a null element it reaches.
                let has_claude_image = some_pass_value(content, |c| {
                    js_strict_eq_value(prop_value(c, "type"), &json!("image"))
                        && js_strict_eq_value(
                            prop_value(prop_value(c, "source").unwrap_or(&Value::Null), "type"),
                            &json!("base64"),
                        )
                })?;
                let has_openai_image = some_pass_value(content, |c| {
                    js_strict_eq_value(prop_value(c, "type"), &json!("image_url"))
                        && prop_value(c, "image_url")
                            .and_then(|iu| prop_value(iu, "url"))
                            .is_some_and(js_truthy)
                })?;
                let has_claude_tool = some_pass_value(content, |c| {
                    js_strict_eq_value(prop_value(c, "type"), &json!("tool_use"))
                        || js_strict_eq_value(prop_value(c, "type"), &json!("tool_result"))
                })?;
                if has_claude_image {
                    return Ok(json!("claude"));
                }
                if has_openai_image {
                    return Ok(json!("openai"));
                }
                if has_claude_tool {
                    return Ok(json!("claude"));
                }
            }
        }
        // `body.system !== undefined || body.anthropic_version` (truthy)
        if prop_value(&body, "system").is_some()
            || prop_value(&body, "anthropic_version").is_some_and(js_truthy)
        {
            return Ok(json!("claude"));
        }
    }

    Ok(json!("openai"))
}

enum Check {
    Truthy,
    Defined,
}

/// `arr.some(pred)` with `c.type` throwing on null elements (V8 message).
fn some_pass_value(arr: &[Value], pred: impl Fn(&Value) -> bool) -> Result<bool, String> {
    for c in arr {
        if c.is_null() {
            return Err(type_error_reading_value("null", "type"));
        }
        if is_undef(c) {
            return Err(type_error_reading_value("undefined", "type"));
        }
        if pred(c) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `body.model?.includes("/")` — undefined→falsy; strings search; arrays use
/// `Array.prototype.includes`; other values throw `includes is not a function`.
fn model_includes_slash_value(body: &Value) -> Result<bool, String> {
    let Some(model) = prop_value(body, "model") else {
        return Ok(false); // undefined → `!undefined` → enters branch
    };
    if model.is_null() {
        return Ok(false); // `null?.includes` short-circuits → undefined
    }
    if let Some(u) = js_values::js::string_units(model) {
        let needle = lit("/");
        return Ok(js_values::utf16::index_of(&u, &needle, 0).is_some());
    }
    if let Value::Array(a) = model {
        // Array.prototype.includes — SameValueZero vs "/"
        return Ok(a.iter().any(|x| {
            if let Some(s) = js_str_value(x) {
                s == "/"
            } else {
                strict_eq_val_value(x, &json!("/"))
            }
        }));
    }
    if matches!(model, Value::Object(_)) {
        return Err(type_error_not_fn_value("body.model.includes"));
    }
    // numbers/bools: `.includes` is undefined → call throws
    Err(type_error_not_fn_value("body.model.includes"))
}

fn lit(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// `isLastMessageFromUser(body)`.
pub fn is_last_message_from_user_value(body: Value) -> Result<Value, String> {
    if body.is_null() {
        return Err(type_error_reading_value("null", "messages"));
    }
    if is_undef(&body) {
        return Err(type_error_reading_value("undefined", "messages"));
    }
    // `body.messages || body.contents`
    let messages = {
        let m = prop_value(&body, "messages");
        match m {
            Some(v) if js_truthy_value(v) => v,
            _ => match prop_value(&body, "contents") {
                Some(v) => v,
                None => &Value::Null,
            },
        }
    };
    // `!messages?.length` — length read on any value
    let len = js_length_value(messages);
    if !len.is_some_and(|l| js_truthy_value(&l)) {
        return Ok(json!(true));
    }
    // `messages[messages.length - 1]`
    let last = index_get_value(messages, len_index_value(messages)?);
    // `lastMsg?.role === "user"`
    Ok(json!(js_strict_eq_value(
        last.and_then(|l| prop_value(l, "role")),
        &json!("user")
    )))
}

/// JS `.length` as a Value-ish: strings→unit count, arrays→len, objects→prop,
/// others→undefined. Returns the raw length *value* for truthiness check.
fn js_length_value(v: &Value) -> Option<Value> {
    match v {
        Value::String(_) => js_values::js::string_units(v).map(|u| json!(u.len())),
        Value::Array(a) => Some(json!(a.len())),
        Value::Object(_) => prop_value(v, "length").cloned(),
        _ => None,
    }
}

/// `messages.length - 1` as a usize index; NaN/negative → None (JS yields
/// `undefined` element → `lastMsg?.role` → undefined → false).
fn len_index_value(messages: &Value) -> Result<Option<usize>, String> {
    let Some(lv) = js_length_value(messages) else {
        return Ok(None);
    };
    let n = js_to_number_value(&lv);
    // JS `messages[length - 1]`: NaN, non-integer, or <0 indices are named
    // (absent) props → `undefined` element. length=0 was filtered earlier.
    if n.is_nan() || n < 1.0 || n.fract() != 0.0 {
        return Ok(None);
    }
    Ok(Some((n - 1.0) as usize))
}

fn js_to_number_value(v: &Value) -> f64 {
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
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else {
                t.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        _ => f64::NAN,
    }
}

/// `messages[i]` — arrays by index, strings by UTF-16 unit (as a 1-char
/// string), objects by property "i", others → undefined.
fn index_get_value(v: &Value, i: Option<usize>) -> Option<&Value> {
    let i = i?;
    match v {
        Value::Array(a) => a.get(i),
        Value::String(_) => {
            // Return a temporary — can't; handle via leaked? Use a different
            // approach: caller only reads `.role` off it, which is undefined
            // for a char anyway → return None is WRONG only if char had role.
            // A string char's `.role` is undefined → equivalent to absent.
            None
        }
        Value::Object(m) => m.get(&i.to_string()).filter(|x| !is_undef(x)),
        _ => None,
    }
}

/// `hasThinkingConfig(body)`.
pub fn has_thinking_config_value(body: Value) -> Result<Value, String> {
    if body.is_null() {
        return Err(type_error_reading_value("null", "reasoning_effort"));
    }
    if is_undef(&body) {
        return Err(type_error_reading_value("undefined", "reasoning_effort"));
    }
    let re = prop_value(&body, "reasoning_effort");
    let thinking_type = prop_value(&body, "thinking").and_then(|t| prop_value(t, "type"));
    let hit = re.is_some_and(js_truthy) || js_strict_eq_value(thinking_type, &json!("enabled"));
    Ok(json!(hit))
}

/// `normalizeThinkingConfig(body)` → `{ edits, body }`.
/// `delete body.thinking` is the only mutation; `body` is the mutated clone.
pub fn normalize_thinking_config_edits(body: Value) -> Result<Value, String> {
    if body.is_null() {
        return Err(type_error_reading_value("null", "messages"));
    }
    if is_undef(&body) {
        return Err(type_error_reading_value("undefined", "messages"));
    }
    // `body.messages?.[body.messages.length - 1]`
    let last_message = {
        let msgs = prop_value(&body, "messages");
        match msgs {
            Some(m) if !is_undef(m) => {
                // `body.messages.length` — evaluated only when messages non-nullish
                let idx = len_index_value(m)?;
                index_get_value(m, idx)
            }
            _ => None,
        }
    };
    let last_role_tool = last_message
        .and_then(|m| prop_value(m, "role"))
        .is_some_and(|r| js_str_value(r).as_deref() == Some("tool"));
    // `!isLastMessageFromUser(body) && lastMessage?.role !== "tool"`
    let is_last = is_last_message_from_user_value(body.clone())?;
    let is_last_bool = js_truthy_value(&is_last);
    let mut edits = Vec::new();
    let mut work = body.clone();
    if !is_last_bool && !last_role_tool {
        // `delete body.thinking`
        if let Value::Object(m) = &mut work {
            // JS delete removes own prop; key order of remaining preserved.
            let had = m.contains_key("thinking");
            if had {
                let mut nm = Map::with_capacity(m.len());
                for (k, v) in m.iter() {
                    if k != "thinking" {
                        nm.insert(k.clone(), v.clone());
                    }
                }
                *m = nm;
            }
        }
        edits.push(json!({ "op": "delete", "path": ["thinking"] }));
    }
    Ok(json!({ "edits": edits, "body": work }))
}

/// `getTargetFormat(provider, credentials)`.
pub fn get_target_format_value(provider: Value, credentials: Value) -> Result<Value, String> {
    let p_str = js_str_value(&provider);
    let is_openai_compat = p_str
        .as_deref()
        .is_some_and(|s| s.starts_with("openai-compatible-"));
    if is_openai_compat {
        let api = resolve_openai_compatible_api_type_value(provider.clone(), credentials)?;
        return Ok(json!(
            if js_str_value(&api).as_deref() == Some("responses") {
                "openai-responses"
            } else {
                "openai"
            }
        ));
    }
    let is_anthropic_compat = p_str
        .as_deref()
        .is_some_and(|s| s.starts_with("anthropic-compatible-"));
    if is_anthropic_compat {
        return Ok(json!("claude"));
    }
    // `PROVIDERS_ENGINE[provider] || PROVIDERS_ENGINE.openai` → `.format || "openai"`
    let entry =
        providers_lookup_value(&provider).or_else(|| providers_get_value("openai").cloned());
    let fmt = entry.as_ref().and_then(|e| prop_value(e, "format"));
    match fmt {
        Some(f) if js_truthy_value(f) => Ok(f.clone()),
        _ => Ok(json!("openai")),
    }
}

/// `resolveTransport(provider, sourceFormat)` → transport object or null.
pub fn resolve_transport_value(provider: Value, source_format: Value) -> Result<Value, String> {
    let config = providers_lookup_value(&provider);
    let transports = config.as_ref().and_then(|c| prop_value(c, "transports"));
    let Some(Value::Array(ts)) = transports else {
        return Ok(Value::Null);
    };
    if ts.is_empty() {
        return Ok(Value::Null);
    }
    for t in ts {
        if t.is_null() {
            return Err(type_error_reading_value("null", "format"));
        }
        if is_undef(t) {
            return Err(type_error_reading_value("undefined", "format"));
        }
        if js_strict_eq_value(prop_value(t, "format"), &source_format) {
            return Ok(t.clone());
        }
    }
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_and_value_lookups_share_one_embedded_table() {
        // Round 54 dedup: PROVIDERS and PROVIDERS_ENGINE used to embed
        // and parse providers.json twice. Both lookup paths (and the
        // server crate, via providers_table) now share one copy, so
        // they must resolve to the identical entry object.
        assert!(std::ptr::eq(providers_table(), &*PROVIDERS));
        let typed = providers_get("openai").expect("openai entry");
        let engine = providers_get_value("openai").expect("openai entry");
        assert!(std::ptr::eq(typed, engine));
        assert_eq!(
            providers_table().as_object().map(|o| o.len()),
            Some(129),
            "transport catalog size"
        );
        for provider in ["openai", "claude", "no-such-provider"] {
            let typed_fmt = get_target_format(&json!(provider), &Value::Null).unwrap();
            let engine_fmt = get_target_format_value(json!(provider), Value::Null).unwrap();
            assert_eq!(json!(typed_fmt), engine_fmt, "format for {provider}");
        }
    }
}
