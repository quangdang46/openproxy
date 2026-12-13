//! 9Router per-tool settings pure cores (cline/copilot/cowork/crush/hermes/kilo/openclaw/pi/deepseek-tui shape helpers)
//!
//! shared `js-values` crate (`js_bridge` -> `js_values`). IO (fs/exec/fetch/clock) stays
//! JS-side: former `not-wired` stubs keep their original messages.

#![forbid(unsafe_code)]

pub mod cline;
pub mod cline_auth;
pub mod cline_envelope;
pub mod copilot;
pub mod copilot_models;
pub mod cowork;
pub mod crush;
pub mod hermes;
pub mod hermes_profiles;
pub mod kilo;
pub mod openclaw;
pub mod pi;
pub mod resolve_api_key;
