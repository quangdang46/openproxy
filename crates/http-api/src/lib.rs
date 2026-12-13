//! HTTP route-handler pure cores for OpenProxy (ported from 9Router).
//!
//! in `docs/migration/crates-domain-map.json` into one idiomatic crate.
//! shared `js-values` crate.
//!
//! Modules group the route handlers by area. Pure cores are ported
//! (CORS header sets, request validation/parsing, response shaping,
//! status mapping); DB/fetch/fs IO stays as documented `not-wired` stubs
//! or injected parameters — no behaviour invented. Where the former
//! micro-crates had both a wire-shaped engine and a typed wrapper, the
//! engine keeps the plain name and the typed wrapper carries a
//! descriptive suffix (`*_typed`, `*_value`, `*_ref`).

#![forbid(unsafe_code)]

pub mod catalog;
pub mod combos;
pub mod gitbook;
pub mod health_version;
pub mod i18n;
pub mod keys;
pub mod models;
pub mod oauth_import;
pub mod providers;
pub mod search;
pub mod search_combo;
pub(crate) mod search_normalizers;
pub(crate) mod search_pinned;
pub mod settings;
pub mod tags;
pub mod tooling;
pub mod v1;

pub use tags::cors_headers as tags_cors_headers;
