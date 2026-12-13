//! JS-value semantics used across the OpenProxy Rust backend.
//!
//! `js` is the JSON transport of the N-API bindings: values JSON cannot express
//! as marker objects, and the `sort`/`number_to_string`/`math_round` helpers
//! reproduce V8 semantics. `utf16` indexes JS strings in UTF-16 code units.
//!
//! These helpers model JavaScript value semantics (truthiness, coercion,
//! marker transport for values JSON cannot express) in one place.

#![forbid(unsafe_code)]

pub mod js;
pub mod utf16;
pub mod wire;
