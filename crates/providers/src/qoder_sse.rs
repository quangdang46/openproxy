#![forbid(unsafe_code)]

// The real API above is `unsafe`-free and uses no JS-semantics helpers.
// scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::{Map, Value};

/// Canonicalized Qoder usage — the OpenAI `usage` shape
/// `stream.js`/the Claude translator consume.
#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalUsage {
    pub prompt_tokens: f64,
    pub completion_tokens: f64,
    pub total_tokens: f64,
    /// `cached_tokens` — emitted top-level only when `Some`.
    pub cached_tokens: Option<f64>,
    /// `prompt_tokens_details` — the spread details object (with
    /// `cached_tokens`/`cache_creation_tokens` folded in); `None` when
    /// empty, matching JS omission.
    pub prompt_tokens_details: Option<Value>,
    /// `completion_tokens_details` — echoed verbatim.
    pub completion_tokens_details: Option<Value>,
    pub reasoning_tokens: Option<f64>,
}

impl CanonicalUsage {
    /// The JS-shaped `usage` object (key order matches the original's
    /// insertion order; numbers render as JS numbers — integral values
    /// as integers).
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("prompt_tokens".into(), js_num(self.prompt_tokens));
        m.insert("completion_tokens".into(), js_num(self.completion_tokens));
        m.insert("total_tokens".into(), js_num(self.total_tokens));
        if let Some(c) = self.cached_tokens {
            m.insert("cached_tokens".into(), js_num(c));
        }
        if let Some(d) = &self.prompt_tokens_details {
            m.insert("prompt_tokens_details".into(), d.clone());
        }
        if let Some(d) = &self.completion_tokens_details {
            m.insert("completion_tokens_details".into(), d.clone());
        }
        if let Some(r) = self.reasoning_tokens {
            m.insert("reasoning_tokens".into(), js_num(r));
        }
        Value::Object(m)
    }
}

/// A finite JS number as `serde_json::Value` — integral values within
/// 2^53 serialize as integers (what `JSON.stringify` produces for the
/// JS original's numbers).
fn js_num(n: f64) -> Value {
    debug_assert!(n.is_finite());
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        Value::from(n as i64)
    } else {
        Value::from(n)
    }
}

/// JS truthiness on plain JSON.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `obj.key` / `obj?.key` — objects only; primitives yield `undefined`.
/// Keeps `null` (the `?.`/direct-access distinction matters for `num`).
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key),
        _ => None,
    }
}

/// `obj.key ?? …` operand — skips `null` AND absent (`undefined`).
fn prop_nullish<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    prop(v, key).filter(|x| !x.is_null())
}

/// First non-nullish (`??`) of the named props.
fn first_nullish<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    for k in keys {
        if let Some(p) = prop_nullish(v, k) {
            return Some(p);
        }
    }
    None
}

/// `Number(v)` — finite number or `None` (JS `NaN`/`Infinity` → the
/// `num()` wrapper's `null`). `None` input = JS `undefined`.
fn js_to_number(v: Option<&Value>) -> Option<f64> {
    let v = v?;
    let n = match v {
        // `Number(null)` is 0 — reached via direct (non-`??`) reads.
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
        Value::Array(_) => {
            // `Number(array)` = `Number(array.join(","))` — elements
            // stringify, null/undefined become empty.
            let joined = v
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|x| match x {
                            Value::Null => String::new(),
                            other => js_string(other),
                        })
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            js_string_to_number(&joined)
        }
        _ => f64::NAN,
    };
    if n.is_finite() { Some(n) } else { None }
}

/// JS `Number(string)`.
fn js_string_to_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    // Hex / binary / octal literals — no sign allowed before the prefix
    // (`Number("-0x10")` is NaN in JS).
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
    // Decimal: optional sign, then the usual float grammar.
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

/// JS `String(v)` for the values array-join can carry.
fn js_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(), // join maps null → ""
        Value::Bool(b) => b.to_string(),
        Value::Number(_) => js_num_or_nan_string(v),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// V8 `Number::toString` for finite numbers inside join contexts.
fn js_num_or_nan_string(v: &Value) -> String {
    match v.as_f64() {
        Some(n) if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 => (n as i64).to_string(),
        Some(n) => serde_json::to_string(&n).unwrap_or_default(),
        None => "NaN".to_string(),
    }
}

/// `num(v)` from the source: `Number(v)` kept only when finite.
fn num(v: Option<&Value>) -> Option<f64> {
    js_to_number(v)
}

/// `{...src}` object spread: objects copy entries; arrays spread to
/// index keys; anything else yields `{}`.
fn spread_object(src: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    match src {
        Some(Value::Object(m)) => {
            for (k, v) in m {
                out.insert(k.clone(), v.clone());
            }
        }
        Some(Value::Array(a)) => {
            for (i, v) in a.iter().enumerate() {
                out.insert(i.to_string(), v.clone());
            }
        }
        _ => {}
    }
    out
}

/// Canonicalize a Qoder/OpenAI usage object.
///
/// Port of `canonicalizeQoderUsage`
/// (`open-sse/shared/qoder/sse.js`). `usage` is the decoded provider
/// usage JSON; `None` models the JS `null` return.
pub fn canonicalize_qoder_usage(usage: &Value) -> Option<CanonicalUsage> {
    // `!usage || typeof usage !== "object" || Array.isArray(usage)` → null.
    if !js_truthy(usage) || !matches!(usage, Value::Object(_)) {
        return None;
    }

    let prompt = num(first_nullish(usage, &["prompt_tokens", "input_tokens"]));
    let completion = num(first_nullish(
        usage,
        &["completion_tokens", "output_tokens"],
    ));
    if prompt.is_none() && completion.is_none() {
        return None;
    }

    // `(usage.prompt_tokens_details && typeof === "object") ? {...} : {}`
    // — arrays are `typeof "object"` and spread to index keys.
    let details_src = prop(usage, "prompt_tokens_details")
        .filter(|v| js_truthy(v) && matches!(v, Value::Object(_) | Value::Array(_)));
    let mut details = spread_object(details_src);

    // `??` picks the raw value first; `num()` coerces once — a
    // present-but-non-numeric value must NOT fall through.
    let details_value = Value::Object(details.clone());
    let cached_raw = prop_nullish(&details_value, "cached_tokens").or_else(|| {
        first_nullish(
            usage,
            &[
                "cached_tokens",
                "prompt_cache_hit_tokens",
                "cache_read_input_tokens",
            ],
        )
    });
    let cached = num(cached_raw);
    let cache_creation_raw = prop_nullish(&details_value, "cache_creation_tokens")
        .or_else(|| prop_nullish(usage, "cache_creation_input_tokens"));
    let cache_creation = num(cache_creation_raw);

    // `prompt || 0` / `completion || 0`: num() already yields
    // number-or-null; normalize -0 to +0 as JS `||` does.
    let prompt_tokens = match prompt {
        Some(p) if p != 0.0 => p,
        _ => 0.0,
    };
    let completion_tokens = match completion {
        Some(c) if c != 0.0 => c,
        _ => 0.0,
    };

    // `total_tokens: num(usage.total_tokens) ?? (prompt + completion)` —
    // `prop` (not `prop_nullish`): `null` reaches `num` → `Number(null)`
    // = 0, it does NOT fall back.
    let total = num(prop(usage, "total_tokens")).unwrap_or(prompt_tokens + completion_tokens);

    if let Some(c) = cached {
        details.insert("cached_tokens".into(), js_num(c));
    }
    if let Some(cc) = cache_creation {
        details.insert("cache_creation_tokens".into(), js_num(cc));
    }
    let details_value = if details.is_empty() {
        None
    } else {
        Some(Value::Object(details))
    };

    // `usage.completion_tokens_details && typeof === "object"` → as-is.
    let completion_details = prop(usage, "completion_tokens_details")
        .filter(|v| js_truthy(v) && matches!(v, Value::Object(_) | Value::Array(_)))
        .cloned();

    // `usage.reasoning_tokens ?? usage.completion_tokens_details
    //   ?.reasoning_tokens` — `?.` keeps null (num(null) = 0).
    let ctd = prop(usage, "completion_tokens_details").unwrap_or(&Value::Null);
    let reasoning_raw =
        prop_nullish(usage, "reasoning_tokens").or_else(|| prop(ctd, "reasoning_tokens"));
    let reasoning = num(reasoning_raw);

    Some(CanonicalUsage {
        prompt_tokens,
        completion_tokens,
        total_tokens: total,
        cached_tokens: cached,
        prompt_tokens_details: details_value,
        completion_tokens_details: completion_details,
        reasoning_tokens: reasoning,
    })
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
        _ => !is_undef(v),
    }
}

/// `a?.b` / member access: primitives yield undefined.
fn prop_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !is_undef(x)),
        _ => None,
    }
}

/// `a ?? b`: skips null AND undefined.
fn prop_nullish_value<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key).filter(|x| !x.is_null() && !is_undef(x)),
        _ => None,
    }
}

/// First non-nullish of the named props.
fn first_nullish_value<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    for k in keys {
        if let Some(p) = prop_nullish_value(v, k) {
            return Some(p);
        }
    }
    None
}

/// `Number(v)` for the values the wire can carry. `None` input = JS `undefined`.
fn js_to_number_value(v: Option<&Value>) -> Option<f64> {
    let v = v?;
    let n = match v {
        Value::Null => 0.0,
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::Object(o) if o.len() == 1 && o.contains_key("$num") => {
            match o.get("$num").and_then(|x| x.as_str()) {
                Some("NaN") => f64::NAN,
                Some("Infinity") => f64::INFINITY,
                Some("-Infinity") => f64::NEG_INFINITY,
                Some("-0") => -0.0,
                _ => f64::NAN,
            }
        }
        Value::String(s) => js_string_to_number_value(s),
        Value::Array(_) => {
            // Number(array) = Number(array.join(",")) — elements stringify,
            // null/undefined become empty.
            let joined = v
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|x| match x {
                            Value::Null => String::new(),
                            other if is_undef(other) => String::new(),
                            other => js_string_value(other),
                        })
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            js_string_to_number_value(&joined)
        }
        _ => f64::NAN,
    };
    if n.is_finite() { Some(n) } else { None }
}

/// JS `Number(string)`.
fn js_string_to_number_value(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    // Hex / binary / octal literals — no sign allowed before the prefix
    // (Number("-0x10") is NaN in JS).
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
    // Decimal: optional sign, then the usual float grammar. Anything else —
    // including signed radix forms like "-0x10" and non-finite spellings —
    // is NaN or non-finite, both of which `num_value()` collapses to null.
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

/// JS `String(v)` for wire-representable values.
fn js_string_value(v: &Value) -> String {
    match v {
        Value::Null => String::new(), // String(null) is "null", but callers
        // only reach here through array join where null → "".
        Value::Bool(b) => b.to_string(),
        Value::Number(_) => {
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
        }
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(o) if o.len() == 1 && o.contains_key("$undefined") => String::new(),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// `num_value(v)` from the source: `Number(v)` kept only when finite, else null.
fn num_value(v: Option<&Value>) -> Option<f64> {
    js_to_number_value(v)
}

/// `{...src}` object spread: objects copy entries (undefined markers stay
/// markers, as JS spread preserves `undefined` values); arrays spread to
/// index keys; anything else yields `{}`.
fn spread_object_value(src: Option<&Value>) -> Value {
    match src {
        Some(Value::Object(m)) => {
            let mut out = Map::new();
            for (k, v) in m {
                out.insert(k.clone(), v.clone());
            }
            Value::Object(out)
        }
        Some(Value::Array(a)) => {
            let mut out = Map::new();
            for (i, v) in a.iter().enumerate() {
                out.insert(i.to_string(), v.clone());
            }
            Value::Object(out)
        }
        _ => Value::Object(Map::new()),
    }
}

fn set_num(out: &mut Map<String, Value>, key: &str, v: f64) {
    out.insert(key.to_string(), js_values::js::number(v));
}

/// Port of `canonicalizeQoderUsage` (`open-sse/shared/qoder/sse.js:23`).
pub fn canonicalize_qoder_usage_value(usage: Value) -> Result<Value, String> {
    // `!usage || typeof usage !== "object" || Array.isArray(usage)` → null.
    if !js_truthy_value(&usage)
        || !(matches!(usage, Value::Object(_)))
        || matches!(usage, Value::Array(_))
    {
        return Ok(Value::Null);
    }

    let prompt = num_value(first_nullish_value(
        &usage,
        &["prompt_tokens", "input_tokens"],
    ));
    let completion = num_value(first_nullish_value(
        &usage,
        &["completion_tokens", "output_tokens"],
    ));
    if prompt.is_none() && completion.is_none() {
        return Ok(Value::Null);
    }

    // `(usage.prompt_tokens_details && typeof === "object") ? {...} : {}`
    let details_src = prop_value(&usage, "prompt_tokens_details")
        .filter(|v| js_truthy_value(v) && matches!(v, Value::Object(_) | Value::Array(_)));
    let mut details = spread_object_value(details_src);

    // `??` picks the raw value first; `num_value()` coerces once — a present-but-
    // nullish-skipped value must NOT fall through after coercion.
    let cached_raw = prop_nullish_value(&details, "cached_tokens").or_else(|| {
        first_nullish_value(
            &usage,
            &[
                "cached_tokens",
                "prompt_cache_hit_tokens",
                "cache_read_input_tokens",
            ],
        )
    });
    let cached = num_value(cached_raw);
    let cache_creation_raw = prop_nullish_value(&details, "cache_creation_tokens")
        .or_else(|| prop_nullish_value(&usage, "cache_creation_input_tokens"));
    let cache_creation = num_value(cache_creation_raw);

    // `prompt || 0` / `completion || 0`: num_value() already yields number-or-null;
    // normalize -0 to +0 as JS `||` does.
    let prompt_tokens = prompt.unwrap_or(0.0);
    let prompt_tokens = if prompt_tokens == 0.0 {
        0.0
    } else {
        prompt_tokens
    };
    let completion_tokens = completion.unwrap_or(0.0);
    let completion_tokens = if completion_tokens == 0.0 {
        0.0
    } else {
        completion_tokens
    };

    let mut out = Map::new();
    set_num(&mut out, "prompt_tokens", prompt_tokens);
    set_num(&mut out, "completion_tokens", completion_tokens);
    let total =
        num_value(prop_value(&usage, "total_tokens")).unwrap_or(prompt_tokens + completion_tokens);
    set_num(&mut out, "total_tokens", total);

    if let Value::Object(dm) = &mut details {
        if let Some(c) = cached {
            set_num(&mut out, "cached_tokens", c);
            set_num(dm, "cached_tokens", c);
        }
        if let Some(cc) = cache_creation {
            set_num(dm, "cache_creation_tokens", cc);
        }
    }
    let details_nonempty = matches!(&details, Value::Object(m) if !m.is_empty());
    if details_nonempty {
        out.insert("prompt_tokens_details".to_string(), details);
    }

    // `usage.completion_tokens_details && typeof === "object"` → assigned as-is.
    if let Some(ctd) = prop_value(&usage, "completion_tokens_details")
        .filter(|v| js_truthy_value(v) && matches!(v, Value::Object(_) | Value::Array(_)))
    {
        out.insert("completion_tokens_details".to_string(), ctd.clone());
    }
    // `usage.reasoning_tokens ?? usage.completion_tokens_details?.reasoning_tokens`
    // — `?.` keeps null (→ num_value(null) = 0), `??` only skips nullish upstream.
    let ctd = prop_value(&usage, "completion_tokens_details").unwrap_or(&Value::Null);
    let reasoning_raw = prop_nullish_value(&usage, "reasoning_tokens")
        .or_else(|| prop_value(ctd, "reasoning_tokens"));
    let reasoning = num_value(reasoning_raw);
    if let Some(r) = reasoning {
        set_num(&mut out, "reasoning_tokens", r);
    }

    Ok(Value::Object(out))
}
