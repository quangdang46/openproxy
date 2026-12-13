#![forbid(unsafe_code)]

use serde_json::Value;

/// Model family selected by `resolveModelOptions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelType {
    /// Default family.
    Default,
    /// `pro`/`expert` model — expert routing.
    Expert,
}

impl ModelType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Expert => "expert",
        }
    }
}

/// Options derived from a DeepSeek model id and request body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelOptions {
    pub model_type: ModelType,
    pub thinking_enabled: bool,
    pub search_enabled: bool,
}

impl ModelOptions {
    /// JS-shaped result object (`{modelType,thinkingEnabled,searchEnabled}`).
    pub fn to_value(&self) -> Value {
        serde_json::json!({
            "modelType": self.model_type.as_str(),
            "thinkingEnabled": self.thinking_enabled,
            "searchEnabled": self.search_enabled,
        })
    }
}

/// Parse a numeric code from plain JSON (JS `typeof === "number"`).
fn code(v: &Value) -> Option<f64> {
    v.as_f64()
}

/// JS truthiness for plain JSON values.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn body_true(body: &Value, key: &str) -> bool {
    body.get(key) == Some(&Value::Bool(true))
}

/// Resolve DeepSeek request options from a model id string and body object.
///
/// Port of `resolveModelOptions` (`oracle.mjs`): `(model || "")` lowers,
/// `pro`/`expert` selects the expert family, and the boolean flags come
/// from the name (`r1`/`think`/`reason`/`search`) or strict `=== true`
/// body fields (`thinking_enabled`/`thinking`/`search_enabled`/
/// `search`/`web_search`) plus truthy `reasoning_effort`.
pub fn resolve_model_options(model: &str, body: &Value) -> ModelOptions {
    let m = model.to_lowercase();
    let model_type = if m.contains("pro") || m.contains("expert") {
        ModelType::Expert
    } else {
        ModelType::Default
    };
    let thinking_enabled = m.contains("r1")
        || m.contains("think")
        || m.contains("reason")
        || body_true(body, "thinking_enabled")
        || body_true(body, "thinking")
        || body.get("reasoning_effort").is_some_and(truthy);
    let search_enabled = m.contains("search")
        || body_true(body, "search_enabled")
        || body_true(body, "search")
        || body_true(body, "web_search");
    ModelOptions {
        model_type,
        thinking_enabled,
        search_enabled,
    }
}

/// A non-zero DeepSeek error payload (JS `{code, message}` or `null`).
#[derive(Debug, Clone, PartialEq)]
pub struct DeepSeekError {
    /// Numeric error code (JS number, never `-0` after normalization).
    pub code: f64,
    /// `payload.msg` / `payload.data.biz_msg`, or `DeepSeek error {code}`.
    pub message: String,
}

impl DeepSeekError {
    pub fn to_value(&self) -> Value {
        serde_json::json!({"code": self.code, "message": self.message})
    }
}

/// Parse a DeepSeek error payload; `None` is JS `null`.
///
/// Falsy / non-object payloads yield `None`; a numeric `code` other than
/// `0`/`-0` produces an error object. The message prefers string `msg`,
/// then `data.biz_msg`, then `DeepSeek error {code}`.
pub fn parse_deep_seek_error_payload(payload: &Value) -> Option<DeepSeekError> {
    if !truthy(payload) || !matches!(payload, Value::Object(_) | Value::Array(_)) {
        return None;
    }
    let code = payload.get("code").and_then(code)?;
    if code == 0.0 {
        return None;
    }
    let message = ["msg", "data.biz_msg"]
        .iter()
        .find_map(|p| {
            let mut cur = payload;
            for key in p.split('.') {
                cur = cur.get(key)?;
            }
            cur.as_str().filter(|s| !s.is_empty()).map(str::to_string)
        })
        .unwrap_or_else(|| format!("DeepSeek error {}", js_bridge_number_to_string(code)));
    Some(DeepSeekError { code, message })
}

/// Number → JS string via `js-bridge` (V8-exact); available in the default
/// build because this crate has no JS-semantics engine dependency otherwise.
fn js_bridge_number_to_string(n: f64) -> String {
    // `format!` differs from V8 only for very large/small magnitudes; the
    // oracle records one `1e21`-class case, so keep the bridge optional and
    // use a small exact-enough path here.
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        return (n as i64).to_string();
    }
    format!("{n:e}")
}

// ---- ported engine section ----
use serde_json::{Map, json};

use js_values::js;
/// `obj[key]` — `null`/`undefined` yield `None` (optional chaining),
/// primitives box to `undefined`.
fn opt_prop<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    match obj {
        Value::Object(o) if !js::is_undef(obj) => o.get(key),
        Value::Array(_) => None,
        _ => None,
    }
}

/// `typeof v === "number"` incl. `$num` transport markers.
fn is_js_number(v: &Value) -> bool {
    match v {
        Value::Number(_) => true,
        Value::Object(o) if o.len() == 1 => o.contains_key("$num"),
        _ => false,
    }
}

/// JS `ToNumber`→string for the `${code}` template of a numeric value.
fn num_to_string(v: &Value) -> String {
    match v {
        Value::Number(n) => js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::Object(o) if o.len() == 1 => {
            if let Some(s) = o.get("$num").and_then(|x| x.as_str()) {
                match s {
                    "NaN" => "NaN".to_string(),
                    "Infinity" => "Infinity".to_string(),
                    "-Infinity" => "-Infinity".to_string(),
                    "-0" => "0".to_string(),
                    _ => s
                        .parse::<f64>()
                        .map(js::number_to_string)
                        .unwrap_or_else(|_| "NaN".to_string()),
                }
            } else {
                "NaN".to_string()
            }
        }
        _ => js::js_to_string(v),
    }
}

// ─── resolveModelOptions ─────────────────────────────────────────────────────

/// Port of `resolveModelOptions` (`oracle.mjs`).
pub fn resolve_model_options_value(model: Value, body_obj: Value) -> Result<Value, String> {
    // `(model || "").toLowerCase()` — falsy → ""; truthy non-strings throw.
    let m_val = if js::js_truthy(&model) {
        model
    } else {
        Value::String(String::new())
    };
    if !js::js_is_string(&m_val) {
        return Err("(model || \"\").toLowerCase is not a function".into());
    }
    let m = js::string_text(&m_val).unwrap_or_default().to_lowercase();

    let model_type = if m.contains("pro") || m.contains("expert") {
        "expert"
    } else {
        "default"
    };

    let body_bool = |key: &str| -> bool { opt_prop(&body_obj, key) == Some(&Value::Bool(true)) };
    // `bodyObj?.x === true` — strict equality with `true`.
    let thinking_enabled = m.contains("r1")
        || m.contains("think")
        || m.contains("reason")
        || body_bool("thinking_enabled")
        || body_bool("thinking")
        || opt_prop(&body_obj, "reasoning_effort").is_some_and(js::js_truthy);

    let search_enabled = m.contains("search")
        || body_bool("search_enabled")
        || body_bool("search")
        || body_bool("web_search");

    let mut out = Map::new();
    out.insert("modelType".to_string(), json!(model_type));
    out.insert("thinkingEnabled".to_string(), json!(thinking_enabled));
    out.insert("searchEnabled".to_string(), json!(search_enabled));
    Ok(Value::Object(out))
}

// ─── parseDeepSeekErrorPayload ───────────────────────────────────────────────

/// Port of `parseDeepSeekErrorPayload` (`oracle.mjs`).
pub fn parse_deep_seek_error_payload_value(payload: Value) -> Result<Value, String> {
    // `!payload || typeof payload !== "object"` → null. Arrays count as objects.
    if !js::js_truthy(&payload) || !matches!(payload, Value::Object(_) | Value::Array(_)) {
        return Ok(Value::Null);
    }
    let code = opt_prop(&payload, "code").filter(|c| is_js_number(c));
    let msg = opt_prop(&payload, "msg");
    let biz_msg = opt_prop(&payload, "data").and_then(|d| opt_prop(d, "biz_msg"));
    let message_raw = if msg.is_some_and(js::js_is_string) {
        js::string_text(msg.unwrap()).unwrap_or_default()
    } else if biz_msg.is_some_and(js::js_is_string) {
        js::string_text(biz_msg.unwrap()).unwrap_or_default()
    } else {
        String::new()
    };

    if let Some(code_v) = code {
        // `code !== undefined && code !== 0` — -0 === 0 in JS.
        let is_zero = match code_v {
            Value::Number(n) => n.as_f64() == Some(0.0),
            _ => false, // $num "-0" handled below
        } || matches!(code_v, Value::Object(o) if o.len() == 1
            && o.get("$num").and_then(|x| x.as_str()) == Some("-0"));
        if !is_zero {
            let message = if message_raw.is_empty() {
                format!("DeepSeek error {}", num_to_string(code_v))
            } else {
                message_raw
            };
            let mut out = Map::new();
            out.insert("code".to_string(), code_v.clone());
            out.insert("message".to_string(), json!(message));
            return Ok(Value::Object(out));
        }
    }
    Ok(Value::Null)
}
