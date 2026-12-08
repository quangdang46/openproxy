//! Model-name context markers — `strip_model_context_marker`.
//!
//! Real-Rust port of 9router `open-sse/utils/modelMarkers.js`
//! (`stripModelContextMarker`), migrated off the rust-anything
//! JS-semantics scaffold. Reference behavior: the JS wrapper at
//! `js/9router/open-sse/utils/modelMarkers.js`.
//!
//! Semantics (Claude Code appends `[1m]` to a model name when the 1M-context
//! beta is toggled on; the marker is a client-side annotation, not part of
//! any model id):
//! 1. Trim the input, then test it against `(?i)\[1m\]$`.
//! 2. No match → the model is returned **unchanged** (the original,
//!    *untrimmed* string) with `context_marker: None`.
//! 3. Match → the model is the trimmed string minus the 4-character
//!    `[1m]`-style suffix, and `context_marker` is
//!    [`ContextMarker::Context1m`] (JS always lowercases the captured text,
//!    so `[1M]` also reports `"1m"`).
//!
//! Recorded-case verification: `tests/recorded.rs` replays the
//! rust-anything `cases.jsonl` corpus (12 cases) through
//! [`strip_model_context_marker`].
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **String-only API.** JS passes non-string arguments through as
//!   `{model: <arg>, contextMarker: null}`; the typed API takes `&str`, so
//!   those inputs are unrepresentable. Model names are always strings at
//!   every real call site.
//! - **`contextMarker` type.** JS returns the string `"1m"` or `null`;
//!   the typed API returns [`ContextMarker`]/`None` (`as_str()` → `"1m"`).
//! - **Trim.** Rust `str::trim` follows Unicode `White_Space`; JS `trim()`
//!   additionally removes `\uFEFF`. A model name ending in `\uFEFF[1m]` is
//!   the only divergent shape — not reachable in practice.
//!
//! ## Transition artifacts
//!
//! `src/{js,utf16,wire,port}.rs` + `src/napi.rs` are the rust-anything
//! port-format scaffold, compiled only under the non-default `napi-compat`
//! feature so `index.cjs` / `js/9router/open-sse/utils/modelMarkers.js`
//! keep working during the JS→Rust transition. They contain the
//! JS-semantics engine (`js_typeof`/`js_truthy`/marker objects) and are
//! slated for deletion — see the feature comment in `Cargo.toml`.

// The real API above is `unsafe`-free. The `napi-compat` transition module
// (src/napi.rs) retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use std::sync::LazyLock;

/// Matches the trailing context marker, case-insensitive — same pattern as
/// the JS original (`/\[1m\]$/i`).
static RE_CONTEXT_MARKER: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)\[1m\]$").unwrap());

/// The context-size marker Claude Code appends to model names.
///
/// Currently only the 1M-context marker exists upstream; the JS original
/// reports it as the string `"1m"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMarker {
    /// `[1m]` / `[1M]` suffix — the `context-1m-2025-08-07` beta.
    Context1m,
}

impl ContextMarker {
    /// The marker text as reported by the JS original (`"1m"`).
    pub fn as_str(self) -> &'static str {
        match self {
            ContextMarker::Context1m => "1m",
        }
    }
}

/// Result of [`strip_model_context_marker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrippedModel {
    /// The model name with any context marker removed. When no marker is
    /// present this is the input string **verbatim** (not trimmed) — the
    /// JS original only trims for the marker test.
    pub model: String,
    /// The stripped marker, or `None` when the name carries none.
    pub context_marker: Option<ContextMarker>,
}

/// Strip a trailing Claude Code context marker (`[1m]`) from a model name.
///
/// Port of `stripModelContextMarker` (`open-sse/utils/modelMarkers.js`).
/// The JS original accepts any value and echoes non-strings back inside
/// `{model, contextMarker}`; this API is string-only (see crate docs).
pub fn strip_model_context_marker(model_str: &str) -> StrippedModel {
    let trimmed = model_str.trim();
    match RE_CONTEXT_MARKER.find(trimmed) {
        // `match[0]` is exactly the 4-character `[1m]`-style suffix; the JS
        // original removes it by UTF-16 length — identical for this ASCII
        // suffix — and lowercases the captured text (`"1m"` always).
        Some(m) => StrippedModel {
            model: trimmed[..m.start()].to_string(),
            context_marker: Some(ContextMarker::Context1m),
        },
        None => StrippedModel {
            model: model_str.to_string(),
            context_marker: None,
        },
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
pub(crate) mod wire;
