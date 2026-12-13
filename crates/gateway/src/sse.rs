//! SSE frame builders — `sseChunk` / `chatChunkSse`.
//!
//! Real-Rust port of 9router `open-sse/utils/sse.js`, migrated off the
//! wrapper at `js/9router/open-sse/utils/sse.js` (which delegates here).
//!
//! - [`sse_chunk`] is `` `data: ${JSON.stringify(data)}\n\n` `` — an SSE
//!   frame around an arbitrary JSON value.
//! - [`chat_chunk_sse`] builds the OpenAI `chat.completion.chunk` object
//!   (`{id, object, created, model, choices:[{index:0, delta,
//!   finish_reason}]}`) and frames it the same way.
//!
//! ## Why `Value` passthrough instead of `openai-types`
//!
//! The shared `openai-types` crate (§2.3 of
//! `docs/migration/real-crate-migration.md`) defines typed
//! `Chunk`/`Delta`/`Choice` shapes, but mapping this module onto them
//! would NOT be faithful:
//!
//! - `sseChunk` accepts *any* JSON value (objects, arrays, scalars,
//!   `undefined` → the literal text `undefined`) — its domain genuinely
//!   is "arbitrary JSON", the `cursor-resp` precedent.
//! - `chatChunkSse` destructures `{id, created, model, delta,
//!   finishReason}` where every member is arbitrary JSON, then
//!   re-serializes preserving **JS insertion order** and **omitting
//!   `undefined`-valued members**. A typed `Delta`/`Chunk` would reorder
//!   delta members (serde emits struct fields in declaration order,
//!   flatten extras last) and could not express absent-vs-`null`
//!   (`"id":null` is emitted; an absent `id` is not). Recorded parity
//!   requires the `Value` round-trip, so the typed surface is the
//!   [`ChatChunkInput`] envelope over `serde_json::Value` leaves.
//!
//! `js-bridge`'s `number_to_string` keeps number formatting V8-exact
//! (`1e+21`, `-0`→`0`, shortest round-trip digits) — a pure-Rust,
//! non-optional dependency.
//!
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Wire-marker objects** (`{"$undefined":…}`, `{"$num":…}`, `{"$bigint":…}`,
//!   `{"$utf16":…}`, `{"$date":…}`, `{"$map":…}`, `{"$set":…}`,
//!   artifact. Inside the real API they are ordinary single-key objects
//!   and serialize literally; JS semantics they encode (undefined
//!   omission, non-finite numbers → `null`, BigInt → TypeError, Date →
//!   ISO, Map/Set → `{}`, Buffer → `{"type":"Buffer",…}`, byte-array →
//!   indexed object, lone-surrogate strings) are unrepresentable.
//!   Recorded cases containing markers are skipped and counted.
//! - **not-wired throws.** `JSON.stringify` throws `TypeError` on BigInt;
//!   unreachable over plain `Value` (documented above).
//! - **`undefined` argument.** JS `sseChunk()` / a missing
//!   `chatChunkSse` argument yields `data: undefined\n\n` /
//!   a destructure `TypeError`; the typed API models these as
//!   `Option::None` / [`ChatChunkInput::from_value`] `Err`.
//! - **`chatChunkSse` non-object arguments.** JS destructures primitives
//!   to an all-`undefined` input (arrays included); [`ChatChunkInput::
//!   from_value`] reproduces that via [`ChatChunkInput::default`]. Only
//!   `null`/`undefined` throw — see [`ChatChunkInput::from_value`].
//!
//! ## Transition artifacts
//!
//! working during the JS→Rust transition. The scaffold is slated for
//! deletion — see the feature comment in `Cargo.toml`.

// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::{Map, Value, json};

/// The `chatChunkSse` argument — the destructured
/// `{id, created, model, delta, finishReason}` shape from
/// `open-sse/utils/sse.js`.
///
/// Each member is `Option<serde_json::Value>`:
/// - `None` models JS `undefined` (absent property or omitted argument
///   member): the key is **omitted** from the output for
///   `id`/`created`/`model`/`delta`, and `finish_reason` falls back to
///   `null` (the JS `finishReason = null` default applies only to
///   `undefined`).
/// - `Some(v)` — including `Value::Null` — is emitted verbatim, matching
///   JS where `null` is a defined value (`"id":null` appears in output).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChatChunkInput {
    pub id: Option<Value>,
    pub created: Option<Value>,
    pub model: Option<Value>,
    pub delta: Option<Value>,
    /// JS `finishReason` (camelCase on input, `finish_reason` on output).
    pub finish_reason: Option<Value>,
}

impl ChatChunkInput {
    /// Extract the destructured input from a JS argument.
    ///
    /// - `None` (missing/`undefined` argument) → `Err` with the V8
    ///   destructure message for `undefined`.
    /// - `Some(Value::Null)` → `Err` with the V8 destructure message for
    ///   `null`.
    /// - `Some(object)` → the five named members (absent → `None`).
    /// - `Some` primitive/array → [`ChatChunkInput::default`] — JS
    ///   destructures non-nullish primitives to all-`undefined`.
    ///
    /// Error strings are the bare V8 `TypeError` messages (no
    /// `"TypeError: "` prefix), matching the recorded corpus.
    pub fn from_value(arg: Option<&Value>) -> Result<Self, String> {
        let Some(v) = arg else {
            return Err(
                "Cannot destructure property 'id' of 'undefined' as it is undefined.".into(),
            );
        };
        match v {
            Value::Null => {
                Err("Cannot destructure property 'id' of 'object null' as it is null.".into())
            }
            Value::Object(o) => {
                let prop = |k: &str| o.get(k).cloned();
                Ok(Self {
                    id: prop("id"),
                    created: prop("created"),
                    model: prop("model"),
                    delta: prop("delta"),
                    finish_reason: prop("finishReason"),
                })
            }
            _ => Ok(Self::default()),
        }
    }
}

/// JS `JSON.stringify(v)` over plain JSON — `undefined` object members
/// cannot exist in `Value`, so every member is emitted; numbers use the
/// V8-exact [`js_values::js::number_to_string`]. Infallible: the only JS
/// throw (BigInt) is unrepresentable — see crate docs.
fn stringify(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::String(s) => {
            out.push_str(&serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()));
        }
        Value::Number(n) => {
            out.push_str(&js_values::js::number_to_string(
                n.as_f64().unwrap_or(f64::NAN),
            ));
        }
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                stringify(item, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, val)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_else(|_| "\"\"".into()));
                out.push(':');
                stringify(val, out);
            }
            out.push('}');
        }
    }
}

fn frame(json_text: &str) -> String {
    // `data: ${...}\n\n`
    let mut out = String::with_capacity(json_text.len() + 7);
    out.push_str("data: ");
    out.push_str(json_text);
    out.push_str("\n\n");
    out
}

/// Port of `sseChunk` (`sse.js:1`): `` `data: ${JSON.stringify(data)}\n\n` ``.
///
/// `None` models a missing/`undefined` argument — JS `JSON.stringify(
/// undefined)` yields `undefined`, which the template prints as the
/// literal text `undefined` → `"data: undefined\n\n"`.
pub fn sse_chunk(data: Option<&Value>) -> String {
    match data {
        None => "data: undefined\n\n".to_string(),
        Some(v) => {
            let mut s = String::new();
            stringify(v, &mut s);
            frame(&s)
        }
    }
}

/// Port of `chatChunkSse` (`sse.js:6`).
///
/// Builds `{id, object:"chat.completion.chunk", created, model,
/// choices:[{index:0, delta, finish_reason}]}` with the JS literal key
/// order, omitting `undefined` members (`None`), defaulting
/// `finish_reason` to `null`, then SSE-frames it. See
/// [`ChatChunkInput`] for the `None`/`Some` semantics.
pub fn chat_chunk_sse(input: &ChatChunkInput) -> String {
    // JS literal order: { id, object, created, model, choices } —
    // undefined-valued members are omitted by JSON.stringify.
    let mut root = Map::new();
    if let Some(v) = &input.id {
        root.insert("id".into(), v.clone());
    }
    root.insert("object".into(), json!("chat.completion.chunk"));
    if let Some(v) = &input.created {
        root.insert("created".into(), v.clone());
    }
    if let Some(v) = &input.model {
        root.insert("model".into(), v.clone());
    }

    // JS literal order: { index: 0, delta, finish_reason }.
    let mut choice = Map::new();
    choice.insert("index".into(), json!(0));
    if let Some(v) = &input.delta {
        choice.insert("delta".into(), v.clone());
    }
    // `finishReason = null` default applies only to `undefined` → `None`.
    choice.insert(
        "finish_reason".into(),
        input.finish_reason.clone().unwrap_or(Value::Null),
    );
    root.insert("choices".into(), json!([Value::Object(choice)]));

    let mut s = String::new();
    stringify(&Value::Object(root), &mut s);
    frame(&s)
}
