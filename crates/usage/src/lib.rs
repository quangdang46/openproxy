//! micro-crates (`account-fallback`, `capacity-adapter`, `count-tokens`,
//! `provider-pricing`, `usage-chart`, `usage-claude-reset`,
//! `usage-codex-reset-credits`, `usage-history`, `usage-logs`,
//! `usage-providers`, `usage-request-details`, `usage-request-logs`,
//! `usage-services`, `usage-stats`, `usage-stream`, `usage-tracking`)
//! from the shared `js-values` crate.
//!
//! IO (DB, HTTP fetch, SSE emitter, clock) stays JS-side: route handlers
//! that were `not-wired` stubs (`usage-history`'s GET, the reset POSTs,
//! ...) are documented in the owning module and not reimplemented here.
//! The `usage-chart`/`usage-stats` and `usage-logs`/`usage-request-logs`
//! route pairs were byte-identical ports, so each appears once under
//! `stats::period` / `stats::logs`.

#![forbid(unsafe_code)]

pub mod account;
pub mod capacity;
pub mod pre_refresh;
pub mod pricing;
pub mod quota_schedule;
pub mod reset;
pub mod services;
pub mod stats;
pub mod tokens;
pub mod tracking;
