#![forbid(unsafe_code)]

use serde_json::Value;

/// JS truthiness of a plain JSON value: `false`/`null`/`0`/`NaN`/`""`
/// wire-marker objects, which the typed API treats as ordinary objects)
/// are truthy.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(_) => true,
    }
}

/// State of one `createFinishOnceGuard` instance, threaded explicitly
/// through the recorded steps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuardState {
    /// The captured `streamFinished` flag.
    pub finished: bool,
}

impl GuardState {
    /// Decode a guard state from a plain JSON object, applying JS
    /// truthiness to its `finished` member. Non-objects and missing
    /// members decode to `false`, matching `!!(state && state.finished)`
    /// in `oracle.mjs:20,29`.
    pub fn from_value(state: &Value) -> Self {
        let finished = state
            .as_object()
            .and_then(|o| o.get("finished"))
            .is_some_and(truthy);
        Self { finished }
    }

    /// The JS-shaped state object (`{ finished }`).
    pub fn to_value(&self) -> Value {
        serde_json::json!({ "finished": self.finished })
    }
}

/// Result of one `finishOnce` step: the new flag and whether the
/// callback was entered on this call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FinishStep {
    /// Always `true` after `finishOnce` — the flag is set on the
    /// first call and stays set.
    pub finished: bool,
    /// `true` only on the transition from an unfinished guard. The
    /// callback's own result/throw is not observable here.
    pub invoked: bool,
}

impl FinishStep {
    /// The JS-shaped step result (`{ finished, invoked }`), with key
    /// order matching `oracle.mjs`.
    pub fn to_value(&self) -> Value {
        let mut out = serde_json::Map::new();
        out.insert("finished".into(), Value::Bool(self.finished));
        out.insert("invoked".into(), Value::Bool(self.invoked));
        Value::Object(out)
    }
}

/// One `finishOnce()` step over `state` (`oracle.mjs:18-25`).
///
/// The first call on an unfinished guard flips `finished` and reports
/// `invoked: true`; a guard that has already finished is a no-op. The
/// caller owns the returned state; see [`GuardState`] for why it is
/// explicit rather than captured in a closure.
pub fn finish_once_step(state: &GuardState) -> FinishStep {
    FinishStep {
        finished: true,
        invoked: !state.finished,
    }
}

/// `hasFinished()` over `state` (`oracle.mjs:28-30`) — a pure read.
pub fn has_finished(state: &GuardState) -> bool {
    state.finished
}

// ---- ported engine section ----
use serde_json::{Map, json};

/// Port of `finishOnceStep` (`oracle.mjs`): JS truthiness of `state.finished`
/// decides the transition; first call reports `invoked: true`.
pub fn finish_once_step_value(state: Value) -> Result<Value, String> {
    let finished = match &state {
        Value::Object(o) => o.get("finished").map(truthy).unwrap_or(false),
        _ => false,
    };
    let mut out = Map::new();
    out.insert("finished".to_string(), json!(true));
    out.insert("invoked".to_string(), json!(!finished));
    Ok(Value::Object(out))
}

/// Port of `hasFinished` (`oracle.mjs`): JS truthiness of `state.finished`.
pub fn has_finished_value(state: Value) -> Result<Value, String> {
    let finished = match &state {
        Value::Object(o) => o.get("finished").map(truthy).unwrap_or(false),
        _ => false,
    };
    Ok(json!(finished))
}
