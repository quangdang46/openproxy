//! listed in `docs/migration/crates-domain-map.json` (`gateway`) into one
//! the shared `js-values` crate (`js_bridge` -> `js_values`).
//!
//! Modules are grouped by concern (chat, sse/stream, mitm, tunnel/tailscale,
//! pxpipe/headroom, rtk, deploy/v1). Where a former crate had both a typed
//! wrapper (`lib.rs`) and a wire `Value` engine (`port.rs`), the engine is
//! kept under a `*_value` name and the typed wrapper keeps the plain name;
//! where the typed `lib.rs` had graduated to the implementation the wire
//! scaffold duplicate was dropped. Network/process/fetch/fs/timer IO stays
//! JS-side: former `not-wired` stubs keep their original messages.

#![forbid(unsafe_code)]

// --- account selection ---
pub mod account_selection;

// --- chat ---
pub mod bypass_handler;
pub mod chat_core;
pub mod chat_core_file;
pub mod simulation;

// --- sse/stream ---
pub mod sse;
pub mod sse_background_refresh;
pub mod sse_quota;
pub mod sse_utils;
pub mod stream;
pub mod stream_handler;
pub mod stream_helpers;

// --- mitm ---
pub mod mitm;
pub mod mitm_cert;
pub mod mitm_dns;
pub mod mitm_kiro;

// --- tunnel/tailscale ---
pub mod tailscale;
pub mod tailscale_check;
pub mod tunnel_cloudflare;
pub mod tunnel_disable;
pub mod tunnel_enable;
pub mod tunnel_status;
pub mod tunnel_tailscale_disable;
pub mod tunnel_tailscale_enable;
pub mod tunnel_tailscale_install;

// --- pxpipe/headroom ---
pub mod headroom;
pub mod headroom_extras;
pub mod headroom_status;
pub mod headroom_stop;
pub mod pxpipe_health;
pub mod pxpipe_restart;
pub mod pxpipe_status;

// --- rtk ---
pub mod rtk;
pub mod rtk_autodetect;
pub mod rtk_filters;
pub mod rtk_system_inject;

// --- bounded child-process / log-read helpers ---
// Implementation lives in `openproxy_core::proc_util` (shared with
// the browser/CDP/MCP spawns in auth/providers, which cannot depend
// on gateway); re-exported here so existing
// `crate::proc_util` / `openproxy_gateway::proc_util` paths keep
// working. One implementation, no copy.
pub use openproxy_core::proc_util;

// --- deploy/v1 ---
pub mod netlify_deploy;
pub mod v1_messages;
pub mod v1_models;
pub mod v1_systemone;
pub mod v1beta_models;
pub mod v1beta_models_path;
pub mod vercel_deploy;
