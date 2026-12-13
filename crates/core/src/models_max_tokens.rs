#![forbid(unsafe_code)]

//! Adjusted `max_tokens` computation.
//!
//! Real-Rust port of 9router `open-sse/translator/formats/maxTokens.js`
//! Reference behavior: `js/9router/open-sse/translator/formats/.maxTokens.orig.js`
//! (the preserved original / parity oracle).
//!
//! Semantics, in order:
//! 1. `body.max_tokens` absent or JS-falsy (`0`, `-0`, `NaN`, `null`,
//!    `undefined`) → [`DEFAULT_MAX_TOKENS`] (64 000).
//! 2. If the request carries a non-empty `tools` array and the result is
//!    below [`DEFAULT_MIN_TOKENS`] (32 000) → raised to 32 000. (Tool-call
//!    argument streaming needs the headroom.)
//! 3. If `body.thinking.budget_tokens` is truthy and the result is
//!    `<= budget_tokens` → `budget_tokens + 1024` (Claude API requires
//!    `max_tokens` strictly greater than the thinking budget).
//! 4. The result is clamped to `ceiling`; the JS default parameter applies
//!    only for `undefined`, so `None` maps to [`DEFAULT_MAX_TOKENS`].
//!
//! and asserts every case representable in the typed domain matches.
//!
//! Documented divergences from the JS original (`INTENTIONAL_CHANGE`
//! candidates — see docs/migration/real-crate-migration.md):
//! - **Numeric-only API.** JS echoes back non-numeric truthy values
//!   (`"max_tokens": " "` → returns `" "`, `true` → `true`, `{}` → `{}`).
//!   [`MaxTokensInput::from_body`] treats non-numeric fields as absent.
//!   Real callers (OpenAI-compatible request bodies, the Rust translator)
//!   always send numbers, so this is unreachable in practice.
//! - **`f64` return.** JS can return `Infinity` (e.g. `budget_tokens` near
//!   `f64::MAX`); consumers that need an integer token count should clamp.
//! - **`null`/non-object bodies.** JS throws `TypeError` reading
//!   `max_tokens` of `null`/`undefined`; the typed API has no body argument
//!   to be null — extraction yields the all-default input instead.
//!
//! ## Transition artifacts
//!
//! during the JS→Rust transition. They contain the JS-semantics engine
//! (`js_typeof`/`js_truthy`/marker objects) and are slated for deletion —
//! see the feature comment in `Cargo.toml`.

// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::Value;

/// JS default for `body.max_tokens` / the `ceiling` default parameter.
pub const DEFAULT_MAX_TOKENS: f64 = 64_000.0;

/// Floor applied when the request carries tools.
pub const DEFAULT_MIN_TOKENS: f64 = 32_000.0;

/// Buffer added on top of `thinking.budget_tokens` so `max_tokens` is
/// strictly greater (Claude API rejects equality).
pub const BUDGET_TOKENS_BUFFER: f64 = 1_024.0;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MaxTokensInput {
    /// `body.max_tokens` as a number. JS-falsy values (`0`, `-0`, `NaN`)
    /// may be stored; [`adjust_max_tokens`] applies the `||` default.
    pub max_tokens: Option<f64>,
    /// `body.tools` is an array with `length > 0`.
    pub has_tools: bool,
    /// `body.thinking.budget_tokens` as a number.
    pub thinking_budget_tokens: Option<f64>,
}

impl MaxTokensInput {
    /// Extract the `adjustMaxTokens` inputs from a request body.
    ///
    /// - `max_tokens` / `budget_tokens`: `as_f64` only — non-numeric JSON
    ///   (strings, bools, objects, arrays) yields `None`, matching the
    ///   documented numeric-only divergence above.
    /// - `tools`: `true` only for a non-empty JSON array (mirrors
    ///   `body.tools && Array.isArray(body.tools) && body.tools.length > 0`).
    /// - `thinking`: `?.` semantics — a non-object `thinking` value yields
    ///   `None` for the budget.
    pub fn from_body(body: &Value) -> Self {
        let max_tokens = body.get("max_tokens").and_then(Value::as_f64);
        let has_tools = body
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|tools| !tools.is_empty());
        let thinking_budget_tokens = body
            .get("thinking")
            .and_then(|thinking| thinking.get("budget_tokens"))
            .and_then(Value::as_f64);
        Self {
            max_tokens,
            has_tools,
            thinking_budget_tokens,
        }
    }
}

/// JS truthiness for numbers: everything except `0`, `-0` and `NaN`.
fn js_number_truthy(n: f64) -> bool {
    n != 0.0 && !n.is_nan()
}

/// Adjust `max_tokens` based on request context.
///
/// Port of `adjustMaxTokens` (`open-sse/translator/formats/maxTokens.js`).
/// `ceiling` is the upper bound; pass `None` for the JS default parameter
/// (`undefined` → [`DEFAULT_MAX_TOKENS`]).
pub fn adjust_max_tokens(input: &MaxTokensInput, ceiling: Option<f64>) -> f64 {
    // `body.max_tokens || DEFAULT_MAX_TOKENS`
    let mut max_tokens = input
        .max_tokens
        .filter(|v| js_number_truthy(*v))
        .unwrap_or(DEFAULT_MAX_TOKENS);

    // Auto-increase for tool calling to prevent truncated arguments.
    if input.has_tools && max_tokens < DEFAULT_MIN_TOKENS {
        max_tokens = DEFAULT_MIN_TOKENS;
    }

    // Ensure max_tokens > thinking.budget_tokens (Claude API requirement).
    if let Some(budget) = input
        .thinking_budget_tokens
        .filter(|v| js_number_truthy(*v))
        && max_tokens <= budget
    {
        max_tokens = budget + BUDGET_TOKENS_BUFFER;
    }

    // Never exceed the ceiling.
    let ceiling = ceiling.unwrap_or(DEFAULT_MAX_TOKENS);
    if max_tokens > ceiling {
        max_tokens = ceiling;
    }

    max_tokens
}
