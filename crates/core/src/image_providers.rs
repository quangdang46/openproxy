#![forbid(unsafe_code)]

//! The Rust port of `open-sse/handlers/imageProviders/`.
//!
//! The 20 provider adapter modules (`openai.js`, `gemini.js`, `codex.js`,
//! `cloudflareAi.js`, the `*-web.js` scrapers, …) are default-exported
//! objects whose `submit`/`poll`/`fetchResult` methods do network I/O —
//! they are not function exports the bridge lists, and they stay JS-side.
//!
//! `not-wired`:
//! - `sleep` (`_base.js:6`) — `setTimeout` promise (timer).
//! - `urlToBase64` (`_base.js:22`) — `fetch` + `Buffer` (network).
//! - `nowSec` (`_base.js:29`) — `Date.now()` (clock; auto-marked).
//! - `getImageAdapter` (`index.js:51`) — returns the live adapter objects.
//!
//! Ported: `sizeToAspectRatio`, `isImageProvider`.

use serde_json::Value;

/// `provider in ADAPTERS` (`index.js:55`): own keys of the adapter map plus
/// the `Object.prototype` members `in` also sees. `ADAPTERS` is a plain
/// object literal, so its prototype is `Object.prototype`.
pub const IMAGE_PROVIDER_IDS: &[&str] = &[
    "openai",
    "minimax",
    "openrouter",
    "recraft",
    "vercel-ai-gateway",
    "xai",
    "sensenova",
    "sensenova-intl",
    "gemini",
    "codex",
    "sdwebui",
    "comfyui",
    "huggingface",
    "nanobanana",
    "antigravity",
    "fal-ai",
    "stability-ai",
    "black-forest-labs",
    "runwayml",
    "cloudflare-ai",
    "muse-web",
    "chatgpt-web",
    "gemini-web",
    "grok-web",
    "veoaifree-web",
    "uc-web",
];

/// Own + inherited enumerable-and-nonenumerable string keys reachable via
/// `in` on a plain object: `Object.prototype` members.
pub const OBJECT_PROTO_KEYS: &[&str] = &[
    "constructor",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "toString",
    "valueOf",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
    "__proto__",
];

/// JS `ToPropertyKey` for the `in` operator's left operand, over wire values:
/// strings stay, numbers/bools/null/undefined stringify, arrays join with
/// `,`, plain objects give `"[object Object]"`. Symbols cannot cross JSON.
fn to_property_key(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => js_values::js::number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Array(a) => a
            .iter()
            .map(|x| match x {
                Value::Null => String::new(),
                v if js_values::js::is_undefined(v) => String::new(),
                v => to_property_key_primitive(v),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(o) => {
            if js_values::js::is_undefined(v) {
                return "undefined".to_string();
            }
            if let Some(n) = js_values::js::as_number(v) {
                return js_values::js::number_to_string(n);
            }
            if let Some(u) = js_values::js::string_units(v) {
                return String::from_utf16_lossy(&u);
            }
            if o.len() == 1 {
                if let Some(b) = o.get("$bigint").and_then(Value::as_str) {
                    return b.to_string();
                }
                if o.contains_key("$map") {
                    return "[object Map]".to_string();
                }
                if o.contains_key("$set") {
                    return "[object Set]".to_string();
                }
                if o.contains_key("$bytes") || o.contains_key("$buffer") {
                    return "[object Uint8Array]".to_string();
                }
            }
            "[object Object]".to_string()
        }
    }
}

/// `ToString` for non-array values inside `to_property_key` (no nested arrays
/// beyond what JS `join` flattens one level — nested arrays stringify with
/// their own commas, which `to_property_key` already produces).
fn to_property_key_primitive(v: &Value) -> String {
    to_property_key(v)
}

/// Port of `isImageProvider` (`open-sse/handlers/imageProviders/index.js:55`).
///
/// `provider in ADAPTERS` — the `in` operator coerces its left operand with
/// `ToPropertyKey`, so numbers/booleans/null/objects all become strings.
pub fn is_image_provider_value(provider: serde_json::Value) -> Result<serde_json::Value, String> {
    let key = to_property_key(&provider);
    let hit =
        IMAGE_PROVIDER_IDS.contains(&key.as_str()) || OBJECT_PROTO_KEYS.contains(&key.as_str());
    Ok(Value::Bool(hit))
}

/// Port of `sizeToAspectRatio` (`open-sse/handlers/imageProviders/_base.js:9`).
///
/// `if (!size || typeof size !== "string") return "1:1"` then a fixed lookup.
pub fn size_to_aspect_ratio_value(size: serde_json::Value) -> Result<serde_json::Value, String> {
    // `!size` — JS falsy: null, undefined, false, 0, -0, "", NaN.
    let falsy = match &size {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64().is_none_or(|f| f == 0.0 || f.is_nan()),
        Value::String(s) => s.is_empty(),
        Value::Array(_) => false,
        Value::Object(_) => {
            if js_values::js::is_undefined(&size) {
                true
            } else if let Some(n) = js_values::js::as_number(&size) {
                n == 0.0 || n.is_nan()
            } else if let Some(u) = js_values::js::string_units(&size) {
                u.is_empty()
            } else {
                false
            }
        }
    };
    // `typeof size !== "string"`: only plain strings and `$utf16` markers.
    let units = js_values::js::string_units(&size);
    let s = match units {
        Some(u) if !falsy => Some(String::from_utf16_lossy(&u)),
        _ => None,
    };
    let mapped = match s.as_deref() {
        Some("1024x1024") => "1:1",
        Some("1024x1792") => "9:16",
        Some("1792x1024") => "16:9",
        Some("1024x1536") => "2:3",
        Some("1536x1024") => "3:2",
        _ => "1:1",
    };
    Ok(Value::String(mapped.to_string()))
}

// Typed API for `open-sse/handlers/imageProviders/` — provider detection
// and size→aspect-ratio mapping.
//
// # Crate layout
//
// - The functions below are the supported, typed Rust API (default
//   build). `port` stays compiled unconditionally: it is the verified
//   table the typed API reads — see `docs/migration/real-crate-migration.md`
//   §6a / the `web-tools` precedent.
// - `js`/`utf16` are the wire-marker/UTF-16 helpers `port` needs.
//
// # Domain notes
//
// `isImageProvider(provider)` is `provider in ADAPTERS` — the `in`
// operator coerces its left operand with `ToPropertyKey` AND sees
// `Object.prototype` members, so `"toString"`/`"constructor"`/`"__proto__"`
// answer `true`. The typed `&str` API covers the real domain (provider
// ids are strings); non-string JS inputs are a documented divergence.
//
// `sizeToAspectRatio(size)` returns `"1:1"` for any falsy/non-string
// input and for unrecognized sizes; only four sizes map elsewhere.
//
// `not-wired` (stay JS): `sleep`, `urlToBase64`, `nowSec`, `getImageAdapter`
// — timers, fetch IO, clock, and live adapter objects.
// The 20 provider adapter modules (`openai.js`, `gemini.js`, `*-web.js`,
// …) are default-exported objects doing network I/O — not function
// exports.

/// `isImageProvider(provider)` — `provider in ADAPTERS`.
///
/// `true` for every [`IMAGE_PROVIDER_IDS`] id AND for
/// [`OBJECT_PROTO_KEYS`] members (`"toString"`, `"constructor"`,
/// `"__proto__"`, …), matching JS `in`-operator prototype lookup.
pub fn is_image_provider(provider: &str) -> bool {
    IMAGE_PROVIDER_IDS.contains(&provider) || OBJECT_PROTO_KEYS.contains(&provider)
}

/// `sizeToAspectRatio(size)` — map a pixel size string to an aspect
/// ratio. `None` (JS falsy/absent) and unrecognized sizes → `"1:1"`.
///
/// Recognized: `"1024x1024"`→`"1:1"`, `"1024x1792"`→`"9:16"`,
/// `"1792x1024"`→`"16:9"`, `"1024x1536"`→`"2:3"`, `"1536x1024"`→`"3:2"`.
pub fn size_to_aspect_ratio(size: Option<&str>) -> &'static str {
    match size {
        Some("1024x1792") => "9:16",
        Some("1792x1024") => "16:9",
        Some("1024x1536") => "2:3",
        Some("1536x1024") => "3:2",
        // "1024x1024" and everything else → "1:1".
        _ => "1:1",
    }
}
