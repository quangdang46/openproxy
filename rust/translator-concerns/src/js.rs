//! Re-export of the shared `js` helpers from the `js-bridge` crate.
//! `crate::js::foo` call sites are unchanged; the implementation lives in
//! `rust/js-bridge` (see its README for the migration pattern).

#![forbid(unsafe_code)]

pub use js_bridge::js::*;
