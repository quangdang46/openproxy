//! Usage tracking — real Rust port of `open-sse/utils/usageTracking.js`.
//!
//! Token-usage accounting for the routing pipeline: buffer merging,
//! per-format filtering, normalization/canonicalization, validity
//! checks, extraction from stream chunks, merge, and the estimation /
//! formatting helpers.
//!
//! Typed API: every export takes and returns `serde_json::Value` —
//! usage payloads are arbitrary JSON objects whose shape varies by
//! provider format, so the wire boundary is `Value` passthrough (same
//! convention as `responsesapi-rs` / `cursor-resp`). Functions return
//! `Result<Value, String>` where the JS original could throw a
//! `TypeError` for non-object inputs (representable here as `Err`).
//!
//! JS-semantics helpers (`is_undefined`, `as_number`, `string_units`,
//! `number_to_string`, …) come from the pure-Rust `js-bridge` crate via
//! `src/js.rs`. Wire-marker objects (`$undefined`, `$utf16`, `$num`,
//! …) — an `napi-compat` encoding artifact — are still recognized by
//! those helpers; recorded cases containing them are skipped (see
//! `tests/recorded.rs`, 913 cases).
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Marker objects are interpreted.** A plain-JSON caller passing
//!   `{"$undefined": true}` literally would get JS-`undefined`
//!   semantics; real usage payloads never contain `$`-prefixed
//!   single-key objects, and the markers only exist to carry
//!   non-JSON JS values across the napi boundary.
//! - **`logUsage`/`COLORS`/`DEBUG_USAGE` stay JS-side** — they are
//!   console/env-bound, not pure functions (noted in `src/port.rs`).
//!
//! ## Transition artifacts
//!
//! `src/{wire,utf16}.rs` + `src/napi.rs` are the rust-anything
//! scaffold, compiled only under the non-default `napi-compat` feature
//! so `index.cjs` / `open-sse/utils/usageTracking.js` keep working
//! during the JS→Rust transition. They are slated for deletion — see
//! the feature docs in `Cargo.toml`.

// `js` + `port` are the real implementation: pure Rust (the only
// external helper crate is `js-bridge`, which has no napi dependency).
pub mod js;
pub mod port;

/// Crate-root re-exports of the typed API (`port::*`).
pub use port::*;

#[cfg(feature = "napi-compat")]
mod napi;
#[cfg(feature = "napi-compat")]
pub mod utf16;
#[cfg(feature = "napi-compat")]
pub(crate) mod wire;
