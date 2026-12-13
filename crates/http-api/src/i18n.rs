// ===== `rust/i18n` (micro-crate `i18n`) =====
//! The Rust port of `src/i18n/`.
//!
//! Only the pure `config.js` functions are ported: `normalizeLocale` and
//! `isSupportedLocale`. The `runtime.js` exports (`translate`,
//! `getCurrentLocale`, `onLocaleChange`, `initRuntimeI18n`,
//! `reloadTranslations`) read or mutate module state (`currentLocale`,
//! `translationMap`, `reloadCallbacks`) that is owned by browser-only code
//! (`document`, `fetch`, `MutationObserver`) and stays in JS — see
//!

use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// Embedded data (src/i18n/config.js). `LOCALES`, `DEFAULT_LOCALE`,
// `LOCALE_COOKIE` and `LOCALE_NAMES` are const exports, not functions; their
// data lives here.
// ---------------------------------------------------------------------------

/// `LOCALES` (config.js:1-37) — the order is part of the data even though
/// `isSupportedLocale` only needs membership.
fn locales() -> &'static [&'static str] {
    &[
        "en", "vi", "zh-CN", "zh-TW", "ja", "pt-BR", "pt-PT", "ko", "es", "de", "fr", "he", "ar",
        "ru", "pl", "cs", "nl", "tr", "uk", "tl", "id", "km", "th", "hi", "bn", "ur", "ro", "sv",
        "it", "el", "hu", "fi", "da", "no", "fa",
    ]
}

/// `LOCALE_NAMES` (config.js:41-77).
#[allow(dead_code)]
fn locale_names() -> &'static [(&'static str, &'static str)] {
    &[
        ("en", "English"),
        ("vi", "Tiếng Việt"),
        ("zh-CN", "简体中文"),
        ("zh-TW", "繁體中文"),
        ("ja", "日本語"),
        ("pt-BR", "Português (Brasil)"),
        ("pt-PT", "Português (Portugal)"),
        ("ko", "한국어"),
        ("es", "Español"),
        ("de", "Deutsch"),
        ("fr", "Français"),
        ("he", "עברית"),
        ("ar", "العربية"),
        ("ru", "Русский"),
        ("pl", "Polski"),
        ("cs", "Čeština"),
        ("nl", "Nederlands"),
        ("tr", "Türkçe"),
        ("uk", "Українська"),
        ("tl", "Tagalog"),
        ("id", "Indonesia"),
        ("th", "ไทย"),
        ("km", "ខ្មែរ"),
        ("hi", "हिन्दी"),
        ("bn", "বাংলা"),
        ("ur", "اردو"),
        ("ro", "Română"),
        ("sv", "Svenska"),
        ("it", "Italiano"),
        ("el", "Ελληνικά"),
        ("hu", "Magyar"),
        ("fi", "Suomi"),
        ("da", "Dansk"),
        ("no", "Norsk"),
        ("fa", "فارسی"),
    ]
}

/// The JS string carried by `value`, as UTF-16 code units. A plain JSON
/// string and a lone-surrogate `{"$utf16": [...]}` marker are both JS
/// strings; anything else is not.
fn js_string_units(value: &Value) -> Option<Vec<u16>> {
    js_values::js::string_units(value)
}

/// `a === b` for a JS string `value` and a Rust `&str` literal, compared as
/// UTF-16 code units like JS string equality.
fn js_str_eq(value: &Value, literal: &str) -> bool {
    js_string_units(value).is_some_and(|u| u == literal.encode_utf16().collect::<Vec<u16>>())
}

/// Port of `normalizeLocale` (`src/i18n/config.js:79`).
///
/// The source is a chain of `===` checks: `"zh"` and `"zh-CN"` both map to
/// `"zh-CN"`, every other supported tag maps to itself, and anything that is
/// not one of those strings — including non-strings — falls through to
/// `DEFAULT_LOCALE` (`"en"`). Note `"zh"` is accepted here even though it is
/// not in `LOCALES`.
pub fn normalize_locale_value(locale: Value) -> Result<Value, String> {
    if js_str_eq(&locale, "zh") || js_str_eq(&locale, "zh-CN") {
        return Ok(json!("zh-CN"));
    }
    // Every remaining accepted tag maps to itself. The accepted set is
    // exactly `LOCALES` minus `"zh-CN"` (handled above), in the same spellings.
    if let Some(units) = js_string_units(&locale)
        // A lone-surrogate string can never `===` an ASCII locale tag.
        && let Ok(s) = String::from_utf16(&units)
        && locales().contains(&s.as_str())
    {
        return Ok(Value::String(s));
    }
    Ok(json!(DEFAULT_LOCALE))
}

/// Port of `isSupportedLocale` (`src/i18n/config.js:188`).
///
/// `LOCALES.includes(locale)` — `Array.prototype.includes` uses
/// SameValueZero, and every element is a string, so this is true exactly
/// when `locale` is a JS string equal to one of `LOCALES`. `"zh"` is NOT in
/// `LOCALES`, so `isSupportedLocale("zh")` is `false` while
/// `normalizeLocale("zh")` is `"zh-CN"`.
pub fn is_supported_locale_value(locale: Value) -> Result<Value, String> {
    let supported = js_string_units(&locale).is_some_and(|units| {
        String::from_utf16(&units)
            .map(|s| locales().contains(&s.as_str()))
            .unwrap_or(false)
    });
    Ok(json!(supported))
}

// ===== typed API from `rust/i18n/src/lib.rs` =====
pub const DEFAULT_LOCALE: &str = "en";

/// `LOCALE_COOKIE` (`config.js`).
pub const LOCALE_COOKIE: &str = "locale";

/// `LOCALES` (`config.js:1-37`) — supported locale tags, in declaration
/// order (the order is part of the data even though
/// [`is_supported_locale`] only needs membership).
pub const LOCALES: &[&str] = &[
    "en", "vi", "zh-CN", "zh-TW", "ja", "pt-BR", "pt-PT", "ko", "es", "de", "fr", "he", "ar", "ru",
    "pl", "cs", "nl", "tr", "uk", "tl", "id", "km", "th", "hi", "bn", "ur", "ro", "sv", "it", "el",
    "hu", "fi", "da", "no", "fa",
];

/// `LOCALE_NAMES` (`config.js:41-77`) — display names per locale tag.
pub const LOCALE_NAMES: &[(&str, &str)] = &[
    ("en", "English"),
    ("vi", "Tiếng Việt"),
    ("zh-CN", "简体中文"),
    ("zh-TW", "繁體中文"),
    ("ja", "日本語"),
    ("pt-BR", "Português (Brasil)"),
    ("pt-PT", "Português (Portugal)"),
    ("ko", "한국어"),
    ("es", "Español"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("he", "עברית"),
    ("ar", "العربية"),
    ("ru", "Русский"),
    ("pl", "Polski"),
    ("cs", "Čeština"),
    ("nl", "Nederlands"),
    ("tr", "Türkçe"),
    ("uk", "Українська"),
    ("tl", "Tagalog"),
    ("id", "Indonesia"),
    ("th", "ไทย"),
    ("km", "ខ្មែរ"),
    ("hi", "हिन्दी"),
    ("bn", "বাংলা"),
    ("ur", "اردو"),
    ("ro", "Română"),
    ("sv", "Svenska"),
    ("it", "Italiano"),
    ("el", "Ελληνικά"),
    ("hu", "Magyar"),
    ("fi", "Suomi"),
    ("da", "Dansk"),
    ("no", "Norsk"),
    ("fa", "فارسی"),
];

/// Port of `normalizeLocale` (`src/i18n/config.js:79`).
///
/// Returns `"zh-CN"` for `"zh"`/`"zh-CN"`, the input itself when it is a
/// [`LOCALES`] member, and [`DEFAULT_LOCALE`] otherwise. The return value
/// borrows from `locale` when it passes through.
pub fn normalize_locale(locale: &str) -> &str {
    if locale == "zh" || locale == "zh-CN" {
        return "zh-CN";
    }
    if LOCALES.contains(&locale) {
        return locale;
    }
    DEFAULT_LOCALE
}

/// Port of `isSupportedLocale` (`src/i18n/config.js:188`).
///
/// `LOCALES.includes(locale)` — true exactly for a [`LOCALES`] member.
/// `"zh"` is not a member (see [`normalize_locale`]).
pub fn is_supported_locale(locale: &str) -> bool {
    LOCALES.contains(&locale)
}
