#![forbid(unsafe_code)]

//! Unwrap Cline's non-stream envelope — `unwrapClineEnvelope`.
//!
//! Real-Rust port of the one ported export of 9router
//! JS-semantics scaffold. Reference behavior: the JS wrapper at
//! `js/9router/open-sse/shared/clineEnvelope.js` (itself a thin delegate
//!
//! Semantics, mirroring the recorded JS original
//! (`unwrapClineEnvelope(body, provider)`):
//! - `if (!provider || !PROVIDERS[provider]?.quirks?.clineEnvelope)
//!   return body;` — a falsy `provider` short-circuits; otherwise the
//!   provider is coerced with JS `ToPropertyKey` and looked up in the
//!   opt-in snapshot (`quirks-data.json`, generated from
//!   `open-sse/providers/index.js` at port time — only `cline` and
//!   `clinepass` opt in). Registry drift after the snapshot is a
//!   documented limitation, same convention as `provider.js`'s
//!   `providers.json`.
//! - `const { success, data } = body || {};` — a falsy `body`
//!   destructures as `{}` (both fields absent).
//! - Unwrap happens only when `success === true` (strict boolean
//!   equality), `data` is truthy, `typeof data === "object"` and
//!   `!Array.isArray(data)` — i.e. `data` must be a plain JSON object.
//!   The error envelope (`{"success":false,...}`) and every other shape
//!   pass `body` through untouched.
//!
//! Boundary types: both arguments are `&serde_json::Value` because the
//! JS original accepts arbitrary parsed-JSON values and applies full
//! JS coercion (`ToPropertyKey` on `provider`, truthiness/`typeof` on
//! `body`/`data`). `provider` in particular must stay a `Value`: callers
//! may pass non-string ids and the `ToPropertyKey` result decides the
//! opt-in lookup (e.g. the array `["cline"]` stringifies to `"cline"`
//! and DOES opt in).
//!
//! [`unwrap_cline_envelope`]; `tests/unit.rs` covers the domain
//! semantics the corpus under-covers.
//!
//! Documented divergences from the JS original (`INTENTIONAL_CHANGE`
//! candidates — see docs/migration/real-crate-migration.md):
//! - **Wire-marker objects** (`{"$undefined":…}`, `{"$num":…}`, `{"$map":…}`,
//!   them as ordinary objects. Cases containing them are skipped and
//!   counted in `tests/recorded.rs`. Where a marker could change the
//!   outcome (e.g. `data` being a `{"$num":…}` marker — the scaffold's
//!   `js_typeof` reports `"number"` and declines to unwrap, the typed
//!   API sees a plain object and unwraps), the case is marker-gated.
//! - **`ToPropertyKey` on exotic objects.** `Map`/`Set`/`Uint8Array`/
//!   `Buffer`/`Date` receivers stringify to `"[object Map]"` etc. in JS;
//!   the typed API sees only plain JSON objects and yields
//!   `"[object Object]"`. All of these miss the opt-in set, so the
//!   divergence is unobservable.
//! - **Array-element stringification.** JS `Array#toString` maps
//!   `null`/`undefined` elements to `""`; the scaffold's `js_prop_key`
//!   produced `"null"`. Both miss the opt-in set unless the join lands
//!   exactly on `"cline"`/`"clinepass"`, which requires identical
//!   string elements either way — the typed API implements the JS rule.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/open-sse/shared/clineEnvelope.js` keep working during
//! the JS→Rust transition. They contain the JS-semantics engine
//! (`js_typeof`/`js_truthy`/marker objects) and are slated for deletion —
//! see the feature comment in `Cargo.toml`.

use std::sync::OnceLock;

use serde_json::Value;

/// Provider opt-in snapshot (`PROVIDERS[id].quirks.clineEnvelope`),
/// embedded at port time — see `quirks-data.json`.
fn cline_envelope_opt_in(provider_key: &str) -> bool {
    static MAP: OnceLock<Value> = OnceLock::new();
    let map = MAP.get_or_init(|| {
        serde_json::from_str(include_str!("../quirks-data.json")).unwrap_or(Value::Null)
    });
    map.get(provider_key).is_some_and(json_truthy)
}

/// JS truthiness over plain JSON: `null`, `false`, `0`, `-0`, `NaN` and
/// `""` are falsy; everything else (including empty arrays and objects)
/// is truthy. `undefined` cannot appear in `serde_json::Value`.
fn json_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `obj.key` read that never throws: only plain objects have properties;
/// arrays, primitives and `null` yield "no value" (JS `undefined`).
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object()?.get(key)
}

/// JS `ToString` for the JSON domain — used for `Array#toString`
/// elements. `null` maps to `""` (JS array join rule), objects to
/// `"[object Object]"`.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n
            .as_f64()
            .map(js_values::js::number_to_string)
            .unwrap_or_default(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(js_to_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// JS `ToPropertyKey` for the `PROVIDERS[provider]` lookup: primitives
/// stringify (`Number::toString` is V8-exact via `js-bridge`), arrays
/// comma-join their `ToString` elements, other objects become
/// `"[object Object]"`.
fn js_prop_key(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n
            .as_f64()
            .map(js_values::js::number_to_string)
            .unwrap_or_default(),
        Value::String(s) => s.clone(),
        Value::Array(_) => js_to_string(v),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// Unwrap Cline's non-stream envelope:
/// `{"success":true,"data":{...choices...}}` → the inner `data` object.
///
/// Port of `unwrapClineEnvelope` (`open-sse/shared/clineEnvelope.js`).
/// Scoped to providers opting in via `quirks.clineEnvelope`; every other
/// body passes through untouched. Infallible: the JS original has no
/// throwing path reachable from plain JSON.
pub fn unwrap_cline_envelope(body: &Value, provider: &Value) -> Value {
    // `if (!provider || !PROVIDERS[provider]?.quirks?.clineEnvelope) return body;`
    if !json_truthy(provider) || !cline_envelope_opt_in(&js_prop_key(provider)) {
        return body.clone();
    }
    // `const { success, data } = body || {};` — falsy body destructures `{}`.
    let (success, data) = if json_truthy(body) {
        (safe_prop(body, "success"), safe_prop(body, "data"))
    } else {
        (None, None)
    };
    // `if (success !== true || !data || typeof data !== "object" ||
    //     Array.isArray(data)) return body;`
    match data {
        Some(d)
            if matches!(success, Some(Value::Bool(true)))
                && json_truthy(d)
                && d.is_object()
                && !d.is_array() =>
        {
            d.clone()
        }
        _ => body.clone(),
    }
}
