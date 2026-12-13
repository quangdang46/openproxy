//! Token pre-refresh before expiry (oracle
//! `src/sse/services/backgroundTokenRefresh.js`): every tick, OAuth
//! connections whose access token expires within
//! `max(providerLead, 30min)` are refreshed *before* expiry, sequentially
//! with an inter-account delay so upstream providers (especially
//! Google: `antigravity`/`gemini-cli`) are not burst.
//!
//! The existing Rust tick (`gateway::sse_background_refresh`, outside
//! this slice's ownership) selects due connections but refreshes them
//! back-to-back with no delay. This module is the missing core —
//! selection, delay schedule and a fail-open sequential runner with
//! injected clock/sleep/jitter/refresh — for that tick to call
//! (wiring snippet in `~/workspace/openproxy-work/D3-routes.txt`).

use std::future::Future;
use std::time::Duration;

use serde_json::Value;

/// `BACKGROUND_REFRESH_LEAD_MS`: refresh when expiry is within 30 min.
pub const BACKGROUND_REFRESH_LEAD_MS: i64 = 30 * 60 * 1000;
/// `DEFAULT_INTERVAL_MS` / `INITIAL_DELAY_MS` for the scheduler.
pub const DEFAULT_INTERVAL_MS: u64 = 5 * 60 * 1000;
pub const INITIAL_DELAY_MS: u64 = 10 * 1000;
/// `SENSITIVE_PROVIDERS`.
pub const SENSITIVE_PROVIDERS: &[&str] = &["antigravity", "gemini-cli"];

/// Inter-account delay configuration (oracle env overrides
/// `BG_REFRESH_DELAY_MS` / `BG_REFRESH_GOOGLE_DELAY_MS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreRefreshDelays {
    pub normal_base_ms: u64,
    pub sensitive_base_ms: u64,
}

impl Default for PreRefreshDelays {
    fn default() -> Self {
        Self {
            normal_base_ms: 1_500,
            sensitive_base_ms: 12_000,
        }
    }
}

impl PreRefreshDelays {
    /// Oracle: `Number(process.env.X) || default` (0/NaN → default).
    pub fn from_env() -> Self {
        let read = |key: &str, default: u64| {
            std::env::var(key)
                .ok()
                .and_then(|v| v.trim().parse::<f64>().ok())
                .filter(|n| n.is_finite() && *n > 0.0)
                .map(|n| n as u64)
                .unwrap_or(default)
        };
        Self {
            normal_base_ms: read("BG_REFRESH_DELAY_MS", 1_500),
            sensitive_base_ms: read("BG_REFRESH_GOOGLE_DELAY_MS", 12_000),
        }
    }
}

pub fn is_sensitive_provider(provider: &str) -> bool {
    SENSITIVE_PROVIDERS.contains(&provider)
}

/// Delay after refreshing `provider` before the next account (oracle
/// tick loop): sensitive = base + `floor(random * 4000)`, normal =
/// base + 200. `jitter_sample` is the injected `Math.random()` in
/// `[0, 1)`.
pub fn delay_after(provider: &str, delays: PreRefreshDelays, jitter_sample: f64) -> Duration {
    if is_sensitive_provider(provider) {
        let jitter = (jitter_sample.clamp(0.0, 0.999_999) * 4000.0).floor() as u64;
        Duration::from_millis(delays.sensitive_base_ms + jitter)
    } else {
        Duration::from_millis(delays.normal_base_ms + 200)
    }
}

fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `selectConnectionsNeedingRefresh(connections, nowMs)` with the two
/// oracle delegates injected: `expiry_ms` (`getCredentialExpiryMs`) and
/// `provider_lead_ms` (`getRefreshLeadMs`, non-finite → 0). OAuth +
/// refreshToken + known expiry strictly inside the lead window
/// (`expiresAtMs - nowMs < leadMs`, so already-expired also qualifies).
pub fn select_connections_needing_refresh(
    connections: &[Value],
    now_ms: i64,
    expiry_ms: impl Fn(&Value) -> Option<i64>,
    provider_lead_ms: impl Fn(&str) -> f64,
) -> Vec<Value> {
    let mut out = Vec::new();
    for conn in connections {
        if !conn.is_object() {
            continue;
        }
        let auth_type = conn
            .get("authType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase()
            .replace('_', "");
        if auth_type != "oauth" {
            continue;
        }
        if !js_truthy(conn.get("refreshToken")) {
            continue;
        }
        let Some(expires_at) = expiry_ms(conn) else {
            continue;
        };
        let provider = conn.get("provider").and_then(Value::as_str).unwrap_or("");
        let lead = provider_lead_ms(provider);
        let lead = if lead.is_finite() { lead as i64 } else { 0 };
        let lead_ms = lead.max(BACKGROUND_REFRESH_LEAD_MS);
        if expires_at - now_ms < lead_ms {
            out.push(conn.clone());
        }
    }
    out
}

/// One account's refresh outcome in a tick report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreRefreshOutcome {
    pub connection_id: String,
    pub provider: String,
    pub ok: bool,
    pub error: Option<String>,
    /// Delay slept after this account (`None` for the last one).
    pub delay_after_ms: Option<u64>,
}

/// Sequential fail-open tick over the due set (oracle
/// `runBackgroundTokenRefreshTick` inner loop): refresh each account,
/// swallow per-account failures, sleep the inter-account delay between
/// accounts (never after the last). `sleep`/`jitter` are injected so
/// tests run on a fake clock with no real waiting.
pub async fn run_pre_refresh_tick<R, RFut, S, SFut, J>(
    due: &[Value],
    delays: PreRefreshDelays,
    mut refresh: R,
    mut sleep: S,
    mut jitter: J,
) -> Vec<PreRefreshOutcome>
where
    R: FnMut(Value) -> RFut,
    RFut: Future<Output = Result<(), String>>,
    S: FnMut(Duration) -> SFut,
    SFut: Future<Output = ()>,
    J: FnMut() -> f64,
{
    let mut report = Vec::with_capacity(due.len());
    for (i, conn) in due.iter().enumerate() {
        let provider = conn
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let result = refresh(conn.clone()).await;
        let delay = if i + 1 < due.len() {
            let d = delay_after(&provider, delays, jitter());
            sleep(d).await;
            Some(d.as_millis() as u64)
        } else {
            None
        };
        report.push(PreRefreshOutcome {
            connection_id: conn
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            provider,
            ok: result.is_ok(),
            error: result.err(),
            delay_after_ms: delay,
        });
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn block_on<F: Future>(fut: F) -> F::Output {
        use std::task::{Context, Poll};
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut fut = Box::pin(fut);
        for _ in 0..10_000 {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(v) => return v,
                Poll::Pending => std::hint::spin_loop(),
            }
        }
        panic!("future pended");
    }

    const NOW: i64 = 1_768_478_400_000;

    fn conn(id: &str, provider: &str, expires_in_ms: i64) -> Value {
        json!({
            "id": id, "provider": provider, "authType": "oauth",
            "refreshToken": "rt", "expiresAtMs": NOW + expires_in_ms,
        })
    }

    #[test]
    fn selection_is_pre_expiry_with_lead() {
        let conns = vec![
            conn("soon", "claude", 10 * 60_000),    // inside 30m lead
            conn("later", "claude", 2 * 3_600_000), // outside
            conn("expired", "codex", -60_000),      // already expired
            conn("edge", "claude", BACKGROUND_REFRESH_LEAD_MS), // strict <
            json!({"id":"apikey","provider":"claude","authType":"apikey",
                   "refreshToken":"rt","expiresAtMs":NOW}),
            json!({"id":"nort","provider":"claude","authType":"oauth",
                   "expiresAtMs":NOW}),
            json!({"id":"noexp","provider":"claude","authType":"oauth",
                   "refreshToken":"rt"}),
        ];
        let due = select_connections_needing_refresh(
            &conns,
            NOW,
            |c| c.get("expiresAtMs").and_then(Value::as_i64),
            |_| 0.0,
        );
        let ids: Vec<_> = due.iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["soon", "expired"]);
        // Provider lead larger than 30m widens the window.
        let due = select_connections_needing_refresh(
            &conns,
            NOW,
            |c| c.get("expiresAtMs").and_then(Value::as_i64),
            |p| {
                if p == "claude" {
                    3.0 * 3_600_000.0
                } else {
                    0.0
                }
            },
        );
        let ids: Vec<_> = due.iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["soon", "later", "expired", "edge"]);
    }

    #[test]
    fn delay_schedule_matches_oracle() {
        let d = PreRefreshDelays::default();
        assert_eq!(delay_after("claude", d, 0.5), Duration::from_millis(1_700));
        assert_eq!(
            delay_after("antigravity", d, 0.0),
            Duration::from_millis(12_000)
        );
        assert_eq!(
            delay_after("gemini-cli", d, 0.5),
            Duration::from_millis(14_000)
        );
        assert!(delay_after("antigravity", d, 0.999) < Duration::from_millis(16_000));
    }

    #[test]
    fn tick_is_sequential_fail_open_with_delays() {
        let due = vec![
            conn("a", "antigravity", 0),
            conn("b", "claude", 0),
            conn("c", "codex", 0),
        ];
        let slept = Rc::new(RefCell::new(Vec::new()));
        let slept2 = slept.clone();
        let order = Rc::new(RefCell::new(Vec::new()));
        let order2 = order.clone();
        let report = block_on(run_pre_refresh_tick(
            &due,
            PreRefreshDelays::default(),
            move |c| {
                order2
                    .borrow_mut()
                    .push(c["id"].as_str().unwrap().to_string());
                async move {
                    if c["id"] == "b" {
                        Err("upstream 500".to_string())
                    } else {
                        Ok(())
                    }
                }
            },
            move |d| {
                slept2.borrow_mut().push(d);
                async {}
            },
            || 0.25, // jitter sample -> +1000ms sensitive
        ));
        assert_eq!(*order.borrow(), ["a", "b", "c"]);
        // Delay after a (sensitive 12000+1000) and after b (1500+200),
        // none after last; b's failure does not stop the tick.
        assert_eq!(
            *slept.borrow(),
            [Duration::from_millis(13_000), Duration::from_millis(1_700)]
        );
        assert_eq!(report.len(), 3);
        assert!(report[0].ok && !report[1].ok && report[2].ok);
        assert_eq!(report[1].error.as_deref(), Some("upstream 500"));
        assert_eq!(report[2].delay_after_ms, None);
    }
}
