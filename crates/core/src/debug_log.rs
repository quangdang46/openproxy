#![forbid(unsafe_code)]

//! Pure helpers ported from `open-sse/utils/debugLog.js` (`ts()`
//! formatting over broken-down time parts, the `isDev` env check and
//! the log-line shape); the `console.log` side effect and the clock
//! read stay JS — parts are passed in.

/// `ts()` (`debugLog.js:5-7`): `HH:MM:SS` with each part padded to 2
/// digits (`hour12: false`, `"2-digit"` hour/minute/second). Parts
/// come from the caller, who reads the clock.
pub fn ts(hours: u32, minutes: u32, seconds: u32) -> String {
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

/// `isDev` (`debugLog.js:3`): `process.env.NODE_ENV !== "production"`
/// over the env string passed in (missing env → dev).
pub fn is_dev(node_env: Option<&str>) -> bool {
    node_env != Some("production")
}

/// The line `dbg` prints (`debugLog.js:11`):
/// `` `[${ts()}] 🐛 [DBG:${tag}] ${msg}` `` — the bug emoji is U+1F41B
/// followed by a space. Returns the empty string when disabled
/// (`debugLog.js:10`).
pub fn format_line(tag: &str, msg: &str, time: &str, enabled: bool) -> String {
    if !enabled {
        return String::new();
    }
    format!("[{time}] \u{1f41b} [DBG:{tag}] {msg}")
}

/// `dbg(tag, msg)` (`debugLog.js:9-12`): no-op in production
/// (`NODE_ENV === "production"`, read live here instead of module
/// state), else appends `[HH:MM:SS] 🐛 [DBG:tag] msg\n` to the
/// stdout sink (the injectable console seam).
pub fn dbg(
    tag: serde_json::Value,
    msg: serde_json::Value,
    stdout: &mut String,
) -> Result<(), String> {
    dbg_with_env(
        &tag,
        &msg,
        stdout,
        std::env::var("NODE_ENV").ok().as_deref(),
    )
}

/// [`dbg`] with explicit env + clock parts for tests.
pub fn dbg_with_env(
    tag: &serde_json::Value,
    msg: &serde_json::Value,
    stdout: &mut String,
    node_env: Option<&str>,
) -> Result<(), String> {
    if !is_dev(node_env) {
        return Ok(());
    }
    let now = chrono::Local::now();
    let time = ts(
        now.format("%H").to_string().parse().unwrap_or(0),
        now.format("%M").to_string().parse().unwrap_or(0),
        now.format("%S").to_string().parse().unwrap_or(0),
    );
    let line = format_line(&js_string(tag), &js_string(msg), &time, true);
    stdout.push_str(&line);
    stdout.push('\n');
    Ok(())
}

fn js_string(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}
