//! SSE request-log helpers — `fmtThink` and `maskKey`.
//!
//! Real-Rust port of the two ported exports of 9router
//! JS-semantics scaffold. Reference behavior: the JS wrapper at
//! `js/9router/src/sse/utils/logger.js` (original bodies recovered from
//!
//! [`fmt_think`] formats the unified thinking intent produced by
//! `extractThinking` (`{ mode, budget?, level? }`) for the request log
//! line: `"none"`→`"off"`, `"auto"`→`"auto"`, `"budget"`→`"{n}k"` when
//! the budget is ≥ 1000 else the raw budget, `"level"`→the level label
//! verbatim, anything else → `None` (JS `null`).
//!
//! [`mask_key`] masks an API key for logs: falsy/short (< 8 UTF-16 code
//! units) → `"***"`, else `"<first4>...<last4>"` sliced on UTF-16 code
//! units exactly like JS `String#slice`.
//!
//! The other `logger.js` exports (`nextTag`, `tagForSession`, `line`,
//! `debug`, `info`, `warn`, `error`, `request`, `response`, `stream`)
//! stay not-wired — they do console I/O, `Date`, env and module state.
//!
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Typed intent.** JS accepts any `intent` object and coerces
//!   `mode`/`budget`/`level` (`===` on strings, `>=`/template ToNumber on
//!   budget, verbatim level of any JSON type). The typed API uses
//!   [`ThinkMode`]: unknown modes, missing budgets and non-string levels
//!   are unrepresentable — `extractThinking` only emits the four typed
//!   shapes.
//! - **`maskKey` input.** JS also accepts arrays (`length`/`slice`/`,`
//!   -join) and throws `TypeError` on truthy non-string/non-array
//!   scalars. The typed API takes `&str`; recorded array cases all
//!   short-circuit to `"***"` and are replayed as such.
//! - **JS number formatting.** Budget echo (`${budget}`) uses a
//!   JS-number formatter for the common range; exponent notation
//!   (`≥1e21`, `<1e-6`) is a documented edge unreachable for token
//!   budgets.
//!
//! ## Transition artifacts
//!
//! working during the JS→Rust transition. The scaffold is slated for
//! deletion — see the feature comment in `Cargo.toml`.

// The real API above is `unsafe`-free and uses no JS-semantics helpers.
// scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

/// Unified thinking intent — the `{ mode, budget?, level? }` shape
/// produced by `extractThinking`
/// (`open-sse/translator/concerns/thinkingUnified.js`).
#[derive(Debug, Clone, PartialEq)]
pub enum ThinkMode {
    /// `mode: "none"` — thinking disabled; logs as `"off"`.
    Disabled,
    /// `mode: "auto"` — provider decides; logs as `"auto"`.
    Auto,
    /// `mode: "budget"` — explicit token budget (`intent.budget`).
    Budget(f64),
    /// `mode: "level"` — named effort level (`intent.level`).
    Level(String),
}

/// JS `String(number)` for the magnitudes token budgets take.
fn js_number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n == f64::INFINITY {
        return "Infinity".to_string();
    }
    if n == f64::NEG_INFINITY {
        return "-Infinity".to_string();
    }
    if n == 0.0 {
        return "0".to_string(); // JS String(-0) === "0"
    }
    // Rust `{}` prints integral floats without a decimal point, matching
    // JS `String(n)` for |n| < 1e21; JS switches to `1e+21` exponent
    // notation beyond that (and below 1e-6) — unreachable for budgets.
    format!("{n}")
}

/// Format a thinking intent for the request log line.
///
/// Port of `fmtThink` (`src/sse/utils/logger.js:47`). `None` is the JS
/// `null`/`undefined` intent or an unrecognized mode; `Some` is the
/// display label (`"off"`, `"auto"`, `"{n}k"`, raw budget, or the level
/// label verbatim).
pub fn fmt_think(intent: Option<&ThinkMode>) -> Option<String> {
    match intent? {
        ThinkMode::Disabled => Some("off".to_string()),
        ThinkMode::Auto => Some("auto".to_string()),
        ThinkMode::Budget(b) => {
            // `intent.budget >= 1000 ? Math.round(b/1000)+"k" : `${b}``
            if *b >= 1000.0 {
                // Math.round: half toward +∞; budgets are positive so
                // f64::round (half away from zero) agrees.
                Some(format!("{}k", js_number_to_string((b / 1000.0).round())))
            } else {
                Some(js_number_to_string(*b))
            }
        }
        ThinkMode::Level(level) => Some(level.clone()),
    }
}

/// Mask an API key for logs: `"<first4 UTF-16 units>...<last4>"`, or
/// `"***"` when shorter than 8 UTF-16 code units.
///
/// Port of `maskKey` (`src/sse/utils/logger.js:114`). Slicing is on
/// UTF-16 code units like JS `String#slice`/`length`; a slice boundary
/// inside a surrogate pair degrades to U+FFFD via `from_utf16_lossy`,
/// matching the scaffold's behavior (JS would emit a lone surrogate —
/// unrepresentable in Rust `String`, documented divergence).
pub fn mask_key(key: &str) -> String {
    let units: Vec<u16> = key.encode_utf16().collect();
    if units.len() < 8 {
        return "***".to_string();
    }
    let head = String::from_utf16_lossy(&units[..4]);
    let tail = String::from_utf16_lossy(&units[units.len() - 4..]);
    format!("{head}...{tail}")
}
