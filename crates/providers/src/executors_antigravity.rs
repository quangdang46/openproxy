#![forbid(unsafe_code)]

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// The seven fields Google's `generateContent` rejects, in the JS
/// table's order (`oracle.mjs:18-26`, `antigravity.js:43-51`).
pub const REQUEST_BLACKLIST: &[&str] = &[
    "output_config",
    "thinking",
    "reasoning_effort",
    "reasoning",
    "enable_thinking",
    "thinking_budget",
    "thinkingConfig",
];

/// A well-formed sanitized tool name, or the exact UTF-16 code units
/// when the JS substitution/substring left a lone surrogate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SanitizedName {
    WellFormed(String),
    IllFormed(Vec<u16>),
}

impl SanitizedName {
    /// The exact JS string as a Rust `String`; lone surrogates become
    /// U+FFFD (`String::from_utf16_lossy`), matching [`Self::as_str`]
    /// callers that only need display text.
    pub fn into_string(self) -> String {
        match self {
            Self::WellFormed(s) => s,
            Self::IllFormed(units) => String::from_utf16_lossy(&units),
        }
    }

    /// Display text; `None` only when the units cannot be decoded.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::WellFormed(s) => Some(s),
            Self::IllFormed(_) => None,
        }
    }

    /// The result as a JSON string, or a `$utf16` marker for an
    pub fn to_value(&self) -> Value {
        match self {
            Self::WellFormed(s) => Value::String(s.clone()),
            Self::IllFormed(units) => serde_json::json!({ "$utf16": units }),
        }
    }
}

/// JS `_sanitizeFunctionName` (`oracle.mjs:40-48`): falsy →
/// `"_unknown"`; replace every code unit outside
/// `[a-zA-Z0-9_.:-]` with `_`, prefix `_` unless the first unit is a
/// letter or `_`, then cut to 64 UTF-16 units.
///
/// Returns `Err` with the recorded V8 message for a truthy non-string
/// input (`name.replace is not a function`).
pub fn sanitize_function_name(name: &Value) -> Result<SanitizedName, String> {
    if !js_truthy(name) {
        return Ok(SanitizedName::WellFormed("_unknown".into()));
    }
    let units =
        js_string_units(name).ok_or_else(|| "name.replace is not a function".to_string())?;
    if units.is_empty() {
        return Ok(SanitizedName::WellFormed("_unknown".into()));
    }

    let mut out: Vec<u16> = Vec::with_capacity(units.len() + 1);
    for &u in &units {
        let keep = matches!(
            u,
            0x30..=0x39 | 0x41..=0x5a | 0x61..=0x7a | 0x5f | 0x2e | 0x3a | 0x2d
        );
        out.push(if keep { u } else { 0x5f });
    }
    let first_ok = out
        .first()
        .is_some_and(|&u| (0x41..=0x5a).contains(&u) || (0x61..=0x7a).contains(&u) || u == 0x5f);
    if !first_ok {
        out.insert(0, 0x5f);
    }
    out.truncate(64);
    Ok(match String::from_utf16(&out) {
        Ok(s) => SanitizedName::WellFormed(s),
        Err(_) => SanitizedName::IllFormed(out),
    })
}

/// Delete the seven blacklisted fields from `obj`, returning it. The
/// JS original mutates its argument; the oracle clones it first via
/// `JSON.parse(JSON.stringify(obj))`, which this owned API models.
/// `null`/`undefined` produce the recorded V8 TypeError; primitives
/// are returned unchanged (property deletion on a boxed primitive is
/// a no-op in JS).
pub fn strip_blacklisted(mut obj: Value) -> Result<Value, String> {
    if obj.is_null() {
        return Err("Cannot convert undefined or null to object".into());
    }
    if let Value::Object(map) = &mut obj {
        for key in REQUEST_BLACKLIST {
            map.remove(*key);
        }
    }
    Ok(obj)
}

/// JS `_isImageModel` (`oracle.mjs:56-62`): falsy → `false`, else
/// `/image/i.test(String(model))`. `/imagen/i` and
/// `/image-generation/i` are subsumed by `/image/i`.
pub fn is_image_model(model: &Value) -> bool {
    if !js_truthy(model) {
        return false;
    }
    contains_ascii_case_insensitive(&js_to_string(model), "image")
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    haystack.windows(needle.len()).any(|w| {
        w.iter()
            .zip(needle)
            .all(|(&a, &b)| a.eq_ignore_ascii_case(&b))
    })
}

/// `{ aspectRatio }` parsed from a model name's `WxH` suffix
/// (`oracle.mjs:64-83`). Both dimensions ≤ 16 stay verbatim; larger
/// resolutions are reduced by the floating-point Euclid recursion
/// (JS `gcd(a,b) => b ? gcd(b,a%b) : a`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageConfig {
    pub aspect_ratio: String,
}

impl ImageConfig {
    /// The JS result object (`{"aspectRatio": "…"}`).
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert(
            "aspectRatio".into(),
            Value::String(self.aspect_ratio.clone()),
        );
        Value::Object(map)
    }
}

/// Returns `Err` with the recorded V8 message for a non-string model.
pub fn parse_image_config(model: &Value) -> Result<ImageConfig, String> {
    if model.is_null() {
        return Err("Cannot read properties of null (reading 'match')".into());
    }
    // `$utf16` markers are JS strings on the wire, but a lone surrogate
    // cannot be represented as `&str`; the compat port handles them.
    let text = match model {
        Value::String(s) => s.as_str(),
        _ => return Err("model.match is not a function".into()),
    };
    let aspect_ratio = match_resolution(text)
        .map(|(w, h)| {
            if w <= 16.0 && h <= 16.0 {
                format!("{}:{}", js_number_to_string(w), js_number_to_string(h))
            } else {
                let d = js_gcd(w, h);
                format!(
                    "{}:{}",
                    js_number_to_string(w / d),
                    js_number_to_string(h / d)
                )
            }
        })
        .unwrap_or_else(|| "1:1".to_string());
    Ok(ImageConfig { aspect_ratio })
}

/// JS `model.match(/(\d+)x(\d+)$/)` — the suffix must end the string.
fn match_resolution(model: &str) -> Option<(f64, f64)> {
    let x_at = model.rfind('x')?;
    let (w, h) = model.split_at(x_at);
    let h = &h[1..];
    if h.is_empty() || w.is_empty() || !h.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Digits must run to the start of the suffix for the `$` anchor:
    // `model-16x9` → w = "16", not "-16".
    let digits = w.bytes().rev().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    Some((js_parse_int(&w[w.len() - digits..]), js_parse_int(h)))
}

/// JS `parseInt` on a digit prefix.
fn js_parse_int(s: &str) -> f64 {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<f64>().unwrap_or(f64::NAN)
}

/// `gcd(a, b) => b ? gcd(b, a % b) : a` on JS numbers; JS falsy
/// includes `0`, `-0` and `NaN`.
fn js_gcd(a: f64, b: f64) -> f64 {
    if b != 0.0 && !b.is_nan() {
        js_gcd(b, a % b)
    } else {
        a
    }
}

/// A UUID v4-shaped deterministic id from `seed`
/// (`oracle.mjs:85-94`): sha256 of `String(seed || "antigravity")`,
/// first 16 bytes with version/variant bits set, dashed lowercase hex.
/// An absent or falsy seed uses `"antigravity"`.
pub fn uuid_from_seed(seed: Option<&str>) -> String {
    let text = seed.filter(|s| !s.is_empty()).unwrap_or("antigravity");
    let digest = Sha256::digest(text.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

// ── plain-JSON helpers (no JS-semantics engine in this module) ──────────────

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn js_string_units(v: &Value) -> Option<Vec<u16>> {
    match v {
        Value::String(s) => Some(s.encode_utf16().collect()),
        Value::Object(o) if o.len() == 1 => o
            .get("$utf16")?
            .as_array()?
            .iter()
            .map(|u| u.as_u64().and_then(|u| u16::try_from(u).ok()))
            .collect(),
        _ => None,
    }
}

fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| match x {
                Value::Null => String::new(),
                other => js_to_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// JS `Number#toString` for the integral dimensions emitted by
/// `parseImageConfig` (V8 prints `-0` as `0`).
fn js_number_to_string(n: f64) -> String {
    if n == 0.0 {
        "0".into()
    } else if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        (n as i64).to_string()
    } else {
        serde_json::to_string(&n).unwrap_or_default()
    }
}

// ---- ported engine section ----
use serde_json::json;
use std::sync::LazyLock;

use js_values::js;
static IMAGE_PATTERN: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)image").expect("valid regex"));

static RES_SUFFIX_PATTERN: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(\d+)x(\d+)$").expect("valid regex"));

// ─── sanitizeFunctionName ────────────────────────────────────────────────────

/// Port of `sanitizeFunctionName` (`oracle.mjs`): falsy → `"_unknown"`;
/// truthy non-strings throw `name.replace is not a function`; the replace and
/// `substring(0, 64)` run on UTF-16 code units (JS regex sees each surrogate
/// half separately).
pub fn sanitize_function_name_value(name: Value) -> Result<Value, String> {
    if !js::js_truthy(&name) {
        return Ok(json!("_unknown"));
    }
    if !js::js_is_string(&name) {
        return Err("name.replace is not a function".into());
    }
    let units = js::string_units(&name).unwrap_or_default();
    // An empty string is falsy in JS (the `$utf16` marker slips past
    // `js_truthy`, so check units directly).
    if units.is_empty() {
        return Ok(json!("_unknown"));
    }
    // `name.replace(/[^a-zA-Z0-9_.:\-]/g, "_")` — per UTF-16 unit.
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    for &u in &units {
        let keep = matches!(u,
            0x30..=0x39 | 0x41..=0x5a | 0x61..=0x7a | 0x5f | 0x2e | 0x3a | 0x2d);
        out.push(if keep { u } else { 0x5f }); // '_'
    }
    // `!/^[a-zA-Z_]/.test(s)` → prepend '_'.
    let first_ok = out
        .first()
        .is_some_and(|&u| (0x41..=0x5a).contains(&u) || (0x61..=0x7a).contains(&u) || u == 0x5f);
    if !first_ok {
        out.insert(0, 0x5f);
    }
    // `s.substring(0, 64)` — UTF-16 units; keep units losslessly so lone
    // surrogates cross as a `$utf16` marker.
    let end = 64.min(out.len());
    Ok(js::utf16_string(&out[..end]))
}

// ─── stripBlacklisted ────────────────────────────────────────────────────────

const BLACKLIST: &[&str] = &[
    "output_config",
    "thinking",
    "reasoning_effort",
    "reasoning",
    "enable_thinking",
    "thinking_budget",
    "thinkingConfig",
];

/// `JSON.parse(JSON.stringify(v))` — same clone the oracle wrapper applies.
fn json_clone(v: &Value) -> Result<Value, String> {
    match js::js_stringify(v)? {
        Some(text) => serde_json::from_str(&text).map_err(|e| format!("SyntaxError: {e}")),
        None => Ok(js::undefined()),
    }
}

/// Port of `stripBlacklisted` (`oracle.mjs` wrapper): clone, delete the seven
/// blacklisted keys, return the clone.
pub fn strip_blacklisted_value(obj: Value) -> Result<Value, String> {
    let mut clone = if js::is_undef(&obj) {
        js::undefined()
    } else {
        json_clone(&obj)?
    };
    // `delete obj[key]` — null/undefined throw the V8 TypeError; primitives
    // box and the deletes are no-ops.
    if matches!(clone, Value::Null) || js::is_undef(&clone) {
        return Err("Cannot convert undefined or null to object".into());
    }
    if let Value::Object(o) = &mut clone {
        for key in BLACKLIST {
            o.remove(*key);
        }
    }
    Ok(clone)
}

// ─── isImageModel ────────────────────────────────────────────────────────────

/// Port of `isImageModel` (`oracle.mjs`): falsy → false; truthy →
/// `IMAGE_MODEL_PATTERNS.some(p => p.test(model))` where `test` does
/// `ToString(model)`. `/image/i` subsumes `/imagen/i` and
/// `/image-generation/i`.
pub fn is_image_model_value(model: Value) -> Result<Value, String> {
    if !js::js_truthy(&model) {
        return Ok(json!(false));
    }
    let s = js::js_to_string(&model);
    Ok(json!(IMAGE_PATTERN.is_match(&s)))
}

// ─── parseImageConfig ────────────────────────────────────────────────────────

/// Port of `parseImageConfig` (`oracle.mjs`).
pub fn parse_image_config_value(model: Value) -> Result<Value, String> {
    if matches!(model, Value::Null) {
        return Err("Cannot read properties of null (reading 'match')".into());
    }
    if js::is_undef(&model) {
        return Err("Cannot read properties of undefined (reading 'match')".into());
    }
    if !js::js_is_string(&model) {
        return Err("model.match is not a function".into());
    }
    let text = js::string_text(&model).unwrap_or_default();
    let mut aspect = "1:1".to_string();
    if let Some(caps) = RES_SUFFIX_PATTERN.captures(&text) {
        let w = js_parse_int_value(&caps[1]);
        let h = js_parse_int_value(&caps[2]);
        if w <= 16.0 && h <= 16.0 {
            aspect = format!("{}:{}", js::number_to_string(w), js::number_to_string(h));
        } else {
            let d = js_gcd_value(w, h);
            aspect = format!(
                "{}:{}",
                js::number_to_string(w / d),
                js::number_to_string(h / d)
            );
        }
    }
    let mut out = Map::new();
    out.insert("aspectRatio".to_string(), json!(aspect));
    Ok(Value::Object(out))
}

/// JS `parseInt(s)` — leading decimal digits → f64.
fn js_parse_int_value(s: &str) -> f64 {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<f64>().unwrap_or(f64::NAN)
}

/// The oracle's `gcd(a, b) => b ? gcd(b, a % b) : a` on JS numbers.
fn js_gcd_value(a: f64, b: f64) -> f64 {
    // JS `b ? gcd(b, a % b) : a` — falsy means 0, -0 or NaN.
    if b != 0.0 && !b.is_nan() {
        js_gcd_value(b, a % b)
    } else {
        a
    }
}

// ─── uuidFromSeed ────────────────────────────────────────────────────────────

/// Port of `uuidFromSeed` (`oracle.mjs`): sha256 of
/// `String(seed || "antigravity")`, first 16 bytes with v4/variant bits set,
/// dashed hex.
pub fn uuid_from_seed_value(seed: Value) -> Result<Value, String> {
    let s = if js::js_truthy(&seed) {
        js::js_to_string(&seed)
    } else {
        "antigravity".to_string()
    };
    let digest = Sha256::digest(s.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(json!(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )))
}
