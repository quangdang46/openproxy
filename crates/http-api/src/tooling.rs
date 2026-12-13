// ===== `rust/api-headroom-start` (micro-crate `api-headroom-start`) =====
//! Pure helper ported from `src/app/api/headroom/start/route.js`
//! (`parsePortFromUrl`); the POST handler needs native IO.

use serde_json::{Value, json};

/// `parsePortFromUrl(url)` (`route.js:8`): `new URL(url).port`
/// parsed as int, valid iff `0 < p < 65536`, else `null`.
pub fn parse_port_from_url(url: &str) -> Option<i64> {
    // JS URL port: after the first ':' of the authority, digits
    // only, and the URL parser rejects ports > 65535. A missing
    // port yields "" whose parseInt is NaN -> null.
    let authority = url.split("://").nth(1).unwrap_or(url);
    let authority = authority.split(['/', '?', '#']).next().unwrap_or(authority);
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let port_str = if let Some(rest) = hostport.strip_prefix('[') {
        // IPv6 literal: port follows ']'.
        rest.split(']').nth(1)?.strip_prefix(':')?
    } else {
        hostport.rsplit_once(':').map(|(_, p)| p)?
    };
    let port: i64 = port_str.parse().ok()?;
    if port > 0 && port < 65536 {
        Some(port)
    } else {
        None
    }
}

/// POST handler — needs native IO.
pub async fn post() -> Result<Value, String> {
    Err("server-wired: crates/server implements this route".into())
}

// ===== `rust/api-pxpipe-install` (micro-crate `api-pxpipe-install`) =====
// Pure cores ported from `src/app/api/pxpipe/install/route.js`
// (`{...info, health}` merge + catch body) and
// `src/lib/pxpipe/install.js` constants; npm install and the
// post-install health re-check need native IO.

/// `PXPIPE_PACKAGE` (`install.js:7`).
pub const PXPIPE_PACKAGE: &str = "pxpipe-proxy";
/// Install timeout ms (`install.js:9`): 5 minutes.
pub const INSTALL_TIMEOUT_MS: i64 = 300_000;
/// Route `maxDuration` (`route.js:7`), seconds.
pub const MAX_DURATION_SECS: i64 = 300;

/// Success body (`route.js:13`): install info fields with the
/// fresh health result merged last.
pub fn install_body(info: &Value, health: &Value) -> Value {
    let mut out = match info.as_object() {
        Some(o) => o.clone(),
        None => serde_json::Map::new(),
    };
    out.insert("health".to_string(), health.clone());
    Value::Object(out)
}

/// Catch body (`route.js:15`): `error.code || null`.
pub fn pxpipe_install_error_body(message: &str, code: Option<&str>) -> (u16, Value) {
    (
        500,
        json!({"error": message, "code": code.map(|c| json!(c)).unwrap_or(Value::Null)}),
    )
}

/// POST handler — needs network.
pub async fn post_pxpipe_install() -> Result<Value, String> {
    Err("server-wired: crates/server implements pxpipe install".into())
}

// ===== `rust/api-pxpipe-logs` (micro-crate `api-pxpipe-logs`) =====
// Pure cores ported from `src/app/api/pxpipe/logs/route.js`
// (`limit` parsing/clamp, reversed-events envelope); log/event
// IO needs native IO.

/// `Math.min(Number(searchParams.get("limit")) || 100, 500)`
/// (`route.js:9`): JS `Number()` semantics, `|| 100` fallback,
/// cap 500. Negative limits pass through `Math.min` untouched in
/// JS (the events reader handles them); preserved here.
pub fn parse_limit(raw: Option<&str>) -> f64 {
    let n = raw.and_then(js_number).unwrap_or(0.0);
    let with_default = if n == 0.0 || n.is_nan() { 100.0 } else { n };
    with_default.min(500.0)
}

fn js_number(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return Some(0.0);
    }
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return i64::from_str_radix(hex, 16).ok().map(|v| v as f64);
    }
    t.parse::<f64>().ok()
}

/// `{installLog, events: events.reverse()}` (`route.js:11`):
/// reverses a copy of the events array.
pub fn logs_envelope(install_log: &str, events: &[Value]) -> Value {
    let mut reversed: Vec<Value> = events.to_vec();
    reversed.reverse();
    json!({"installLog": install_log, "events": reversed})
}

/// GET handler — needs native IO.
pub async fn get(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements this route".into())
}

// ===== `rust/api-pxpipe-stop` (micro-crate `api-pxpipe-stop`) =====
// Pure core ported from `src/app/api/pxpipe/stop/route.js`
// (`{stopped, ...status}` success overlay); unload/status IO
// need native IO.

/// Success body (`route.js:12`): `stopped` flag merged ahead of
/// the live status object.
pub fn stop_body(was_loaded: bool, status: &Value) -> Value {
    let mut out = serde_json::Map::new();
    out.insert("stopped".to_string(), Value::Bool(was_loaded));
    if let Some(o) = status.as_object() {
        for (k, v) in o {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

/// Catch body (`route.js:14`).
pub fn pxpipe_stop_error_body(message: &str) -> (u16, Value) {
    (500, json!({"error": message}))
}

/// POST handler — needs native IO.
pub async fn post_pxpipe_stop() -> Result<Value, String> {
    Err("server-wired: crates/server implements pxpipe stop".into())
}

// ===== `rust/api-mcp-plugin-message` (micro-crate `api-mcp-plugin-message`) =====
// Pure cores ported from
// `src/app/api/mcp/[plugin]/message/route.js` (unknown-plugin
// 404 body + error body); plugin registry and child send need native IO.

/// Unknown-plugin rejection (`route.js:9-11`).
pub fn unknown_plugin_body(plugin: &str) -> (u16, Value) {
    (404, json!({"error": format!("Unknown plugin: {plugin}")}))
}

/// Catch body (`route.js:17`): parse/send failure message.
pub fn mcp_error_body(message: Option<&str>) -> (u16, Value) {
    (500, json!({"error": message.unwrap_or("")}))
}

/// POST handler — needs native IO.
pub async fn post_mcp_plugin_message(request: Value, arg1: Value) -> Result<Value, String> {
    let _ = (&request, &arg1);
    Err("server-wired: crates/server implements MCP plugin routes".into())
}
