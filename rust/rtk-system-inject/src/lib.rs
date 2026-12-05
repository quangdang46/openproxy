//! System-prompt injection — `injectSystemPrompt`.
//!
//! Real-Rust port of `open-sse/rtk/systemInject.js`, migrated off the
//! rust-anything JS-semantics scaffold. The JS function mutates `body`
//! in place inside per-site fail-open try/catch blocks and returns
//! `undefined`. The typed API mirrors that: it mutates `body` in place
//! and returns the ordered [`InjectEdit`] list that was applied (the
//! JS adapter replays the same list through N-API during the
//! transition).
//!
//! Dispatch (first match wins):
//! 1. `isKiroBody(body)` or `format == "kiro"` → kiro
//! 2. `format == "claude"` → claude
//! 3. `format ∈ {gemini, gemini-cli, vertex, antigravity}` → gemini
//! 4. `body.instructions` is a string → instructions
//! 5. `body.messages` is an array → chat
//! 6. `body.input` is an array → responses
//! otherwise → no-op.
//!
//! Guards: falsy `body`/`prompt`, or non-object `body` → no-op.
//!
//! Recorded-case verification: `tests/recorded.rs` replays the
//! rust-anything `cases.jsonl` corpus (212 fuzz cases — every one a
//! no-op returning `undefined`); `tests/unit.rs` covers each
//! dispatch branch.
//!
//! Documented divergences from the JS original
//! (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **`format` is `Option<&str>`.** JS coerces any value via
//!   `String(format)`/`js_str`; only the six literal names can match,
//!   and no non-string coercion produces one of them, so non-string
//!   formats are behavior-identical to `None`.
//! - **`prompt` is `&Value`** (inserted verbatim, as JS does); `body`
//!   is `&mut Value`. JS `undefined`/wire-marker values are
//!   unrepresentable — plain-JSON semantics only.
//! - **Mutation cannot fail.** The JS original wraps each write in
//!   try/catch for frozen/proxy receivers; `serde_json::Value` has no
//!   such failure mode, so every computed edit applies.
//! - **Return value.** JS returns `undefined`; the typed API returns
//!   the applied edits (extra information, not a behavioral change).
//!
//! ## Transition artifacts
//!
//! `src/port.rs` graduated to the implementation (it is pure
//! `serde_json` + `js-bridge`, no N-API). `src/{js,utf16}.rs` are
//! thin `js-bridge` re-export shims kept for the port's call sites.
//! `src/wire.rs` + `src/napi.rs` are the rust-anything N-API
//! transition glue, compiled only under the non-default `napi-compat`
//! feature so `index.cjs` /
//! `js/9router/open-sse/rtk/systemInject.js` keep working during the
//! JS→Rust transition. They are slated for deletion — see the feature
//! comment in `Cargo.toml`.

// The real API above is `unsafe`-free. The `napi-compat` transition
// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is
// deleted.

use serde_json::Value;

pub mod js;
pub mod port;
pub mod utf16;
#[cfg(feature = "napi-compat")]
pub mod wire;
#[cfg(feature = "napi-compat")]
mod napi;

// ---- JS-semantics helpers (mirror port.rs; kept private) ---------------

fn is_undef(v: &Value) -> bool {
    crate::js::is_undefined(v)
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => {
            if let Some(f) = crate::js::as_number(v) {
                return f != 0.0 && !f.is_nan();
            }
            if let Some(u) = crate::js::string_units(v) {
                return !u.is_empty();
            }
            !is_undef(v)
        }
    }
}

// ---- typed edit model ----------------------------------------------------

/// One path segment: an object key or an array index.
#[derive(Debug, Clone, PartialEq)]
pub enum PathSeg {
    /// Object property name.
    Key(String),
    /// Array index.
    Index(u64),
}

/// A mutation applied to `body` — mirrors the JS adapter's edit list.
#[derive(Debug, Clone, PartialEq)]
pub enum InjectEdit {
    /// Assign `value` at `path` (last segment must be a [`PathSeg::Key`]
    /// on an object).
    Set {
        /// Property/index path from `body`.
        path: Vec<PathSeg>,
        /// Value assigned.
        value: Value,
    },
    /// Splice `value` into the array at `path`, clamped to `len`.
    Insert {
        /// Path to the target array.
        path: Vec<PathSeg>,
        /// Insertion index (clamped to array length).
        index: usize,
        /// Inserted value.
        value: Value,
    },
}

// ---- typed API -----------------------------------------------------------

/// Apply `injectSystemPrompt` to `body` in place.
///
/// `format` selects the wire format (`"kiro"`, `"claude"`,
/// `"gemini"`/`"gemini-cli"`/`"vertex"`/`"antigravity"`); `None` (or
/// any non-matching value) falls through to body-shape detection.
/// `prompt` is the instruction text/value inserted verbatim.
///
/// Returns the ordered edits applied. Empty when the guards reject the
/// call or no injector matched.
pub fn inject_system_prompt(
    body: &mut Value,
    format: Option<&str>,
    prompt: &Value,
) -> Vec<InjectEdit> {
    // `if (!body || !prompt) return; if (typeof body !== "object") return;`
    if !js_truthy(body) || !js_truthy(prompt) {
        return Vec::new();
    }
    if !matches!(body, Value::Object(_) | Value::Array(_)) {
        return Vec::new();
    }

    // The port computes the edit list on a working clone; replay the
    // recorded edits onto the caller's `body` (same as the JS adapter).
    let fmt = format.map(Value::from).unwrap_or(Value::Null);
    let out = match port::inject_system_prompt_edits(body.clone(), fmt, prompt.clone()) {
        Ok(v) => v,
        Err(_) => return Vec::new(), // port reports JS TypeError strings; fail-open
    };
    let Some(edits_v) = out.get("edits").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut edits = Vec::with_capacity(edits_v.len());
    for e in edits_v {
        let Some(edit) = edit_from_json(e) else {
            continue;
        };
        apply_edit(body, &edit);
        edits.push(edit);
    }
    edits
}

fn edit_from_json(e: &Value) -> Option<InjectEdit> {
    let path_v = e.get("path")?.as_array()?;
    let mut path = Vec::with_capacity(path_v.len());
    for p in path_v {
        path.push(match p {
            Value::String(s) => PathSeg::Key(s.clone()),
            Value::Number(n) => PathSeg::Index(n.as_u64()?),
            _ => return None,
        });
    }
    let value = e.get("value")?.clone();
    match e.get("op").and_then(Value::as_str) {
        Some("set") => Some(InjectEdit::Set { path, value }),
        Some("insert") => Some(InjectEdit::Insert {
            path,
            index: e.get("index")?.as_u64()? as usize,
            value,
        }),
        _ => None,
    }
}

fn seg_mut<'a>(v: &'a mut Value, seg: &PathSeg) -> Option<&'a mut Value> {
    match (v, seg) {
        (Value::Object(m), PathSeg::Key(k)) => m.get_mut(k.as_str()),
        (Value::Array(a), PathSeg::Index(i)) => a.get_mut(*i as usize),
        _ => None,
    }
}

fn apply_edit(body: &mut Value, edit: &InjectEdit) {
    match edit {
        InjectEdit::Set { path, value } => {
            let Some((last, init)) = path.split_last() else {
                return;
            };
            let mut cur = body;
            for seg in init {
                match seg_mut(cur, seg) {
                    Some(next) => cur = next,
                    None => return,
                }
            }
            if let (PathSeg::Key(k), Value::Object(m)) = (last, cur) {
                // serde_json Map (preserve_order) keeps an existing
                // key's position on insert — same as the port's js_set.
                m.insert(k.clone(), value.clone());
            }
        }
        InjectEdit::Insert { path, index, value } => {
            let mut cur = body;
            for seg in path {
                match seg_mut(cur, seg) {
                    Some(next) => cur = next,
                    None => return,
                }
            }
            if let Value::Array(a) = cur {
                a.insert((*index).min(a.len()), value.clone());
            }
        }
    }
}

