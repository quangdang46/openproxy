//! Shared helpers for the rust-anything port crates.
//!
//! `js` is the JSON transport of the N-API bindings: values JSON cannot express
//! (`undefined`, lone-surrogate UTF-16 strings, NaN/Infinity/-0) cross `index.cjs`
//! as marker objects, and the `sort`/`number_to_string`/`math_round` helpers
//! reproduce V8 semantics. `utf16` indexes JS strings in UTF-16 code units.
//!
//! Every port crate originally carried a byte-identical copy of these two
//! modules (generated scaffolding). They now live here once; port crates keep
//! `src/js.rs`/`src/utf16.rs` as thin `pub use js_bridge::...` re-exports so
//! `crate::js::foo` call sites are unchanged. See `README.md`.

#![forbid(unsafe_code)]

pub mod js;
pub mod utf16;
