#![forbid(unsafe_code)]

//! Reasoning-content placeholder injection — real-Rust port of 9router
//! `open-sse/utils/reasoningContentInjector.js`
//! JS-semantics scaffold. Reference behavior:
//! `js/9router/open-sse/utils/reasoningContentInjector.js` (a thin
//!
//! Semantics, mirroring the recorded JS original:
//! - `injectReasoningContent({ provider, model, body })` destructures its
//!   argument; `null`/`undefined` throw a `TypeError`, primitives yield
//!   all-`undefined` fields.
//! - **Provider rule** (`PROVIDERS[p]?.reasoningInject`, all four
//!   registry entries use `scope: "all"`): `deepseek`, `minimax`,
//!   `minimax-cn`, `opencode` — looked up by JS `ToPropertyKey`.
//! - **Model rule** (`MODEL_RULES`, first match wins): model ids starting
//!   `kimi-` (case-insensitive) → `"toolCalls"` scope; containing
//!   `deepseek` → `"all"`. The provider rule wins when both match.
//! - **DeepSeek v4 Pro alias**: provider `"deepseek"` + model
//!   `deepseek-v4-pro-max`/`deepseek-v4-pro-none` rewrites `body.model`
//!   to `deepseek-v4-pro`, sets `extra_body.thinking.type`
//!   (`enabled`/`disabled`) and `reasoning_effort` (`"max"`/removed).
//! - **Injection**: when `body.messages` is truthy, every assistant
//!   message without a non-empty `reasoning_content` gets
//!   `reasoning_content: " "` — for `"toolCalls"` scope only when
//!   `tool_calls` is a non-empty array. The message is spread-copied
//!   (`{ ...m, reasoning_content }`).
//! - No rule → the body is returned unchanged.
//!
//! [`inject_reasoning_content`]; `tests/unit.rs` covers the domain
//! semantics.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Plain-JSON domain.** Wire-marker objects (`{"$undefined":…}`,
//!   `{"$num":…}`, `{"$utf16":…}`, `{"$bytes":…}`, `{"$map":…}`,
//!   artifact; the typed API treats them as ordinary objects. Recorded
//!   cases containing markers are skipped and counted.
//! - **`Option<Value>` result.** JS `undefined` results (falsy/absent
//!   `body` with no applicable transform) model as `None`; `null`
//!   bodies model as `Some(Value::Null)`.
//! - **`null` argument.** JS throws `TypeError` destructuring `null`;
//!   [`inject_reasoning_content`] returns `Err` with the same message
//!   prefix. An `undefined` argument is unrepresentable — `None` fields
//!   model it and yield `Ok(None)`.
//! - **`body.messages` non-array truthy values** (string/number/object)
//!   reproduce the JS `TypeError: body.messages.map is not a function`.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/open-sse/utils/reasoningContentInjector.js` keep working
//! during the JS→Rust transition. The scaffold is slated for deletion —
//! see the feature comment in `Cargo.toml`.

// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::{Map, Value};

const PLACEHOLDER: &str = " ";
const DEEPSEEK_V4_PRO: &str = "deepseek-v4-pro";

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

fn js_truthy_opt(v: Option<&Value>) -> bool {
    v.is_some_and(js_truthy)
}

/// Named property read; only plain objects have members.
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key),
        _ => None,
    }
}

/// `String(v)` coercion for the regex `.test()` argument (plain JSON).
fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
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

/// JS `ToPropertyKey` for registry lookups (plain JSON).
fn to_property_key(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    to_property_key(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// `PROVIDERS[p]?.reasoningInject` — only four registry entries define
/// it, all `{ scope: "all" }`.
fn provider_rule(provider: Option<&Value>) -> Option<&'static str> {
    let key = provider
        .map(to_property_key)
        .unwrap_or_else(|| "undefined".into());
    match key.as_str() {
        "deepseek" | "minimax" | "minimax-cn" | "opencode" => Some("all"),
        _ => None,
    }
}

/// ECMAScript `Canonicalize` for case-insensitive matching: the single
/// char of `toUppercase()` when it has exactly one, else the char itself.
fn canon(c: char) -> char {
    let mut it = c.to_uppercase();
    match (it.next(), it.next()) {
        (Some(u), None) => u,
        _ => c,
    }
}

fn canon_chars(s: &str) -> Vec<char> {
    s.chars().map(canon).collect()
}

fn ci_starts_with(text: &str, prefix: &str) -> bool {
    let t = canon_chars(text);
    let p = canon_chars(prefix);
    t.len() >= p.len() && t[..p.len()] == p[..]
}

fn ci_contains(text: &str, needle: &str) -> bool {
    let t = canon_chars(text);
    let n = canon_chars(needle);
    if n.is_empty() {
        return true;
    }
    t.windows(n.len()).any(|w| w == n)
}

/// `m?.role !== "assistant"` strict check.
fn is_assistant(m: &Value) -> bool {
    matches!(prop(m, "role"), Some(Value::String(s)) if s == "assistant")
}

/// `typeof rc === "string" && rc.length > 0` — any non-empty string.
fn has_reasoning(m: &Value) -> bool {
    matches!(prop(m, "reasoning_content"), Some(Value::String(s)) if !s.is_empty())
}

fn should_inject(m: &Value, scope: &str) -> bool {
    if !is_assistant(m) {
        return false;
    }
    if has_reasoning(m) {
        return false;
    }
    if scope == "toolCalls" {
        return matches!(prop(m, "tool_calls"), Some(Value::Array(a)) if !a.is_empty());
    }
    true
}

/// `{ ...v }` — own-enumerable spread semantics for plain JSON: objects
/// clone, arrays spread to index keys, strings to UTF-16-unit index
/// keys, everything else to `{}`.
fn object_spread(v: &Value) -> Map<String, Value> {
    match v {
        Value::Object(o) => o.clone(),
        Value::String(s) => s
            .encode_utf16()
            .enumerate()
            .map(|(i, u)| (i.to_string(), Value::String(String::from_utf16_lossy(&[u]))))
            .collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, x)| (i.to_string(), x.clone()))
            .collect(),
        _ => Map::new(),
    }
}

/// `{ ...m, reasoning_content: PLACEHOLDER }`.
fn inject_marker(m: &Value) -> Value {
    let mut out = object_spread(m);
    out.insert(
        "reasoning_content".to_string(),
        Value::String(PLACEHOLDER.to_string()),
    );
    Value::Object(out)
}

/// `body?.messages` truthiness gate, then `.map`. `body` is `None` for
/// JS `undefined`.
fn apply_rule(body: Option<&Value>, scope: Option<&str>) -> Result<Option<Value>, String> {
    let Some(scope) = scope else {
        return Ok(body.cloned());
    };
    let Some(body_v) = body else {
        return Ok(None);
    };
    let messages = prop(body_v, "messages");
    if !js_truthy_opt(messages) {
        return Ok(Some(body_v.clone()));
    }
    let messages = messages.unwrap();
    let mapped = match messages {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|m| {
                    if should_inject(m, scope) {
                        inject_marker(m)
                    } else {
                        m.clone()
                    }
                })
                .collect(),
        ),
        _ => {
            return Err("TypeError: body.messages.map is not a function".to_string());
        }
    };
    let mut out = object_spread(body_v);
    out.insert("messages".to_string(), mapped);
    Ok(Some(Value::Object(out)))
}

/// Port of `applyDeepSeekV4ProAlias`.
fn apply_deepseek_alias(
    provider: Option<&Value>,
    model: Option<&Value>,
    body: Option<&Value>,
) -> Option<Value> {
    let alias = model.and_then(|m| match to_property_key(m).as_str() {
        "deepseek-v4-pro-max" => Some(("enabled", Some("max"))),
        "deepseek-v4-pro-none" => Some(("disabled", None)),
        _ => None,
    });
    let is_deepseek = matches!(provider, Some(Value::String(s)) if s == "deepseek");
    // No alias / falsy body → return `body` unchanged (JS early return).
    let Some((thinking_type, effort)) = alias.filter(|_| is_deepseek) else {
        return body.cloned();
    };
    let Some(body) = body.filter(|b| js_truthy(b)) else {
        return body.cloned();
    };

    // extra_body: {...(body.extra_body || {}), thinking: {...(eb?.thinking || {}), type}}
    let eb_raw = prop(body, "extra_body")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let thinking_raw = prop(&eb_raw, "thinking")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let mut thinking = object_spread(&thinking_raw);
    thinking.insert("type".to_string(), Value::String(thinking_type.to_string()));
    let mut extra_body = object_spread(&eb_raw);
    extra_body.insert("thinking".to_string(), Value::Object(thinking));

    let mut next = object_spread(body);
    next.insert(
        "model".to_string(),
        Value::String(DEEPSEEK_V4_PRO.to_string()),
    );
    next.insert("extra_body".to_string(), Value::Object(extra_body));
    match effort {
        Some(e) => {
            next.insert("reasoning_effort".to_string(), Value::String(e.to_string()));
        }
        None => {
            next.shift_remove("reasoning_effort");
        }
    }
    Some(Value::Object(next))
}

/// `MODEL_RULES.find(r => r.match(model))` — first match wins.
/// `match: m => /re/i.test(m || "")` — falsy model tests `""`.
fn model_rule(model: Option<&Value>) -> Option<&'static str> {
    let m = model.filter(|v| js_truthy(v))?;
    let s = js_to_string(m);
    if ci_starts_with(&s, "kimi-") {
        return Some("toolCalls");
    }
    if ci_contains(&s, "deepseek") {
        return Some("all");
    }
    None
}

/// Port of `injectReasoningContent`
/// (`open-sse/utils/reasoningContentInjector.js`).
///
/// `arg` is the destructured `{ provider, model, body }` argument:
/// `null` reproduces the JS `TypeError`; a non-object argument yields
/// all-`undefined` fields (→ `Ok(None)`). The return is `None` for a JS
/// `undefined` result.
pub fn inject_reasoning_content(arg: &Value) -> Result<Option<Value>, String> {
    if arg.is_null() {
        return Err(
            "TypeError: Cannot destructure property 'provider' of 'object null' as it is null."
                .to_string(),
        );
    }
    let get = |key: &str| -> Option<&Value> {
        match arg {
            Value::Object(o) => o.get(key),
            _ => None,
        }
    };
    let provider = get("provider");
    let model = get("model");
    let body = get("body");

    // JS: const rule = providerRule || modelRule  (provider rule wins)
    let rule_scope = provider_rule(provider).or_else(|| model_rule(model));
    let next_body = apply_deepseek_alias(provider, model, body);
    apply_rule(next_body.as_ref(), rule_scope)
}
