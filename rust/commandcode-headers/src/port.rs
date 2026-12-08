//! The Rust port of `open-sse/shared/commandCodeHeaders.js` — `slugifyPath`.
//!
//! Mirrors @sindresorhus/slugify defaults: custom char replacements,
//! Unicode NFD decomposition with combining-mark strip, decamelize,
//! lowercase, non `[a-z0-9]` → `-`, trim dashes.

#![forbid(unsafe_code)]

use serde_json::Value;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

fn replacement(ch: char) -> Option<&'static str> {
    Some(match ch {
        '&' => " and ",
        '🦄' => " unicorn ",
        '♥' => " love ",
        'ß' => "ss",
        'ẞ' => "Ss",
        'ä' => "ae",
        'Ä' => "Ae",
        'ö' => "oe",
        'Ö' => "Oe",
        'ü' => "ue",
        'Ü' => "Ue",
        'Æ' => "AE",
        'æ' => "ae",
        'Ø' => "O",
        'ø' => "o",
        'Œ' => "OE",
        'œ' => "oe",
        'Ð' => "D",
        'ð' => "d",
        'Đ' => "D",
        'đ' => "d",
        'Þ' => "TH",
        'þ' => "th",
        'Ł' => "L",
        'ł' => "l",
        'ı' => "i",
        _ => return None,
    })
}

/// JS `String(v ?? "")` coercion (subset).
fn js_string(v: &Value) -> String {
    if crate::js::is_undefined(v) || matches!(v, Value::Null) {
        return String::new();
    }
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                crate::js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        Value::Bool(b) => b.to_string(),
        Value::Array(items) => items
            .iter()
            .map(|x| {
                if crate::js::is_undefined(x) || matches!(x, Value::Null) {
                    String::new()
                } else {
                    js_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => {
            if let Some(n) = crate::js::as_number(v) {
                crate::js::number_to_string(n)
            } else if let Some(units) = crate::js::string_units(v) {
                String::from_utf16_lossy(&units).to_string()
            } else {
                "[object Object]".to_string()
            }
        }
    }
}

static RE_DECAMEL_1: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"([A-Z]{2,})([0-9]+)").unwrap());
static RE_DECAMEL_2: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"([a-z0-9]+)([A-Z]{2,})").unwrap());
static RE_DECAMEL_3: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"([a-z0-9])([A-Z])").unwrap());
static RE_DECAMEL_4: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"([A-Z]+)([A-Z][a-rt-z0-9]+)").unwrap());
static RE_NON_ALNUM: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"[^a-z0-9]+").unwrap());
static RE_DASH_TRIM: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^-+|-+$").unwrap());

/// Port of `slugifyPath` (`open-sse/shared/commandCodeHeaders.js:40`).
pub fn slugify_path(value: Value) -> Result<Value, String> {
    let input = js_string(&value);

    // transliterate: per-code-point replacement, then NFD + strip U+0300..=U+036F
    let mut out = String::new();
    for ch in input.chars() {
        match replacement(ch) {
            Some(r) => out.push_str(r),
            None => out.push(ch),
        }
    }
    let decomposed: String = out
        .nfd()
        .filter(|c| !('\u{0300}'..='\u{036f}').contains(c))
        .collect();

    // decamelize: four sequential global replaces
    let d = RE_DECAMEL_1.replace_all(&decomposed, "$1 $2");
    let d = RE_DECAMEL_2.replace_all(&d, "$1 $2");
    let d = RE_DECAMEL_3.replace_all(&d, "$1 $2");
    let d = RE_DECAMEL_4.replace_all(&d, "$1 $2");

    let lower = d.to_lowercase();
    let slug = RE_NON_ALNUM.replace_all(&lower, "-");
    let slug = RE_DASH_TRIM.replace_all(&slug, "");
    Ok(Value::String(slug.into_owned()))
}
