#![forbid(unsafe_code)]

//! Nous (NousResearch inference) model + API-key helpers — real-Rust
//! port of the five pure exports of 9router `open-sse/services/nous.js`,
//! behavior: the JS adapter at `js/9router/open-sse/services/nous.js`
//! (the `NOUS_*` URL constants stay JS-side; the probe embeds the same
//! literals the source interpolates).
//!
//! Semantics, mirroring the recorded JS original:
//! - [`normalize_nous_models`] — `payload` array → its elements, else
//!   first *truthy* of `payload.data`/`models`/`results` (must be an
//!   array). Each entry: `architecture.output_modalities` must be
//!   absent/non-array, empty, or contain `"text"`; `id` must be a
//!   string that JS-`trim`s to non-empty; `name` passes through when
//!   truthy else the trimmed id; `contextLength`/`maxOutputTokens`
//!   appear only for positive-integer `Number(...)` coercions;
//!   `description` appears when truthy. Output is stable-sorted with
//!   `nousresearch/`-prefixed ids first.
//! - [`normalize_nous_free_models`] — same pipeline plus the free-tier
//!   filter (`pricing.prompt`/`completion` both `Number(v) === 0`,
//!   `context_length`/`top_provider.context_length` ≥ 200000), then a
//!   stable descending `contextLength` sort.
//! - [`create_nous_api_key_probe`] — `{ url, options: { method: "POST",
//!   headers: { Authorization: "Bearer " + String(apiKey),
//!   "Content-Type": "application/json" }, body: <fixed probe JSON> } }`.
//! - [`is_nous_api_key_accepted`] — JS `ToNumber(status)` in
//!   `[200, 300)`.
//! - [`get_nous_api_key_validation_error`] — strict `=== 401 ||
//!   === 403` (numbers only) → `"Invalid or inactive API key"`, else
//!   `"Unable to verify API key (Nous returned <String(status)>)"`.
//!
//! API; `tests/unit.rs` covers the domain semantics.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Plain-JSON domain.** Wire-marker objects (`{"$undefined":…}`,
//!   `{"$num":…}`, `{"$utf16":…}`, `{"$bytes":…}`, `{"$map":…}`,
//!   `{"$set":…}`, `{"$date":…}`, `{"$bigint":…}`, `{"$aliasproto":…}`,
//!   typed API treats them as ordinary objects. Recorded cases
//!   containing markers are skipped and counted.
//! - **`undefined` members** model as absent keys / `None`.
//! - **JS `String(v)`/`Number(v)` coercion** is reproduced for plain
//!   JSON (UTF-16 trim set, hex/octal/binary/`Infinity` literals,
//!   decimal grammar) via `js-bridge` helpers.
//! - **`name`/`description`** keep their raw JSON value (the original
//!   passes them through unmodified).
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/open-sse/services/nous.js` keep working during the
//! JS→Rust transition. The scaffold is slated for deletion — see the
//! feature comment in `Cargo.toml`.

// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::{Map, Value};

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

fn is_nullish(v: &Value) -> bool {
    v.is_null()
}

/// `obj.key` read that never throws: nullish/primitive → miss.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// `String(v)` for plain JSON (null→"null", array→join(","),
/// object→"[object Object]", number→JS formatting).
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

/// JS whitespace set for `trim`/`ToNumber` (all BMP code points).
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{0020}'
            | '\u{0009}'
            | '\u{000a}'
            | '\u{000d}'
            | '\u{000b}'
            | '\u{000c}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// JS `ToNumber(v)` for plain JSON.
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
        Value::String(s) => js_str_to_number(s),
        Value::Array(_) | Value::Object(_) => js_str_to_number(&js_to_string(v)),
    }
}

/// JS `ToNumber(string)`: whole trimmed string must be a valid literal
/// (decimal, hex `0x`, binary `0b`, octal `0o`, `Infinity`).
fn js_str_to_number(s: &str) -> f64 {
    let t = s.trim_matches(is_js_space);
    if t.is_empty() {
        return 0.0;
    }
    if t == "Infinity" || t == "+Infinity" {
        return f64::INFINITY;
    }
    if t == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0b", 2),
        ("0B", 2),
        ("0o", 8),
        ("0O", 8),
    ] {
        if let Some(h) = t.strip_prefix(prefix) {
            if !h.is_empty() && h.chars().all(|c| c.is_digit(radix)) {
                return u128::from_str_radix(h, radix)
                    .map(|n| n as f64)
                    .unwrap_or(f64::NAN);
            }
            return f64::NAN;
        }
    }
    if is_js_decimal_literal(t) {
        t.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

/// JS decimal literal grammar for ToNumber: optional sign, digits with
/// optional fraction and exponent — the entire string must match.
fn is_js_decimal_literal(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let mut digits = false;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits = true;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits = true;
        }
    }
    if !digits {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == b.len()
}

/// JS number → JSON value: integer-valued f64 emit as integers
/// (matching the wire's `1000`, not `1000.0`).
fn js_num(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
        Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

// ---- public types -------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct NousModel {
    pub id: String,
    pub name: Value,
    pub context_length: Option<f64>,
    pub max_output_tokens: Option<f64>,
    pub description: Option<Value>,
}

impl NousModel {
    /// The JS-shaped model object (conditional keys omitted when
    /// absent, matching the original).
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), Value::String(self.id.clone()));
        m.insert("name".into(), self.name.clone());
        if let Some(n) = self.context_length {
            m.insert("contextLength".into(), js_num(n));
        }
        if let Some(n) = self.max_output_tokens {
            m.insert("maxOutputTokens".into(), js_num(n));
        }
        if let Some(d) = &self.description {
            m.insert("description".into(), d.clone());
        }
        Value::Object(m)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NousApiKeyProbe {
    /// `https://inference-api.nousresearch.com/v1/chat/completions`.
    pub url: &'static str,
    /// `"POST"`.
    pub method: &'static str,
    /// `"Bearer " + String(apiKey)`.
    pub authorization: String,
    /// `"application/json"`.
    pub content_type: &'static str,
    /// The fixed probe request body (see source).
    pub body: &'static str,
}

impl NousApiKeyProbe {
    /// The JS-shaped `{ url, options }` result object.
    pub fn to_value(&self) -> Value {
        let mut headers = Map::new();
        headers.insert(
            "Authorization".into(),
            Value::String(self.authorization.clone()),
        );
        headers.insert(
            "Content-Type".into(),
            Value::String(self.content_type.to_string()),
        );
        let mut options = Map::new();
        options.insert("method".into(), Value::String(self.method.to_string()));
        options.insert("headers".into(), Value::Object(headers));
        options.insert("body".into(), Value::String(self.body.to_string()));
        let mut out = Map::new();
        out.insert("url".into(), Value::String(self.url.to_string()));
        out.insert("options".into(), Value::Object(options));
        Value::Object(out)
    }
}

// ---- shared model helpers ------------------------------------------------------

/// `getRawModels(payload)` → element refs, or empty.
fn raw_models(payload: &Value) -> Vec<&Value> {
    if let Value::Array(a) = payload {
        return a.iter().collect();
    }
    // `payload?.data || payload?.models || payload?.results || []` —
    // first truthy wins; primitives read as undefined.
    let mut models = None;
    for key in ["data", "models", "results"] {
        if let Some(v) = safe_prop(payload, key)
            && js_truthy(v)
        {
            models = Some(v);
            break;
        }
    }
    match models {
        Some(Value::Array(a)) => a.iter().collect(),
        _ => Vec::new(),
    }
}

/// `isTextCapable(model)` — `!Array.isArray(om) || om.length===0 ||
/// om.includes("text")`.
fn is_text_capable(model: &Value) -> bool {
    let om = safe_prop(model, "architecture").and_then(|a| safe_prop(a, "output_modalities"));
    match om {
        Some(Value::Array(a)) => {
            a.is_empty()
                || a.iter()
                    .any(|x| matches!(x, Value::String(s) if s == "text"))
        }
        _ => true,
    }
}

/// `asPositiveInteger(v)` — `Number(v)` must be a positive integer.
fn as_positive_integer(v: Option<&Value>) -> Option<f64> {
    let n = match v {
        Some(x) => js_to_number(x),
        None => f64::NAN,
    };
    (n.is_finite() && n.fract() == 0.0 && n > 0.0).then_some(n)
}

/// `model.context_length ?? model.top_provider?.context_length`.
fn context_length_raw(m: &Value) -> Option<&Value> {
    match safe_prop(m, "context_length") {
        Some(v) if !is_nullish(v) => Some(v),
        _ => safe_prop(m, "top_provider").and_then(|t| safe_prop(t, "context_length")),
    }
}

/// `model.top_provider?.max_completion_tokens`.
fn max_output_raw(m: &Value) -> Option<&Value> {
    safe_prop(m, "top_provider").and_then(|t| safe_prop(t, "max_completion_tokens"))
}

/// One `normalizeNousModels` map step → `Option<NousModel>` (`None` =
/// JS `null` filtered out).
fn normalize_one(model: &Value) -> Option<NousModel> {
    // `typeof model?.id === "string" ? model.id.trim() : ""`
    let id_raw = safe_prop(model, "id").filter(|v| matches!(v, Value::String(_)))?;
    let Value::String(s) = id_raw else {
        return None;
    };
    let id = s.trim_matches(is_js_space).to_string();
    if id.is_empty() {
        return None;
    }

    // `name: model.name || id` — truthy raw value passes through.
    let name = match safe_prop(model, "name") {
        Some(v) if js_truthy(v) => v.clone(),
        _ => Value::String(id.clone()),
    };
    let context_length = as_positive_integer(context_length_raw(model));
    let max_output_tokens = as_positive_integer(max_output_raw(model));
    let description = safe_prop(model, "description")
        .filter(|d| js_truthy(d))
        .cloned();
    Some(NousModel {
        id,
        name,
        context_length,
        max_output_tokens,
        description,
    })
}

/// `"nousresearch/"` prefix check on the id string.
fn is_nous_prefixed(id: &str) -> bool {
    id.starts_with("nousresearch/")
}

/// Shared body of `normalizeNousModels`: filter → map → filter →
/// stable `nousresearch/`-first sort.
fn normalize_models_list(items: Vec<&Value>) -> Vec<NousModel> {
    let mut out: Vec<NousModel> = items
        .into_iter()
        .filter(|m| is_text_capable(m))
        .filter_map(normalize_one)
        .collect();
    // Stable sort: nousresearch/ ids first.
    out.sort_by_key(|m| if is_nous_prefixed(&m.id) { 0 } else { 1 });
    out
}

/// `isZeroPrice(v)` — `v !== null && v !== undefined && Number(v) === 0`.
fn is_zero_price(v: Option<&Value>) -> bool {
    let Some(x) = v else { return false };
    !x.is_null() && js_to_number(x) == 0.0
}

// ---- exports ------------------------------------------------------------------

const CHAT_COMPLETIONS_URL: &str = "https://inference-api.nousresearch.com/v1/chat/completions";
// `JSON.stringify` of the probe request body, keys in source order.
const PROBE_BODY: &str = "{\"model\":\"poolside/laguna-xs-2.1:free\",\"messages\":[{\"role\":\"user\",\"content\":\"ping\"}],\"max_tokens\":1,\"stream\":false}";

/// `normalizeNousModels(payload)`.
pub fn normalize_nous_models(payload: &Value) -> Vec<NousModel> {
    normalize_models_list(raw_models(payload))
}

/// `normalizeNousFreeModels(payload)` — free-tier filter on top of
/// [`normalize_nous_models`], then stable descending `contextLength`
/// sort.
pub fn normalize_nous_free_models(payload: &Value) -> Vec<NousModel> {
    let free: Vec<&Value> = raw_models(payload)
        .into_iter()
        .filter(|m| {
            let pricing = safe_prop(m, "pricing");
            is_text_capable(m)
                && is_zero_price(pricing.and_then(|p| safe_prop(p, "prompt")))
                && is_zero_price(pricing.and_then(|p| safe_prop(p, "completion")))
                && as_positive_integer(context_length_raw(m)).is_some_and(|n| n >= 200000.0)
        })
        .collect();
    let mut out = normalize_models_list(free);
    // `.sort((a, b) => (b.contextLength || 0) - (a.contextLength || 0))`
    out.sort_by(|a, b| {
        let ca = a.context_length.unwrap_or(0.0);
        let cb = b.context_length.unwrap_or(0.0);
        cb.partial_cmp(&ca).unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// `createNousApiKeyProbe(apiKey)` — `Bearer ${apiKey}` uses JS
/// `String()` coercion over the plain-JSON domain.
pub fn create_nous_api_key_probe(api_key: &Value) -> NousApiKeyProbe {
    NousApiKeyProbe {
        url: CHAT_COMPLETIONS_URL,
        method: "POST",
        authorization: format!("Bearer {}", js_to_string(api_key)),
        content_type: "application/json",
        body: PROBE_BODY,
    }
}

/// `isNousApiKeyAccepted(status)` — `status >= 200 && status < 300`
/// via JS `ToNumber`.
pub fn is_nous_api_key_accepted(status: &Value) -> bool {
    let n = js_to_number(status);
    (200.0..300.0).contains(&n)
}

/// `getNousApiKeyValidationError(status)`.
pub fn get_nous_api_key_validation_error(status: &Value) -> String {
    // `status === 401 || status === 403` — strict, numbers only.
    if let Value::Number(n) = status
        && matches!(n.as_f64(), Some(401.0 | 403.0))
    {
        return "Invalid or inactive API key".to_string();
    }
    format!(
        "Unable to verify API key (Nous returned {})",
        js_to_string(status)
    )
}
