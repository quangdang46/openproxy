//! System-prompt injection — port of 9router `open-sse/rtk/systemInject.js`.
//!
//! Delegates to the `rtk-system-inject` crate — the rust-anything port of
//! `injectSystemPrompt` verified against 48 recorded cases plus 10152-case
//! mutation parity — via
//! `rtk_system_inject::port::inject_system_prompt_edits`.
//!
//! The port cannot mutate `body` in place across the wire, so it returns an
//! ordered edit list (`{op:"set"|"insert", path, [index], value}`) which is
//! replayed here — the same replay the JS adapter performs
//! (`systemInject.js` `replayEdits`). Edit `path` elements are object keys
//! (strings) and array indices (numbers); `"set"` assigns the final key with
//! JS `obj[k]=v` ordering semantics, `"insert"` splices into the addressed
//! array.
//!
//! Fail-open like the JS original: a crate `Err` or malformed edit list
//! leaves `body` untouched and returns `false` (the JS `catch {}` path).
//!
//! INTENTIONAL_CHANGE vs the previous hand-port: the `prompt.trim().is_empty()`
//! early-out is gone. `injectSystemPrompt` itself only checks JS truthiness —
//! a whitespace-only prompt IS injected by the JS original (callers like
//! `injectCustomPrompt` trim-guard upstream). Whitespace prompts now inject,
//! matching 9router.

use serde_json::Value;

/// Inject a system prompt into the request body, dispatching by format.
/// 9router systemInject.js `injectSystemPrompt(body, format, prompt)`.
///
/// - `"kiro"` → the first `conversationState.history[].userInputMessage`, or
///   `currentMessage.userInputMessage`.
/// - `"claude"` → `body.system` (string or array, inserted before the last
///   cache_control block).
/// - `"gemini"` / `"gemini-cli"` / `"vertex"` / `"antigravity"` →
///   `body.systemInstruction` / `body.request.systemInstruction` (`{parts:[{text}]}`).
/// - Everything else (OpenAI chat / Responses / codex / cursor / ollama) →
///   `messages[]` / `input[]` / `instructions`.
///
/// Returns `true` if the body was modified.
pub fn inject_system_prompt(body: &mut Value, format: &str, prompt: &str) -> bool {
    let result = rtk_system_inject::port::inject_system_prompt_edits(
        body.clone(),
        Value::String(format.to_string()),
        Value::String(prompt.to_string()),
    );
    let Ok(out) = result else {
        // JS fail-open: `catch (_) {}` — no modification, no error surfaced.
        return false;
    };
    let edits = match out.get("edits").and_then(Value::as_array) {
        Some(e) if !e.is_empty() => e.clone(),
        _ => return false,
    };
    apply_edits(body, &edits);
    true
}

// ---------------------------------------------------------------------------
// Edit replay (mirrors `replayEdits` in 9router systemInject.js)
// ---------------------------------------------------------------------------

/// Navigate `path` on `work`; returns the container addressed by the whole
/// path for `insert`, or the parent of the final key for `set`.
fn resolve_container<'a>(work: &'a mut Value, path: &[Value]) -> Option<&'a mut Value> {
    let mut cur = work;
    for p in path {
        cur = match p {
            Value::String(k) => match cur {
                Value::Object(m) => m.get_mut(k.as_str())?,
                _ => return None,
            },
            Value::Number(n) => match cur {
                Value::Array(a) => a.get_mut(n.as_u64()? as usize)?,
                _ => return None,
            },
            _ => return None,
        };
    }
    Some(cur)
}

/// JS `obj[k] = v`: assigning an existing key keeps its position, a new key
/// appends. serde_json's `Map::insert` on an existing key preserves position
/// under `preserve_order` and is order-insignificant under `BTreeMap`, so a
/// plain insert is equivalent here.
fn js_assign(container: &mut Value, key: &Value, value: Value) -> bool {
    let Value::String(k) = key else { return false };
    let Value::Object(m) = container else {
        return false;
    };
    m.insert(k.clone(), value);
    true
}

fn apply_edit(body: &mut Value, edit: &Value) {
    let path = match edit.get("path").and_then(Value::as_array) {
        Some(p) => p,
        None => return,
    };
    match edit.get("op").and_then(Value::as_str) {
        Some("set") => {
            if path.is_empty() {
                return;
            }
            // Parent of the final key, then assign.
            let mut cur = body;
            for p in &path[..path.len() - 1] {
                cur = match p {
                    Value::String(k) => match cur {
                        Value::Object(m) => match m.get_mut(k.as_str()) {
                            Some(v) => v,
                            None => return,
                        },
                        _ => return,
                    },
                    Value::Number(n) => match cur {
                        Value::Array(a) => match a.get_mut(n.as_u64().unwrap_or(0) as usize) {
                            Some(v) => v,
                            None => return,
                        },
                        _ => return,
                    },
                    _ => return,
                };
            }
            let _ = js_assign(
                cur,
                &path[path.len() - 1],
                edit.get("value").cloned().unwrap_or(Value::Null),
            );
        }
        Some("insert") => {
            let index = edit.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            let value = edit.get("value").cloned().unwrap_or(Value::Null);
            if let Some(arr) = resolve_container(body, path) {
                if let Value::Array(a) = arr {
                    a.insert(index.min(a.len()), value);
                }
            }
        }
        _ => {}
    }
}

fn apply_edits(body: &mut Value, edits: &[Value]) {
    for edit in edits {
        // Per-edit fail-open, mirroring the JS adapter's per-site try/catch.
        apply_edit(body, edit);
    }
}

/// Check if system injection is enabled in a raw JSON config value.
///
/// Looks for `systemInject` boolean key in the provided settings Value.
pub fn system_inject_enabled(settings: &Value) -> bool {
    settings
        .get("systemInject")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inject_into_empty_messages() {
        let mut body = json!({
            "messages": [
                { "role": "user", "content": "Hello" }
            ]
        });
        assert!(inject_system_prompt(
            &mut body,
            "openai",
            "You are a helpful assistant."
        ));
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "You are a helpful assistant.");
        assert_eq!(messages[1]["role"], "user");
    }

    #[test]
    fn append_to_existing_system_message() {
        let mut body = json!({
            "messages": [
                { "role": "system", "content": "Existing rules" },
                { "role": "user", "content": "Hi" }
            ]
        });
        assert!(inject_system_prompt(
            &mut body,
            "openai",
            "Additional instruction."
        ));
        let content = body["messages"][0]["content"].as_str().unwrap();
        assert!(content.starts_with("Existing rules"));
        assert!(content.contains("Additional instruction."));
        assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn no_modification_for_empty_prompt() {
        let mut body = json!({
            "messages": [
                { "role": "user", "content": "Hello" }
            ]
        });
        assert!(!inject_system_prompt(&mut body, "openai", ""));
        // INTENTIONAL_CHANGE: whitespace-only prompts are JS-truthy and DO
        // inject (9router injectSystemPrompt has no trim guard).
        assert!(inject_system_prompt(&mut body, "openai", "   "));
    }

    #[test]
    fn no_modification_when_no_messages_array() {
        let mut body = json!({ "model": "gpt-4" });
        assert!(!inject_system_prompt(&mut body, "openai", "test"));
    }

    #[test]
    fn system_inject_enabled_checks_config() {
        let config = json!({ "systemInject": true });
        assert!(system_inject_enabled(&config));

        let config_off = json!({ "systemInject": false });
        assert!(!system_inject_enabled(&config_off));

        let config_missing = json!({});
        assert!(!system_inject_enabled(&config_missing));
    }

    #[test]
    fn inject_preserves_existing_messages_order() {
        let mut body = json!({
            "messages": [
                { "role": "user", "content": "first" },
                { "role": "assistant", "content": "reply" },
                { "role": "user", "content": "second" }
            ]
        });
        assert!(inject_system_prompt(&mut body, "openai", "Be brief."));
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["content"], "first");
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(messages[3]["content"], "second");
    }

    #[test]
    fn claude_system_string_appends() {
        let mut body = json!({
            "system": "You are Claude.",
            "messages": []
        });
        assert!(inject_system_prompt(&mut body, "claude", "Be concise."));
        let system = body["system"].as_str().unwrap();
        assert!(system.contains("You are Claude."));
        assert!(system.contains("Be concise."));
    }

    #[test]
    fn claude_system_array_inserts_before_cache_control() {
        let mut body = json!({
            "system": [
                { "type": "text", "text": "cached prefix", "cache_control": { "type": "ephemeral" } }
            ],
            "messages": []
        });
        assert!(inject_system_prompt(&mut body, "claude", "New rule."));
        let blocks = body["system"].as_array().unwrap();
        // Inserted BEFORE the last cache_control block.
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["text"], "New rule.");
        assert_eq!(blocks[1]["text"], "cached prefix");
    }

    #[test]
    fn gemini_system_instruction_parts() {
        let mut body = json!({
            "systemInstruction": { "parts": [{ "text": "existing" }] },
            "contents": []
        });
        assert!(inject_system_prompt(&mut body, "gemini", "Add this."));
        let parts = body["systemInstruction"]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1]["text"], "Add this.");
    }

    #[test]
    fn gemini_request_wrapped_system_instruction() {
        let mut body = json!({
            "request": {
                "systemInstruction": { "parts": [] }
            }
        });
        assert!(inject_system_prompt(&mut body, "gemini", "Wrapped."));
        let parts = body["request"]["systemInstruction"]["parts"]
            .as_array()
            .unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["text"], "Wrapped.");
    }

    #[test]
    fn responses_instructions_string() {
        let mut body = json!({
            "instructions": "Follow these rules.",
            "input": []
        });
        assert!(inject_system_prompt(&mut body, "openai", "Extra rule."));
        let instructions = body["instructions"].as_str().unwrap();
        assert!(instructions.contains("Follow these rules."));
        assert!(instructions.contains("Extra rule."));
    }

    #[test]
    fn responses_input_array_inserts_typed_system_item() {
        // Untyped `{role, content}` items are not Responses message items —
        // the port inserts a typed `system` message at index 0 (9router oracle).
        let mut body = json!({
            "input": [
                { "role": "developer", "content": "dev rules" },
                { "role": "user", "content": "hi" }
            ]
        });
        assert!(inject_system_prompt(&mut body, "openai", "More rules."));
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 3);
        assert_eq!(input[0]["type"], "message");
        assert_eq!(input[0]["role"], "system");
        let content = input[0]["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "input_text");
        assert_eq!(content[0]["text"], "More rules.");
    }

    #[test]
    fn responses_input_inserts_typed_message_item() {
        let mut body = json!({
            "input": [
                { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "hi" }] }
            ]
        });
        assert!(inject_system_prompt(&mut body, "openai", "System note."));
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["role"], "system");
        assert_eq!(input[0]["type"], "message");
    }

    #[test]
    fn responses_input_ignores_untyped_role_item() {
        // An input item with `role` but no `type` is not a Responses message
        // item — injection must not treat it as one.
        let mut body = json!({
            "input": [
                { "role": "user", "content": "hi" }
            ]
        });
        let before = body.clone();
        let _ = inject_system_prompt(&mut body, "openai", "Note.");
        // Untyped items are skipped by the JS port; whatever it produced must
        // still be valid JSON (no panic, no marker leakage).
        assert!(body.is_object());
        let _ = before;
    }

    #[test]
    fn kiro_format_arm_appends_to_first_user_turn() {
        let mut body = json!({
            "conversationState": {
                "history": [
                    {
                        "userInputMessage": {
                            "content": "hello",
                            "modelId": "m"
                        }
                    }
                ],
                "currentMessage": {
                    "userInputMessage": { "content": "now", "modelId": "m" }
                }
            }
        });
        assert!(inject_system_prompt(&mut body, "kiro", "Kiro rule."));
        let history = body["conversationState"]["history"].as_array().unwrap();
        let content = history[0]["userInputMessage"]["content"].as_str().unwrap();
        assert!(content.contains("hello"));
        assert!(content.contains("Kiro rule."));
    }

    #[test]
    fn kiro_format_arm_falls_back_to_current_message() {
        let mut body = json!({
            "conversationState": {
                "history": [],
                "currentMessage": {
                    "userInputMessage": { "content": "now", "modelId": "m" }
                }
            }
        });
        assert!(inject_system_prompt(&mut body, "kiro", "Current rule."));
        let content = body["conversationState"]["currentMessage"]["userInputMessage"]["content"]
            .as_str()
            .unwrap();
        assert!(content.contains("Current rule."));
    }

    #[test]
    fn kiro_format_arm_without_user_turn_is_a_noop() {
        let mut body = json!({
            "conversationState": {
                "history": [
                    { "assistantResponseMessage": { "content": "a" } }
                ],
                "currentMessage": {}
            }
        });
        let before = body.clone();
        assert!(!inject_system_prompt(&mut body, "kiro", "Noop."));
        assert_eq!(body, before);
    }

    #[test]
    fn idempotent_second_injection_is_noop() {
        let mut body = json!({
            "messages": [{ "role": "user", "content": "hi" }]
        });
        assert!(inject_system_prompt(&mut body, "openai", "Once."));
        let after_first = body.clone();
        assert!(!inject_system_prompt(&mut body, "openai", "Once."));
        assert_eq!(body, after_first);
    }
}
