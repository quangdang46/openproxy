//! Search combo / fallback loop (oracle `src/sse/handlers/search.js:74-96`
//! combo expansion + `open-sse/services/combo.js:handleComboChat`, and the
//! per-provider credential fallback loop `search.js:150-236`).
//!
//! The oracle runs a web-search combo through the generic combo engine:
//! members are tried in combo order (`fallback`), or rotated first
//! (`round-robin` with a sticky limit, `combo.js:getRotatedModels`);
//! `smart` without a resolver/session (the search handler passes neither)
//! keeps combo order. A member that errors advances to the next member
//! (credential-fault and request-scoped failures alike — see
//! `checkFallbackError`); a 2xx with zero usable content also advances
//! (`isZeroContentResponse`, `combo.js:392-410`). For search the
//! zero-content shape is an empty `results` list with no answer text.
//! When every member fails, the last error wins, except a
//! "no credentials" exhaustion which surfaces as 503
//! (`combo.js:531-545`).
//!
//! This module is the transport-agnostic core: ordering, emptiness and
//! the attempt loop. The server supplies one attempt closure per
//! candidate (provider + connection), so account-level fallback inside
//! a provider and provider-level combo fallback compose in one loop.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Mutex;

use serde_json::Value;

/// Combo strategy (`settings.comboStrategies[name].fallbackStrategy ||
/// settings.comboStrategy || "fallback"`, search.js:86).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComboStrategy {
    Fallback,
    RoundRobin,
    /// `smart` with no resolver/session in the search path = combo order.
    Smart,
}

impl ComboStrategy {
    pub fn parse(s: Option<&str>) -> Self {
        match s {
            Some("round-robin") => Self::RoundRobin,
            Some("smart") => Self::Smart,
            _ => Self::Fallback,
        }
    }
}

/// Per-combo rotation state (`combo.js:comboRotationState`).
#[derive(Clone, Copy, Debug, Default)]
pub struct RotationState {
    pub index: usize,
    pub consecutive_use_count: usize,
}

/// Process-wide rotation state, keyed by combo name (oracle module-level
/// `comboRotationState` Map; `__default__` when unnamed).
static ROTATION: Mutex<Option<HashMap<String, RotationState>>> = Mutex::new(None);

/// `normalizeStickyLimit` (combo.js:143): parse int, positive else 1.
pub fn normalize_sticky_limit(sticky: Option<&Value>) -> usize {
    let parsed = match sticky {
        Some(Value::Number(n)) => n.as_f64().map(|f| f.trunc() as i64),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    };
    match parsed {
        Some(n) if n > 0 => n as usize,
        _ => 1,
    }
}

/// `getRotatedModels` (combo.js:161-190) against explicit state:
/// rotate so `state.index` leads; advance the index after
/// `sticky_limit` consecutive uses. Non-round-robin / ≤1 member keeps
/// order and leaves state untouched.
pub fn order_combo_models(
    models: &[String],
    strategy: ComboStrategy,
    sticky_limit: usize,
    state: &mut RotationState,
) -> Vec<String> {
    if models.len() <= 1 || strategy != ComboStrategy::RoundRobin {
        return models.to_vec();
    }
    let sticky = sticky_limit.max(1);
    let current = state.index % models.len();
    let rotated: Vec<String> = models[current..]
        .iter()
        .chain(models[..current].iter())
        .cloned()
        .collect();
    // Saturating: a state seeded at usize::MAX (or a sticky limit
    // of usize::MAX reached after ~never calls) must not overflow.
    let next_use = state.consecutive_use_count.saturating_add(1);
    if next_use >= sticky {
        state.index = (current + 1) % models.len();
        state.consecutive_use_count = 0;
    } else {
        state.index = current;
        state.consecutive_use_count = next_use;
    }
    rotated
}

/// [`order_combo_models`] against the process-wide rotation map.
pub fn order_combo_models_global(
    models: &[String],
    combo_name: Option<&str>,
    strategy: ComboStrategy,
    sticky_limit: usize,
) -> Vec<String> {
    let key = combo_name.unwrap_or("__default__").to_string();
    let mut guard = ROTATION.lock().unwrap_or_else(|p| p.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    let state = map.entry(key).or_default();
    order_combo_models(models, strategy, sticky_limit, state)
}

/// Reset rotation for every name a combo CRUD mutation touches
/// (oracle `combos/[id]/route.js:53-54,74`: PUT resets the previous
/// name and, on rename, the new name; DELETE resets the deleted
/// name — name selection is `combos::rotation_reset_names` /
/// `delete_reset_name`). The server combo handlers call this after
/// a successful update/delete so a renamed/recreated combo does
/// not inherit stale round-robin state. Empty names are skipped
/// (they key the `__default__` bucket, which CRUD never owns).
pub fn reset_combo_rotation_names<'a>(names: impl IntoIterator<Item = &'a str>) {
    // One lock acquisition for the whole batch: a concurrent
    // rotation must not interleave between the old-name and
    // new-name resets of a rename and repopulate stale state.
    let mut guard = ROTATION.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(map) = guard.as_mut() {
        for name in names {
            if !name.is_empty() {
                map.remove(name);
            }
        }
    }
}

/// `resetComboRotation` (combo.js:193): one combo or all.
pub fn reset_combo_rotation(combo_name: Option<&str>) {
    let mut guard = ROTATION.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(map) = guard.as_mut() {
        match combo_name {
            Some(name) => {
                map.remove(name);
            }
            None => map.clear(),
        }
    }
}

/// Zero-content search response: 2xx envelope whose `body.results` is
/// empty/absent and which carries no answer text (chat-based search
/// answers with `body.answer.text` even when citations are empty).
/// Accepts either the `{status, headers, body}` envelope or a bare body.
pub fn search_response_is_empty(resp: &Value) -> bool {
    let body = resp.get("body").unwrap_or(resp);
    let has_results = body
        .get("results")
        .and_then(Value::as_array)
        .is_some_and(|r| !r.is_empty());
    if has_results {
        return false;
    }
    let answer_text = body
        .get("answer")
        .and_then(|a| a.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("");
    answer_text.trim().is_empty()
}

/// Extract an upstream HTTP status embedded in a search-core error
/// string (`"{provider} returned {status}: …"`, search.rs), if any.
pub fn search_error_status(err: &str) -> Option<u16> {
    let marker = " returned ";
    let start = err.find(marker)? + marker.len();
    let digits: String = err[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.len() == 3 {
        digits.parse().ok()
    } else {
        None
    }
}

/// One failed attempt, for the caller's log / final error shaping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchAttemptFailure {
    pub candidate: String,
    pub error: String,
    /// Upstream status when known (embedded in the error or supplied).
    pub status: Option<u16>,
    /// True when the attempt returned 2xx-but-empty (zero content).
    pub empty: bool,
}

/// Outcome of [`run_search_fallback`].
#[derive(Debug)]
pub enum SearchFallbackOutcome {
    /// First non-empty success; `attempts` counts candidates tried.
    Success { response: Value, attempts: usize },
    /// Every candidate failed or was empty. `last_error`/`last_status`
    /// follow combo.js: first non-empty error status sticks
    /// (`if (!lastStatus)`), error text is the most recent failure's;
    /// `all_no_credentials` mirrors the 503 mapping.
    Exhausted {
        failures: Vec<SearchAttemptFailure>,
        last_error: String,
        last_status: Option<u16>,
        all_no_credentials: bool,
    },
}

/// Run candidates in order, advancing on error and on empty 2xx
/// (except: an empty result from the *last* candidate is returned as
/// success, mirroring combo.js only zero-content-checking non-final
/// seats — the client gets the honest empty result rather than an
/// invented error). `attempt` receives the candidate label.
pub async fn run_search_fallback<F, Fut>(candidates: &[String], attempt: F) -> SearchFallbackOutcome
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    run_fallback_with(candidates, search_response_is_empty, attempt).await
}

/// [`run_search_fallback`] with a caller emptiness predicate (web
/// fetch combo: error-only fallback, `|_| false`).
pub async fn run_fallback_with<F, Fut, E>(
    candidates: &[String],
    is_empty: E,
    mut attempt: F,
) -> SearchFallbackOutcome
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
    E: Fn(&Value) -> bool,
{
    let mut failures: Vec<SearchAttemptFailure> = Vec::new();
    let mut last_status: Option<u16> = None;
    for (i, candidate) in candidates.iter().enumerate() {
        let is_last = i + 1 == candidates.len();
        match attempt(candidate.clone()).await {
            Ok(resp) => {
                if is_empty(&resp) && !is_last {
                    if last_status.is_none() {
                        last_status = Some(200);
                    }
                    failures.push(SearchAttemptFailure {
                        candidate: candidate.clone(),
                        error: "Zero usable content".to_string(),
                        status: Some(200),
                        empty: true,
                    });
                    continue;
                }
                return SearchFallbackOutcome::Success {
                    response: resp,
                    attempts: i + 1,
                };
            }
            Err(e) => {
                let status = search_error_status(&e);
                if last_status.is_none() {
                    last_status = status;
                }
                failures.push(SearchAttemptFailure {
                    candidate: candidate.clone(),
                    error: e,
                    status,
                    empty: false,
                });
            }
        }
    }
    let last_error = failures
        .last()
        .map(|f| f.error.clone())
        .unwrap_or_else(|| "All combo models unavailable".to_string());
    let all_no_credentials = !failures.is_empty()
        && failures
            .iter()
            .all(|f| f.error.to_lowercase().contains("no credentials"));
    SearchFallbackOutcome::Exhausted {
        failures,
        last_error,
        last_status,
        all_no_credentials,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::future::Future;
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

    fn models() -> Vec<String> {
        vec!["tavily".into(), "exa".into(), "brave-search".into()]
    }

    #[test]
    fn fallback_and_smart_keep_combo_order() {
        let mut st = RotationState::default();
        assert_eq!(
            order_combo_models(&models(), ComboStrategy::Fallback, 1, &mut st),
            models()
        );
        assert_eq!(
            order_combo_models(&models(), ComboStrategy::Smart, 1, &mut st),
            models()
        );
        assert_eq!(st.index, 0);
    }

    #[test]
    fn round_robin_rotates_with_sticky_limit() {
        let mut st = RotationState::default();
        // sticky=2: tavily leads twice, then exa twice, then brave.
        let leads: Vec<String> = (0..5)
            .map(|_| {
                order_combo_models(&models(), ComboStrategy::RoundRobin, 2, &mut st)[0].clone()
            })
            .collect();
        assert_eq!(leads, ["tavily", "tavily", "exa", "exa", "brave-search"]);
        // Rotation is a true rotation (fallback order preserved).
        let mut st = RotationState {
            index: 1,
            consecutive_use_count: 0,
        };
        assert_eq!(
            order_combo_models(&models(), ComboStrategy::RoundRobin, 1, &mut st),
            ["exa", "brave-search", "tavily"]
        );
        assert_eq!(normalize_sticky_limit(Some(&json!(0))), 1);
        assert_eq!(normalize_sticky_limit(Some(&json!("3"))), 3);
        assert_eq!(normalize_sticky_limit(None), 1);
    }

    #[test]
    fn empty_detection() {
        assert!(search_response_is_empty(
            &json!({"status":200,"body":{"results":[],"answer":null}})
        ));
        assert!(!search_response_is_empty(
            &json!({"status":200,"body":{"results":[{"url":"https://a"}],"answer":null}})
        ));
        // Chat search: answer text with no citations is content.
        assert!(!search_response_is_empty(
            &json!({"body":{"results":[],"answer":{"text":"42"}}})
        ));
        assert!(search_response_is_empty(
            &json!({"body":{"results":[],"answer":{"text":"  "}}})
        ));
    }

    #[test]
    fn fallback_on_error_then_empty_then_success() {
        let tried = Rc::new(RefCell::new(Vec::new()));
        let tried2 = tried.clone();
        let out = block_on(run_search_fallback(&models(), move |cand| {
            tried2.borrow_mut().push(cand.clone());
            async move {
                match cand.as_str() {
                    "tavily" => Err("tavily returned 429: rate limited".to_string()),
                    "exa" => Ok(json!({"status":200,"body":{"results":[],"answer":null}})),
                    _ => Ok(json!({"status":200,"body":{"results":[{"url":"https://a"}]}})),
                }
            }
        }));
        match out {
            SearchFallbackOutcome::Success { response, attempts } => {
                assert_eq!(attempts, 3);
                assert_eq!(response["body"]["results"][0]["url"], "https://a");
            }
            other => panic!("expected success, got {other:?}"),
        }
        assert_eq!(*tried.borrow(), models());
    }

    #[test]
    fn empty_last_candidate_is_returned_not_error() {
        let out = block_on(run_search_fallback(&models()[..1], |_cand| async {
            Ok(json!({"status":200,"body":{"results":[],"answer":null}}))
        }));
        assert!(matches!(
            out,
            SearchFallbackOutcome::Success { attempts: 1, .. }
        ));
    }

    #[test]
    fn reset_names_clears_only_named_rotation() {
        // Unique names: the rotation map is process-global.
        let a = "round6-reset-a";
        let b = "round6-reset-b";
        for name in [a, b] {
            let first =
                order_combo_models_global(&models(), Some(name), ComboStrategy::RoundRobin, 1);
            assert_eq!(first[0], "tavily");
        }
        // Without reset the next call rotates to exa.
        let rotated = order_combo_models_global(&models(), Some(b), ComboStrategy::RoundRobin, 1);
        assert_eq!(rotated[0], "exa");
        // CRUD reset (PUT prev+new / DELETE name) restarts `a` only;
        // empty names never clear the __default__ bucket.
        reset_combo_rotation_names([a, ""]);
        let restarted = order_combo_models_global(&models(), Some(a), ComboStrategy::RoundRobin, 1);
        assert_eq!(restarted[0], "tavily");
        reset_combo_rotation_names([a, b]);
    }

    #[test]
    fn exhausted_reports_last_error_and_no_credentials() {
        let out = block_on(run_search_fallback(&models()[..2], |cand| async move {
            Err(format!("No credentials for provider: {cand}"))
        }));
        match out {
            SearchFallbackOutcome::Exhausted {
                failures,
                last_error,
                all_no_credentials,
                ..
            } => {
                assert_eq!(failures.len(), 2);
                assert!(last_error.contains("exa"), "{last_error}");
                assert!(all_no_credentials);
            }
            other => panic!("expected exhausted, got {other:?}"),
        }
        assert_eq!(search_error_status("tavily returned 503: down"), Some(503));
        assert_eq!(search_error_status("network error"), None);
    }
}
