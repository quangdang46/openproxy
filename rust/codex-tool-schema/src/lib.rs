//! Codex tool JSON-Schema compatibility — `hasUnicodePropertyEscape`,
//! `stripCodexUnsupportedPatterns`.
//!
//! Real-Rust port of 9router `open-sse/utils/codexToolSchema.js`, migrated
//! off the rust-anything JS-semantics scaffold. Reference behavior: the
//! JS wrapper at `js/9router/open-sse/utils/codexToolSchema.js` (which
//! already delegates to this crate's `napi-compat` bridge).
//!
//! Codex's `responses` endpoint validates every function tool's
//! `parameters` with a regex engine that rejects Unicode property escapes
//! (`\p{...}`). A `pattern` containing one makes the request deterministically
//! malformed (400), so the strip runs only on the Codex dispatch path and
//! only on `pattern` strings that actually contain a property escape —
//! everything else passes through byte-identical.
//!
//! The API boundary is plain `serde_json::Value`.
//!
//! Recorded-case verification: `tests/recorded.rs` replays the
//! rust-anything `cases.jsonl` corpus (116 cases) through the typed API.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Return-by-value, not mutation.** The JS signature is
//!   `stripCodexUnsupportedPatterns(schema, stats = {removed: 0})` and the
//!   wrapper performs `stats.removed = Number(stats.removed) + removed`
//!   itself (object identity cannot cross any bridge). The typed API
//!   returns [`StrippedSchema`] `{ schema, removed }`; applying the count
//!   to a stats object — including its strict-mode `TypeError`s for
//!   null/primitive stats — stays caller-side (the JS wrapper owns it).
//!   The recorded corpus contains no stats-error cases.
//! - **Wire-marker objects unrepresentable.** `$utf16`-marked strings
//!   would regex-test as strings in the scaffold; the typed API sees them
//!   as objects → `false`/passthrough (the corpus has none). `$undefined`
//!   stats args map to "no stats".
//! - **Non-string `pattern` values** (numbers, objects, arrays) → `false`
//!   in both APIs; only `Value::String` is tested.
//! - **JS regex vs Rust `regex` crate.** The pattern
//!   `/(^|[^\\])(\\\\)*\\[pP]\{/` is ASCII-only and leftmost-match
//!   equivalent under both engines for all inputs.
//!
//! ## Transition artifacts
//!
//! `src/{js,utf16,wire,port}.rs` + `src/napi.rs` are the rust-anything
//! port-format scaffold, compiled only under the non-default
//! `napi-compat` feature so `index.cjs` /
//! `js/9router/open-sse/utils/codexToolSchema.js` keep working during the
//! JS→Rust transition. They are slated for deletion — see the feature
//! comment in `Cargo.toml`.

// The real API above is `unsafe`-free and uses no JS-semantics helpers.
// The `napi-compat` transition module (src/napi.rs) retains the
// scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

/// JS regex `/(^|[^\\])(\\\\)*\\[pP]\{/` — a `\p{`/`\P{` property escape
/// not preceded by an odd-length backslash run (i.e. an actual escape,
/// not escaped-backslash text).
static UNICODE_PROPERTY_ESCAPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|[^\\])(\\\\)*\\[pP]\{").expect("valid regex"));

/// `hasUnicodePropertyEscape(pattern)` → `bool`.
///
/// Port of `hasUnicodePropertyEscape`
/// (`open-sse/utils/codexToolSchema.js`): tests whether a `pattern`
/// string contains a Unicode property escape Codex's validator rejects.
/// Non-string inputs → `false` (the JS original's `as_str` equivalent).
pub fn has_unicode_property_escape(pattern: &Value) -> bool {
    match pattern {
        Value::String(s) => UNICODE_PROPERTY_ESCAPE.is_match(s),
        _ => false,
    }
}

/// Result of [`strip_codex_unsupported_patterns`]: the stripped schema
/// plus how many `pattern` constraints were removed.
#[derive(Debug, Clone, PartialEq)]
pub struct StrippedSchema {
    /// The schema with offending `pattern` keys dropped. Equal-by-value
    /// to the input when nothing changed (the JS original returned the
    /// same reference; callers assign unconditionally).
    pub schema: Value,
    /// Number of `pattern` constraints removed — the caller applies this
    /// to its own stats object (see crate docs).
    pub removed: u64,
}

/// `stripCodexUnsupportedPatterns(schema)` → [`StrippedSchema`].
///
/// Port of the schema walk in `stripCodexUnsupportedPatterns`
/// (`open-sse/utils/codexToolSchema.js`): recursively drops `pattern`
/// keys whose string value contains a Unicode property escape. A
/// `properties` object recurses per-property so a property literally
/// named `"pattern"`/`"properties"` is treated as data, not a keyword.
pub fn strip_codex_unsupported_patterns(schema: &Value) -> StrippedSchema {
    let mut removed = 0u64;
    let (schema, _) = strip_node(schema, &mut removed);
    StrippedSchema { schema, removed }
}

/// Recursive copy-on-write walk: returns `(value, changed)`.
fn strip_node(node: &Value, removed: &mut u64) -> (Value, bool) {
    match node {
        Value::Array(items) => {
            let mut changed = false;
            let mut next = Vec::with_capacity(items.len());
            for item in items {
                let (cleaned, c) = strip_node(item, removed);
                if c {
                    changed = true;
                }
                next.push(cleaned);
            }
            (
                if changed {
                    Value::Array(next)
                } else {
                    node.clone()
                },
                changed,
            )
        }
        Value::Object(map) => {
            if map.is_empty() {
                return (node.clone(), false);
            }
            let mut changed = false;
            let mut next = serde_json::Map::new();
            for (key, value) in map {
                if key == "pattern" && has_unicode_property_escape(value) {
                    *removed += 1;
                    changed = true;
                    continue;
                }
                // `key === "properties" && value && typeof value === "object" && !Array.isArray(value)`
                // — recurse per-property so property names are never
                // mistaken for schema keywords.
                if key == "properties"
                    && let Value::Object(props) = value
                {
                    let mut props_changed = false;
                    let mut next_props = serde_json::Map::new();
                    for (prop_name, prop_schema) in props {
                        let (cleaned, c) = strip_node(prop_schema, removed);
                        if c {
                            props_changed = true;
                        }
                        next_props.insert(prop_name.clone(), cleaned);
                    }
                    if props_changed {
                        changed = true;
                        next.insert(key.clone(), Value::Object(next_props));
                    } else {
                        next.insert(key.clone(), value.clone());
                    }
                    continue;
                }
                let (cleaned, c) = strip_node(value, removed);
                if c {
                    changed = true;
                }
                next.insert(key.clone(), cleaned);
            }
            (
                if changed {
                    Value::Object(next)
                } else {
                    node.clone()
                },
                changed,
            )
        }
        _ => (node.clone(), false),
    }
}

// ---- transition-only NAPI bridge (feature `napi-compat`) --------------------

#[cfg(feature = "napi-compat")]
pub mod js;
#[cfg(feature = "napi-compat")]
mod napi;
#[cfg(feature = "napi-compat")]
pub mod port;
#[cfg(feature = "napi-compat")]
pub mod utf16;
#[cfg(feature = "napi-compat")]
pub mod wire;
