//! Shared foundations: errors, models/catalog, network/proxy, AWS signing, constants, metadata
//!
//! shared `js-values` crate (`js_bridge` -> `js_values`). IO (fs/exec/fetch/clock) stays
//! JS-side: former `not-wired` stubs keep their original messages.

// `deny`, not `forbid`: the single scoped exception is the
// kernel32 timezone query in `time_compat::windows_ffi`
// (`#[allow(unsafe_code)]` on that module only).
#![deny(unsafe_code)]

pub mod antigravity_mitm;
pub mod aws_credentials;
pub mod aws_event_stream;
pub mod aws_sigv4;
pub mod client_detector;
pub mod combo;
pub mod commandcode_headers;
pub mod commandcode_models;
pub mod commandcode_to_openai;
pub mod console_logs;
pub mod constants;
pub mod dashboard_guard;
pub mod db_helpers;
pub mod db_migrations;
pub mod debug_log;
pub mod embedding_providers;
pub mod empty_failover;
pub mod errors;
pub mod gemini_cookies;
pub mod image_providers;
pub mod image_sniff;
pub mod json_depth;
pub mod lib_auth;
pub mod metadata;
pub mod models_catalog;
pub mod models_markers;
pub mod models_max_tokens;
pub mod models_suggested;
pub mod models_util;
pub mod network;
pub mod nous;
pub mod ollama_to_openai;
pub mod ollama_transform;
pub mod omp;
pub mod open_sse_config;
pub mod openai_format;
pub mod openai_types;
pub mod proc_util;
pub mod proxy_fetch;
pub mod proxy_test;
pub mod reasoning_injector;
pub mod redact;
pub mod request_details_headers;
pub mod request_logger;
pub mod responses;
pub mod restart;
pub mod session;
pub mod shared;
pub mod shared_utils;
pub mod social_authorize;
pub mod ssrf_guard;
pub mod tag_blocks;
pub mod thinking_levels;
pub mod time_compat;
pub mod tool_deduper;
pub mod tz_posix;
pub mod upstream_body;
pub mod upstream_headers;
pub mod web_cookie_auth;
pub mod web_tools;
pub mod xiaomi_import;
pub mod xiaomi_key;
