#![forbid(unsafe_code)]

use serde_json::Value;

/// Event names that terminate an OpenAI Responses stream — the same set
/// as the JS original.
const TERMINAL_EVENT_NAMES: [&str; 4] = [
    "response.completed",
    "response.done",
    "response.failed",
    "error",
];

/// JS truthiness over plain JSON values (no marker decoding — see crate
/// docs). `NaN` cannot occur in `serde_json::Value`.
fn json_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Resolve the effective event name for a stream chunk.
///
/// Port of `getOpenAIResponsesEventName`
/// (`open-sse/utils/responsesStreamHelpers.js`). `Some` carries either the
/// truthy `event_name` verbatim or `chunk.type` when it is a string;
/// `None` is the JS `null` result.
pub fn openai_responses_event_name(event_name: &Value, chunk: &Value) -> Option<Value> {
    if json_truthy(event_name) {
        return Some(event_name.clone());
    }
    // `chunk && typeof chunk.type === "string"` — `Value::get` already
    // yields `None` for non-objects, matching JS `?.`/boxing semantics.
    if json_truthy(chunk)
        && let Some(t) = chunk.get("type").and_then(Value::as_str)
    {
        return Some(Value::String(t.to_string()));
    }
    None
}

/// Whether the chunk/event pair terminates an OpenAI Responses stream.
///
/// Port of `isOpenAIResponsesTerminalEvent`
/// (`open-sse/utils/responsesStreamHelpers.js`). True when the resolved
/// event name is a terminal name, or when `chunk.response.status` is
/// `"completed"`/`"failed"`.
pub fn is_openai_responses_terminal_event(event_name: &Value, chunk: &Value) -> bool {
    let name = openai_responses_event_name(event_name, chunk);
    if name
        .as_ref()
        .and_then(Value::as_str)
        .is_some_and(|s| TERMINAL_EVENT_NAMES.contains(&s))
    {
        return true;
    }
    // `chunk?.response?.status` — primitives yield undefined → no match.
    let status = chunk
        .get("response")
        .and_then(|r| r.get("status"))
        .and_then(Value::as_str);
    matches!(status, Some("completed") | Some("failed"))
}
