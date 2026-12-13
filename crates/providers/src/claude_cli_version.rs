#![forbid(unsafe_code)]

use serde_json::Value;
use std::sync::{LazyLock, Mutex};

/// `VERSION_RE = /^\d+\.\d+\.\d+$/`.
fn is_version(s: &str) -> bool {
    let mut parts = s.split('.');
    let mut count = 0;
    for part in parts.by_ref() {
        count += 1;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    count == 3
}

/// `cmp(a, b)` — numeric compare of the three dot-separated parts.
fn cmp(a: &str, b: &str) -> i64 {
    let pa: Vec<f64> = a
        .split('.')
        .map(|p| p.parse::<f64>().unwrap_or(f64::NAN))
        .collect();
    let pb: Vec<f64> = b
        .split('.')
        .map(|p| p.parse::<f64>().unwrap_or(f64::NAN))
        .collect();
    for i in 0..3 {
        let (x, y) = (
            pa.get(i).copied().unwrap_or(f64::NAN),
            pb.get(i).copied().unwrap_or(f64::NAN),
        );
        if x != y {
            // pa[i] - pb[i]; NaN only for non-numeric parts, unreachable for
            // strings that passed is_version.
            return if x < y { -1 } else { 1 };
        }
    }
    0
}

/// `pinned` — computed once at module load in the original from
/// `process.env.CLAUDE_CLI_VERSION`. Read lazily on first call here; the only
/// divergence is an env change between module load and first call.
pub static PINNED: LazyLock<Option<String>> = LazyLock::new(|| {
    std::env::var("CLAUDE_CLI_VERSION")
        .ok()
        .filter(|v| is_version(v))
});

struct CliVersionState {
    /// `let fallback = "2.1.322"` — raised by `setClaudeCliFallback`.
    fallback: String,
    /// `let current = null` — set by `lookup` on a successful fetch.
    current: Option<String>,
}

static STATE: Mutex<CliVersionState> = Mutex::new(CliVersionState {
    fallback: String::new(),
    current: None,
});

fn state() -> std::sync::MutexGuard<'static, CliVersionState> {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if g.fallback.is_empty() {
        // Lazy init keeps `Mutex::new` const; the literal is the JS default.
        g.fallback = "2.1.322".to_string();
    }
    g
}

/// Port of `getClaudeCliVersion` (`open-sse/utils/claudeCliVersion.js:37`).
pub fn get_claude_cli_version() -> Result<serde_json::Value, String> {
    if let Some(p) = PINNED.as_ref() {
        return Ok(Value::String(p.clone()));
    }
    let st = state();
    let out = match st.current.as_deref() {
        Some(cur) if cmp(cur, &st.fallback) > 0 => cur.to_string(),
        _ => st.fallback.clone(),
    };
    Ok(Value::String(out))
}

/// Port of `setClaudeCliFallback` (`claudeCliVersion.js:33`): raises
/// `fallback` only when `version` matches `VERSION_RE` and compares greater
/// than the current fallback. Returns `null` — the JS function returns
/// `undefined`, which the JSON wire surfaces as `null`.
pub fn set_claude_cli_fallback(version: &str) -> Result<serde_json::Value, String> {
    if is_version(version) {
        let mut st = state();
        if cmp(version, &st.fallback) > 0 {
            st.fallback = version.to_string();
        }
    }
    Ok(Value::Null)
}

/// Port of the `current = version` write inside `lookup`
/// (`claudeCliVersion.js:50`): records the last successful npm lookup
/// result. Unconditional — the JS validates `VERSION_RE` before assigning,
/// so this stores whatever it is given, matching the original.
pub fn set_claude_cli_current(version: &str) -> Result<serde_json::Value, String> {
    state().current = Some(version.to_string());
    Ok(Value::Null)
}
