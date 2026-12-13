#![forbid(unsafe_code)]

//! The Rust port of `src/app/api/cli-tools/cowork-mcp-registry/`.
//!
//! route handler that pages `https://api.anthropic.com/mcp-registry/v0/servers`
//! with `fetch`, keeps a mutable `globalThis` cache with a 1h TTL, and
//! returns `NextResponse.json` — all IO/state-bound.
//!
//! The pure helper `isDirectConnect` (`route.js:16`) IS portable and is
//! bound below as the extra native export `isDirectConnect`. It is not part
//! of the original module's public API, so `record` cannot reach it; the
//! port is verified by reading only.
//!
//! `record` records 0 cases because `exports` is empty; the original is a
//! `"use server"` module importing `next/server` anyway.

use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

fn re_claude_mediated() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^https?://[^/]*\bmcp\.claude\.com\b").unwrap())
}

fn re_anthropic_mcp() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^https?://api\.anthropic\.com/mcp\b").unwrap())
}

fn re_template_chars() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[<{]").unwrap())
}

fn re_https() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^https://").unwrap())
}

/// Port of `isDirectConnect` (`src/app/api/cli-tools/cowork-mcp-registry/route.js:16`).
///
/// Returns true only for plain `https://` remote URLs that are not
/// claude.ai-mediated (`mcp.claude.com`), not the Anthropic-hosted MCP
/// endpoint (`api.anthropic.com/mcp`), and contain no template markers
/// (`<`, `{`). Non-string or empty input returns false, matching
/// `!url || typeof url !== "string"`.
///
/// JS `\b` (ASCII word boundary) vs Rust unicode `\b`: identical for the
/// ASCII domain literals matched here.
pub fn is_direct_connect_value(url: Value) -> bool {
    let Some(s) = url.as_str() else {
        return false;
    };
    if s.is_empty() {
        return false;
    }
    if re_claude_mediated().is_match(s) {
        return false;
    }
    if re_anthropic_mcp().is_match(s) {
        return false;
    }
    if re_template_chars().is_match(s) {
        return false;
    }
    re_https().is_match(s)
}

// scaffold. The typed API below delegates to the graduated pure
// helpers in ``; IO-bound route handlers stay in JS
// `src/wire.rs` when present) stay behind the non-default
// plain dependency.

/// `isDirectConnect(url)` (`route.js:16`) — pure URL filter.
pub fn is_direct_connect(url: &Value) -> bool {
    is_direct_connect_value(url.clone())
}
