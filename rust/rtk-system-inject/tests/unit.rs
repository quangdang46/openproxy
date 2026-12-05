//! Domain unit tests for `inject_system_prompt` — one per dispatch
//! branch plus the guards and dedup behavior.

use rtkinject_rs::{InjectEdit, PathSeg, inject_system_prompt};
use serde_json::{Value, json};

fn prompt() -> Value {
    json!("INJECT_ME")
}

#[test]
fn guards_noop() {
    // falsy body / prompt, non-object body
    let mut b = json!(null);
    assert!(inject_system_prompt(&mut b, None, &prompt()).is_empty());
    let mut b = json!({"messages": []});
    assert!(inject_system_prompt(&mut b, None, &json!(null)).is_empty());
    let mut b = json!("x");
    assert!(inject_system_prompt(&mut b, None, &prompt()).is_empty());
    assert_eq!(b, json!("x"));
    // empty-string body is falsy in JS
    let mut b = json!("");
    assert!(inject_system_prompt(&mut b, None, &prompt()).is_empty());
}

#[test]
fn instructions_string_appends_with_separator() {
    let mut b = json!({"instructions": "base"});
    let edits = inject_system_prompt(&mut b, None, &prompt());
    assert_eq!(b["instructions"], json!("base\n\nINJECT_ME"));
    assert_eq!(edits.len(), 1);
    assert!(matches!(edits[0], InjectEdit::Set { .. }));
}

#[test]
fn instructions_dedup() {
    // prompt already present as a \n\n-separated segment → no edit
    let mut b = json!({"instructions": "a\n\nINJECT_ME\n\nb"});
    assert!(inject_system_prompt(&mut b, None, &prompt()).is_empty());
    assert_eq!(b["instructions"], json!("a\n\nINJECT_ME\n\nb"));
}

#[test]
fn chat_messages_no_system_inserts_at_zero() {
    let mut b = json!({"messages": [{"role": "user", "content": "hi"}]});
    let edits = inject_system_prompt(&mut b, None, &prompt());
    assert_eq!(b["messages"][0]["role"], json!("system"));
    assert_eq!(b["messages"][0]["content"], json!("INJECT_ME"));
    assert_eq!(b["messages"][1]["role"], json!("user"));
    assert_eq!(edits.len(), 1);
    assert!(matches!(
        &edits[0],
        InjectEdit::Insert { index: 0, .. }
    ));
}

#[test]
fn chat_appends_to_existing_system_string_content() {
    let mut b = json!({"messages": [
        {"role": "system", "content": "sys"},
        {"role": "user", "content": "hi"}
    ]});
    inject_system_prompt(&mut b, None, &prompt());
    assert_eq!(b["messages"][0]["content"], json!("sys\n\nINJECT_ME"));
    assert_eq!(b["messages"].as_array().unwrap().len(), 2);
}

#[test]
fn chat_array_content_inserts_text_part() {
    let mut b = json!({"messages": [
        {"role": "developer", "content": [{"type": "text", "text": "a"}]}
    ]});
    inject_system_prompt(&mut b, None, &prompt());
    let parts = b["messages"][0]["content"].as_array().unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[1], json!({"type": "text", "text": "INJECT_ME"}));
}

#[test]
fn claude_system_string() {
    let mut b = json!({"system": "be nice"});
    inject_system_prompt(&mut b, Some("claude"), &prompt());
    assert_eq!(b["system"], json!("be nice\n\nINJECT_ME"));
}

#[test]
fn claude_system_array_inserts_before_last_cache_control() {
    let mut b = json!({"system": [
        {"type": "text", "text": "a"},
        {"type": "text", "text": "cached", "cache_control": {"type": "ephemeral"}}
    ]});
    inject_system_prompt(&mut b, Some("claude"), &prompt());
    let sys = b["system"].as_array().unwrap();
    // inserted before the cache_control block (index 1)
    assert_eq!(sys[1], json!({"type": "text", "text": "INJECT_ME"}));
    assert_eq!(sys[2]["text"], json!("cached"));
}

#[test]
fn gemini_uses_system_instruction_when_snake_key_present() {
    let mut b = json!({"system_instruction": {"parts": [{"text": "old"}]}});
    inject_system_prompt(&mut b, Some("vertex"), &prompt());
    let parts = b["system_instruction"]["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[1], json!({"text": "INJECT_ME"}));
    assert!(b.get("systemInstruction").is_none());
}

#[test]
fn gemini_request_wrapper() {
    let mut b = json!({"request": {"systemInstruction": {"parts": []}}});
    inject_system_prompt(&mut b, Some("gemini"), &prompt());
    assert_eq!(
        b["request"]["systemInstruction"]["parts"][0],
        json!({"text": "INJECT_ME"})
    );
}

#[test]
fn responses_input_inserts_message() {
    let mut b = json!({"input": [{"type": "message", "role": "user",
        "content": [{"type": "input_text", "text": "hi"}]}]});
    inject_system_prompt(&mut b, None, &prompt());
    let input = b["input"].as_array().unwrap();
    assert_eq!(input[0]["role"], json!("system"));
    assert_eq!(
        input[0]["content"],
        json!([{"type": "input_text", "text": "INJECT_ME"}])
    );
}

#[test]
fn kiro_format_dedups_into_user_input_content() {
    let mut b = json!({
        "conversationState": {
            "history": [{
                "userInputMessage": {"content": "q1"}
            }]
        }
    });
    let edits = inject_system_prompt(&mut b, Some("kiro"), &prompt());
    assert_eq!(
        b["conversationState"]["history"][0]["userInputMessage"]["content"],
        json!("q1\n\nINJECT_ME")
    );
    assert_eq!(edits.len(), 1);
    // path: conversationState.history.0.userInputMessage.content
    match &edits[0] {
        InjectEdit::Set { path, .. } => {
            assert_eq!(path.len(), 5);
            assert_eq!(path[0], PathSeg::Key("conversationState".into()));
            assert_eq!(path[2], PathSeg::Index(0));
        }
        _ => panic!("expected set"),
    }
}

#[test]
fn kiro_body_detected_without_format() {
    let mut b = json!({
        "conversationState": {
            "currentMessage": {"userInputMessage": {"content": ""}}
        }
    });
    inject_system_prompt(&mut b, None, &prompt());
    assert_eq!(
        b["conversationState"]["currentMessage"]["userInputMessage"]["content"],
        json!("INJECT_ME")
    );
}

#[test]
fn unknown_format_falls_back_to_body_shape() {
    let mut b = json!({"instructions": "x"});
    inject_system_prompt(&mut b, Some("openai"), &prompt());
    assert_eq!(b["instructions"], json!("x\n\nINJECT_ME"));
}
