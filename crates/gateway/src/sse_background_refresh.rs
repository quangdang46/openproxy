//! The Rust port of `src/sse/services/backgroundTokenRefresh.js`.
//!
//! `selectConnectionsNeedingRefresh` is the only portable export. The rest of
//! - `runBackgroundTokenRefreshTick` — async, loads connections from SQLite
//!   and calls `checkAndRefreshToken` (network) per connection.
//! - `startBackgroundTokenRefresh` / `stopBackgroundTokenRefresh` — read
//!   `process.env`, mutate module-level `started`/timer handles and arm
//!   `setTimeout`/`setInterval`; none of that crosses the bridge.
//!
//! Fidelity notes:
//! - `getCredentialExpiryMs` and `getRefreshLeadMs` are NOT re-implemented:
//!   the JS module delegates them to the already-ported Rust crates
//!   `crates/auth` (`oauth::credential_manager`, `token_refresh`), so this port
//!   calls those crates' `port` functions directly (same wire `Value`
//!   representation, same `$undefined`/`$num`/`$aliasproto` markers).
//! - `nowMs = Date.now()` default: `None`/`{"$undefined":true}` reads the
//!   real clock (`SystemTime`), matching production; recorded cases pass an
//!   explicit `nowMs`.

use serde_json::Value;

/// `BACKGROUND_REFRESH_LEAD_MS` (`backgroundTokenRefresh.js:9`).
const BACKGROUND_REFRESH_LEAD_MS: f64 = 30.0 * 60.0 * 1000.0;

// ---- JS-semantics helpers (same conventions as sibling port crates) ----------

fn is_undef(v: &Value) -> bool {
    js_values::js::is_undefined(v)
}

fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let o = v.as_object()?;
    (o.len() == 1).then(|| o.get(key)).flatten()
}

fn js_typeof(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "object",
        Value::Object(_) => {
            if js_values::js::string_units(v).is_some() {
                "string"
            } else if js_values::js::as_number(v).is_some() {
                "number"
            } else if marker(v, "$bigint").is_some() {
                "bigint"
            } else if marker(v, "$undefined").is_some() {
                "undefined"
            } else {
                "object"
            }
        }
    }
}

/// JS truthiness for the JSON-representable subset.
fn js_truthy(v: &Value) -> bool {
    if is_undef(v) {
        return false;
    }
    match js_typeof(v) {
        "undefined" => false,
        "object" => !v.is_null(),
        "boolean" => matches!(v, Value::Bool(true)),
        "number" => js_values::js::as_number(v).is_some_and(|n| n != 0.0 && !n.is_nan()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .is_some_and(|s| s != "0"),
        "string" => js_values::js::string_units(v).is_some_and(|u| !u.is_empty()),
        _ => false,
    }
}

/// `obj.key` read that never throws: nullish/primitive receiver → miss.
fn safe_prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

/// `String(v)` / `${v}` for the JSON-representable subset (UTF-16 units),
/// same conventions as the `crates/auth` credential manager port.
fn js_to_string_units(v: &Value) -> Option<Vec<u16>> {
    match js_typeof(v) {
        "undefined" => Some("undefined".encode_utf16().collect()),
        "object" => {
            if v.is_null() {
                Some("null".encode_utf16().collect())
            } else if let Some(units) = js_values::js::string_units(v) {
                Some(units)
            } else if marker(v, "$date").is_some() {
                Some("Invalid Date".encode_utf16().collect())
            } else if marker(v, "$bigint").is_some() {
                marker(v, "$bigint")
                    .and_then(|b| b.as_str())
                    .map(|s| s.encode_utf16().collect())
            } else {
                match v {
                    Value::Array(items) => {
                        // Array#toString = join(",") — null/undefined → "".
                        let mut out = String::new();
                        for (i, x) in items.iter().enumerate() {
                            if i > 0 {
                                out.push(',');
                            }
                            if !x.is_null() && !is_undef(x) {
                                out.push_str(&String::from_utf16_lossy(
                                    &js_to_string_units(x).unwrap_or_default(),
                                ));
                            }
                        }
                        Some(out.encode_utf16().collect())
                    }
                    Value::Object(_) => Some("[object Object]".encode_utf16().collect()),
                    _ => None,
                }
            }
        }
        "number" => Some(
            js_values::js::number_to_string(js_values::js::as_number(v).unwrap_or(f64::NAN))
                .encode_utf16()
                .collect(),
        ),
        "boolean" => Some(
            if matches!(v, Value::Bool(true)) {
                "true"
            } else {
                "false"
            }
            .encode_utf16()
            .collect(),
        ),
        "string" => Some(js_values::js::string_units(v).unwrap_or_default()),
        "bigint" => marker(v, "$bigint")
            .and_then(|b| b.as_str())
            .map(|s| s.encode_utf16().collect()),
        _ => None,
    }
}

fn js_to_string(v: &Value) -> String {
    js_to_string_units(v)
        .map(|u| String::from_utf16_lossy(&u))
        .unwrap_or_default()
}

/// `String.prototype.trim` whitespace set (JS WhiteSpace + LineTerminator).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '\u{0009}'..='\u{000d}'
                    | '\u{0020}'
                    | '\u{00a0}'
                    | '\u{1680}'
                    | '\u{2000}'..='\u{200a}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202f}'
                    | '\u{205f}'
                    | '\u{3000}'
                    | '\u{feff}'
            )
    })
}

/// `Number(str)` / `+str` for the JSON string subset: trim → "" is 0,
/// decimal/float/exponent and `Infinity`; hex `0x…` accepted by JS.
fn js_string_to_number(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let (neg, body, signed) = match t.strip_prefix('-') {
        Some(r) => (true, r, true),
        None => (
            false,
            t.strip_prefix('+').map_or(t, |r| r),
            t.starts_with('+'),
        ),
    };
    // HexIntegerLiteral has no sign in JS: `Number("-0x10")` is NaN.
    if !signed && let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        // HexIntegerLiteral — JS accepts `0x` + hex digits only.
        if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return f64::NAN;
        }
        return u64::from_str_radix(hex, 16)
            .map(|n| if neg { -(n as f64) } else { n as f64 })
            .unwrap_or(f64::NAN);
    }
    // JS `Number(str)` accepts only StrNumericLiteral characters; Rust's
    // `f64::from_str` also takes `inf`/`infinity`/`NaN`, which JS rejects.
    if !body
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
    {
        return f64::NAN;
    }
    match body.parse::<f64>() {
        Ok(n) => {
            if n.is_nan() {
                f64::NAN
            } else if neg {
                -n
            } else {
                n
            }
        }
        Err(_) => f64::NAN,
    }
}

/// `ToNumber(v)` for the JSON-representable subset, used by the
/// `expiresAtMs - nowMs` subtraction. BigInt throws the V8 TypeError.
fn js_to_number(v: &Value) -> Result<f64, String> {
    match js_typeof(v) {
        "undefined" => Ok(f64::NAN),
        "object" => {
            if v.is_null() {
                Ok(0.0)
            } else if let Some(n) = js_values::js::as_number(v) {
                Ok(n)
            } else if let Some(units) = js_values::js::string_units(v) {
                Ok(js_string_to_number(&String::from_utf16_lossy(&units)))
            } else if let Value::Array(items) = v {
                // Number(array) → ToPrimitive → join(",") → ToNumber.
                if items.is_empty() {
                    Ok(0.0)
                } else if items.len() == 1 {
                    js_to_number(&items[0])
                } else {
                    Ok(f64::NAN)
                }
            } else {
                Ok(f64::NAN)
            }
        }
        "number" => Ok(js_values::js::as_number(v).unwrap_or(f64::NAN)),
        "boolean" => Ok(if matches!(v, Value::Bool(true)) {
            1.0
        } else {
            0.0
        }),
        "string" => Ok(js_string_to_number(&String::from_utf16_lossy(
            &js_values::js::string_units(v).unwrap_or_default(),
        ))),
        "bigint" => Err(
            "TypeError: Cannot mix BigInt and other types, use explicit conversions".to_string(),
        ),
        _ => Ok(f64::NAN),
    }
}

/// Decode a JS number result (`Value::Number`, `{"$num": …}`) to f64.
fn value_as_f64(v: &Value) -> Option<f64> {
    js_values::js::as_number(v)
}

/// `Date.now()` — real clock in production.
fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
        .floor()
}

// ---- exports ---------------------------------------------------------------------

/// Port of `selectConnectionsNeedingRefresh`
/// (`src/sse/services/backgroundTokenRefresh.js:48`).
///
/// The JS signature is `(connections, nowMs = Date.now())`; the generated
/// binding passes `now_ms: Option<Value>` where `None`/`{"$undefined":true}`
/// is the defaulted `Date.now()`.
pub fn select_connections_needing_refresh(
    connections: Value,
    now_ms_arg: Option<Value>,
) -> Result<Value, String> {
    // `if (!Array.isArray(connections) || connections.length === 0) return [];`
    let items = match &connections {
        Value::Array(a) if !a.is_empty() => a,
        _ => return Ok(Value::Array(Vec::new())),
    };

    let mut out = Vec::new();
    for conn in items {
        // `if (!conn) continue;`
        if !js_truthy(conn) {
            continue;
        }

        // `String(conn.authType || "").toLowerCase().replace(/_/g, "")`
        let auth_raw = safe_prop(conn, "authType")
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let auth_type = if js_truthy(&auth_raw) {
            js_to_string(&auth_raw)
        } else {
            String::new()
        };
        let normalized = auth_type
            .to_lowercase()
            .chars()
            .filter(|c| *c != '_')
            .collect::<String>();
        if normalized != "oauth" {
            continue;
        }

        // `if (!conn.refreshToken) continue;`
        let refresh_token = safe_prop(conn, "refreshToken")
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        if !js_truthy(&refresh_token) {
            continue;
        }

        // `getCredentialExpiryMs(conn)` — ported in crates/auth oauth::credential_manager.
        let expires =
            openproxy_auth::oauth::credential_manager::get_credential_expiry_ms(conn.clone())?;
        // `expiresAtMs === null` → skip. Any non-number JS value would make the
        // subtraction NaN and fail the `<` test below, so non-numbers skip too.
        let expires_at_ms = match value_as_f64(&expires) {
            Some(n) => n,
            None if expires.is_null() => continue,
            None => continue, // NaN/unrepresentable → comparison is false in JS
        };

        // `getRefreshLeadMs(conn.provider)` — ported in crates/auth token_refresh.
        // May return an inherited `Object.prototype` member (function etc.):
        // `Number.isFinite(providerLead)` is then false → treated as 0.
        let provider = safe_prop(conn, "provider")
            .cloned()
            .unwrap_or_else(js_values::js::undefined);
        let provider_lead = openproxy_auth::token_refresh::get_refresh_lead_ms(&provider);
        let provider_lead = value_as_f64(&provider_lead).unwrap_or(0.0);
        let provider_lead = if provider_lead.is_finite() {
            provider_lead
        } else {
            0.0
        };

        let lead_ms = provider_lead.max(BACKGROUND_REFRESH_LEAD_MS);

        // `expiresAtMs - nowMs < leadMs` — `nowMs` is ToNumber'd lazily here,
        // exactly where JS performs the subtraction: a BigInt `nowMs` throws
        // only once a connection reaches this line, and `NaN` comparisons are
        // false, matching JS.
        let now = match &now_ms_arg {
            Some(v) if !is_undef(v) => js_to_number(v)?,
            _ => now_ms(),
        };
        if expires_at_ms - now < lead_ms {
            out.push(conn.clone());
        }
    }

    Ok(Value::Array(out))
}

/// One refresh tick: load connections, select due, refresh each.
/// Injectable for tests; the default loads active connections from
/// the DB store and calls the injected refresher per due connection
/// (fail-open per connection, oracle tick semantics).
pub type RefreshTick = std::sync::Arc<dyn Fn() + Send + Sync>;

struct SchedulerState {
    handle: Option<tokio::task::JoinHandle<()>>,
    tick_running: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

static SCHEDULER: std::sync::OnceLock<std::sync::Mutex<SchedulerState>> =
    std::sync::OnceLock::new();

fn scheduler() -> &'static std::sync::Mutex<SchedulerState> {
    SCHEDULER.get_or_init(|| {
        std::sync::Mutex::new(SchedulerState {
            handle: None,
            tick_running: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    })
}

fn is_truthy_env(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

/// Default tick: DB active connections -> due selection -> refresher
/// seam. Without a refresher the due set is computed and logged
/// (the actual OAuth refresh call lives in the auth/providers slice;
/// wire it via [`start_background_token_refresh_with`]).
pub fn run_background_token_refresh_tick(
    load: &(dyn Fn() -> Result<Vec<Value>, String> + Sync),
    refresh: &(dyn Fn(&Value) -> Result<(), String> + Sync),
) {
    // Oracle inter-account delay (BG_REFRESH_DELAY_MS /
    // BG_REFRESH_GOOGLE_DELAY_MS via PreRefreshDelays::from_env):
    // sleep between accounts, never after the last, so upstream
    // providers (especially antigravity/gemini-cli) are not burst.
    // The tick runs on a blocking thread (spawn_blocking in the
    // scheduler), so a plain thread sleep matches the oracle await.
    run_background_token_refresh_tick_with_delays(
        load,
        refresh,
        openproxy_usage::pre_refresh::PreRefreshDelays::from_env(),
        &|d| std::thread::sleep(d),
        &jitter_sample,
    );
}

/// `Math.random()` stand-in in `[0, 1)` for the sensitive-provider
/// jitter (no rand dependency in this crate): sub-second clock nanos
/// mixed with a per-process counter.
fn jitter_sample() -> f64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::from(d.subsec_nanos()));
    let mixed = nanos.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ COUNTER
            .fetch_add(0x2545_F491_4F6C_DD1D, Ordering::Relaxed)
            .rotate_left(23);
    (mixed >> 11) as f64 / (1u64 << 53) as f64
}

/// Tick body with injected delays/sleep/jitter so tests run with zero
/// base delays and a recording sleep instead of really waiting.
fn run_background_token_refresh_tick_with_delays(
    load: &(dyn Fn() -> Result<Vec<Value>, String> + Sync),
    refresh: &(dyn Fn(&Value) -> Result<(), String> + Sync),
    delays: openproxy_usage::pre_refresh::PreRefreshDelays,
    sleep: &(dyn Fn(std::time::Duration) + Sync),
    jitter: &(dyn Fn() -> f64 + Sync),
) {
    let connections = match load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[BG_TOKEN_REFRESH] tick failed (swallowed): {e}");
            return;
        }
    };
    let due = match select_connections_needing_refresh(
        Value::Array(connections),
        Some(Value::from(now_ms() as i64)),
    ) {
        Ok(Value::Array(d)) => d,
        _ => return,
    };
    for (i, conn) in due.iter().enumerate() {
        if let Err(e) = refresh(conn) {
            eprintln!(
                "[BG_TOKEN_REFRESH] refresh failed (swallowed) provider={}: {e}",
                conn.get("provider").and_then(Value::as_str).unwrap_or("?")
            );
        }
        if i + 1 < due.len() {
            let provider = conn.get("provider").and_then(Value::as_str).unwrap_or("");
            sleep(openproxy_usage::pre_refresh::delay_after(
                provider,
                delays,
                jitter(),
            ));
        }
    }
}

fn default_tick() {
    let load = || {
        let store = openproxy_db::sqlite_store::SqliteStore::open(
            &openproxy_db::sqlite_store::data_dir().join("openproxy.db"),
        )?;
        store.get_provider_connections(None, Some(true))
    };
    let refresh = |conn: &Value| -> Result<(), String> {
        Err(format!(
            "no refresher wired for provider {} (inject via start_background_token_refresh_with)",
            conn.get("provider").and_then(Value::as_str).unwrap_or("?")
        ))
    };
    run_background_token_refresh_tick(&load, &refresh);
}

/// `startBackgroundTokenRefresh({intervalMs})` with injected tick:
/// initial delay 10s, then every interval (default 5m); no-op
/// (false) if already started or DISABLE_BACKGROUND_TOKEN_REFRESH.
/// Requires a tokio runtime; without one returns false (oracle
/// non-server runtime guard).
pub fn start_background_token_refresh_with(
    interval_ms: Option<u64>,
    initial_delay_ms: u64,
    tick: RefreshTick,
) -> Result<bool, String> {
    if is_truthy_env(
        std::env::var("DISABLE_BACKGROUND_TOKEN_REFRESH")
            .ok()
            .as_deref(),
    ) {
        return Ok(false);
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return Ok(false);
    };
    let mut state = scheduler().lock().unwrap_or_else(|p| p.into_inner());
    if state.handle.is_some() {
        return Ok(false);
    }
    let period = interval_ms.filter(|n| *n > 0).unwrap_or(5 * 60 * 1000);
    let tick_running = std::sync::Arc::clone(&state.tick_running);
    let join = handle.spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(initial_delay_ms)).await;
        loop {
            if !tick_running.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let tick = std::sync::Arc::clone(&tick);
                let running = std::sync::Arc::clone(&tick_running);
                tokio::task::spawn_blocking(move || {
                    tick();
                    running.store(false, std::sync::atomic::Ordering::SeqCst);
                });
            }
            tokio::time::sleep(std::time::Duration::from_millis(period)).await;
        }
    });
    state.handle = Some(join);
    Ok(true)
}

/// Port of `startBackgroundTokenRefresh` (`backgroundTokenRefresh.js:146`).
pub fn start_background_token_refresh(arg0: Option<serde_json::Value>) -> Result<bool, String> {
    let interval = arg0
        .as_ref()
        .and_then(|v| v.get("intervalMs"))
        .and_then(Value::as_u64);
    start_background_token_refresh_with(interval, 10_000, std::sync::Arc::new(default_tick))
}

/// Port of `stopBackgroundTokenRefresh` (`backgroundTokenRefresh.js:172`):
/// abort timers, reset started flag. Returns whether it was running.
pub fn stop_background_token_refresh() -> Result<serde_json::Value, String> {
    let mut state = scheduler().lock().unwrap_or_else(|p| p.into_inner());
    let was = state.handle.take();
    if let Some(h) = &was {
        h.abort();
    }
    Ok(Value::Bool(was.is_some()))
}

/// Whether the scheduler is currently started (tests/observability).
pub fn background_token_refresh_started() -> bool {
    scheduler()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .handle
        .is_some()
}

#[cfg(test)]
mod tick_delay_tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;
    use std::time::Duration;

    fn due_conn(provider: &str) -> Value {
        // expiresAt in the distant past: always inside the lead window.
        json!({
            "provider": provider, "authType": "oauth",
            "refreshToken": "rt", "expiresAt": 1,
        })
    }

    #[test]
    fn tick_sleeps_between_accounts_not_after_last() {
        let load = || {
            Ok(vec![
                due_conn("antigravity"),
                due_conn("claude"),
                due_conn("codex"),
            ])
        };
        let refreshed = Mutex::new(Vec::new());
        let refresh = |conn: &Value| {
            refreshed
                .lock()
                .unwrap()
                .push(conn["provider"].as_str().unwrap().to_string());
            // Fail-open: a failed refresh still incurs the delay and
            // does not stop the tick.
            if conn["provider"] == "claude" {
                Err("upstream 500".to_string())
            } else {
                Ok(())
            }
        };
        let slept = Mutex::new(Vec::new());
        let sleep = |d: Duration| slept.lock().unwrap().push(d);
        // Zero base delays: sensitive = 0 + jitter(0)*4000, normal =
        // 0 + 200 (oracle delay_after schedule), recorded not slept.
        let zero = openproxy_usage::pre_refresh::PreRefreshDelays {
            normal_base_ms: 0,
            sensitive_base_ms: 0,
        };
        run_background_token_refresh_tick_with_delays(&load, &refresh, zero, &sleep, &|| 0.0);
        assert_eq!(
            *refreshed.lock().unwrap(),
            ["antigravity", "claude", "codex"]
        );
        assert_eq!(
            *slept.lock().unwrap(),
            [Duration::ZERO, Duration::from_millis(200)]
        );
    }

    #[test]
    fn tick_single_account_never_sleeps() {
        let load = || Ok(vec![due_conn("gemini-cli")]);
        let slept = Mutex::new(Vec::new());
        run_background_token_refresh_tick_with_delays(
            &load,
            &|_| Ok(()),
            openproxy_usage::pre_refresh::PreRefreshDelays::default(),
            &|d| slept.lock().unwrap().push(d),
            &|| 0.5,
        );
        assert!(slept.lock().unwrap().is_empty());
    }
}
