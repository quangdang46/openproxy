#![forbid(unsafe_code)]

/// Port of `stripReasoningContent` (`open-sse/executors/kimchi.js:79`).
///
/// `body?.messages` optional-chains: `null`/`undefined`/primitives yield
/// `undefined`, `Array.isArray` then fails and the function is a no-op.
/// `msg && msg.role === "assistant"` skips null messages; property reads on
/// other primitives never throw. `reasoning_content.length` is the JS
/// UTF-16 code-unit length.
pub fn strip_reasoning_content(mut body: serde_json::Value) -> Result<serde_json::Value, String> {
    const REASONING_PLACEHOLDER_MAX_LEN: usize = 8;

    let messages = match &body {
        serde_json::Value::Object(m) => m.get("messages"),
        _ => None,
    };
    let Some(serde_json::Value::Array(messages)) = messages else {
        return Ok(body);
    };
    // `messages` borrows `body` immutably; collect the indices to strip
    // first, then mutate — avoids the borrow conflict.
    let mut strip: Vec<usize> = Vec::new();
    for (i, msg) in messages.iter().enumerate() {
        let serde_json::Value::Object(m) = msg else {
            continue;
        };
        if m.get("role") != Some(&serde_json::Value::String("assistant".into())) {
            continue;
        }
        if let Some(serde_json::Value::String(rc)) = m.get("reasoning_content")
            && js_values::utf16::units(rc).len() > REASONING_PLACEHOLDER_MAX_LEN
        {
            strip.push(i);
        }
    }
    if !strip.is_empty()
        && let serde_json::Value::Object(m) = &mut body
        && let Some(serde_json::Value::Array(messages)) = m.get_mut("messages")
    {
        for i in strip {
            if let Some(serde_json::Value::Object(msg)) = messages.get_mut(i) {
                msg.remove("reasoning_content");
            }
        }
    }
    Ok(body)
}
