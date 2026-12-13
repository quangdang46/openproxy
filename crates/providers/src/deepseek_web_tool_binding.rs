#![forbid(unsafe_code)]

use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

/// `/<\/?(?:｜｜|\|\|?)DSML(?:｜｜|\|\|?)\s*(?:calls|invoke|parameter)\b/i`
/// — JS `\b` is ASCII-only → scoped `(?-u:\b)`.
static RE_DSML: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)</?(?:｜｜|\|\|?)DSML(?:｜｜|\|\|?)\s*(?:calls|invoke|parameter)(?-u:\b)")
        .expect("static regex")
});

/// `/<\/?(?:tool|tool_call)(?::|\s|>)/i`
static RE_TOOL_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)</?(?:tool|tool_call)(?::|\s|>)").expect("static regex"));

/// JS truthiness for the `!!resolved` / `!!emittedName` checks.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Port of `asRecord` (`open-sse/translator/deepseekWebToolBinding.js:17`).
pub fn as_record(value: Value) -> Result<Value, String> {
    Ok(match value {
        Value::Object(_) => value,
        _ => Value::Null,
    })
}

/// Port of `hasMalformedDeepSeekToolMarkup`
/// (`open-sse/translator/deepseekWebToolBinding.js:109`).
pub fn has_malformed_deep_seek_tool_markup(text: Value) -> Result<Value, String> {
    let Value::String(s) = &text else {
        return Ok(Value::Bool(false));
    };
    // `!text.trim()` — JS trim ≈ Unicode whitespace trim.
    if s.trim().is_empty() {
        return Ok(Value::Bool(false));
    }
    Ok(Value::Bool(RE_DSML.is_match(s) || RE_TOOL_TAG.is_match(s)))
}

/// Port of `hasMalformedDeepSeekToolIntent`
/// (`open-sse/translator/deepseekWebToolBinding.js:119`).
pub fn has_malformed_deep_seek_tool_intent(
    text: Value,
    requested_tools: Value,
) -> Result<Value, String> {
    if js_truthy(&has_malformed_deep_seek_tool_markup(text.clone())?) {
        return Ok(Value::Bool(true));
    }
    let Value::String(s) = &text else {
        return Ok(Value::Bool(false));
    };
    if s.trim().is_empty() {
        return Ok(Value::Bool(false));
    }

    // `parseLooseJsonObject(text)` — returns the object or null.
    let parsed = crate::webtools_engine::parse_loose_json_object(text)?;
    let Some(obj) = parsed.as_object() else {
        return Ok(Value::Bool(false));
    };
    // `parsed.arguments === undefined` → key absent.
    if !obj.contains_key("arguments") {
        return Ok(Value::Bool(false));
    }

    // `[parsed.name, parsed.command].find(v => typeof v === "string" && v.length > 0) ?? null`
    let emitted_name = ["name", "command"].iter().find_map(|key| {
        obj.get(*key).and_then(|v| match v {
            Value::String(s) if !s.is_empty() => Some(Value::String(s.clone())),
            _ => None,
        })
    });
    let Some(emitted_name) = emitted_name else {
        return Ok(Value::Bool(false));
    };

    // `!!resolveRequestedToolName(emittedName, getRequestedToolNames(requestedTools))`
    let names = crate::webtools_engine::get_requested_tool_names(requested_tools)?;
    let resolved = crate::webtools_engine::resolve_requested_tool_name(emitted_name, names)?;
    Ok(Value::Bool(js_truthy(&resolved)))
}
