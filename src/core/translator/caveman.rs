//! Caveman prompt injection -- appends a terse-style system prompt
//! to reduce output token usage.
//!
//! Ported from the JS `cavemanPrompts` map in 9router.
//! The injection targets the format-specific system-instruction field.

use serde_json::Value;

use crate::core::translator::registry::Format;

/// All supported caveman compression levels.
pub const CAVEMAN_LEVELS: [&str; 6] = [
    "lite",
    "full",
    "ultra",
    "wenyan-lite",
    "wenyan",
    "wenyan-ultra",
];

/// Return the prompt text for a given level name.
pub fn get_caveman_prompt(level: &str) -> &'static str {
    match level.trim().to_ascii_lowercase().as_str() {
        "lite" => "Respond tersely. Keep grammar and full sentences but drop filler.",
        "full" => "Respond like terse caveman. All technical substance stay exact, only fluff die.",
        "ultra" => "Respond ultra-terse. Maximum compression. Telegraphic.",
        "wenyan-lite" => {
            "Respond semi-classical Chinese. Use concise wenyan phrasing where natural, \
             but fall back to modern Chinese for complex technical terms. \
             Keep technical substance exact."
        }
        "wenyan" => {
            "Respond in Classical Chinese (wenyan). Use classical grammar and vocabulary. \
             Keep technical terms, code, and file paths in original form."
        }
        "wenyan-ultra" => {
            "Respond in ultra-terse Classical Chinese (wenyan). Maximum compression. \
             Abbreviate. Use classical idioms. Technical terms stay exact."
        }
        _ => "Respond like terse caveman. All technical substance stay exact, only fluff die.",
    }
}

/// Inject a caveman prompt into the request body based on its format.
///
/// 9router `rtk/caveman.js` delegates to `injectSystemPrompt(body, format,
/// CAVEMAN_PROMPTS[level])` — here the `rtk-system-inject` crate port via
/// [`crate::core::rtk::system_inject::inject_system_prompt`], with
/// `Format::as_str()` supplying the same format strings the JS `finalFormat`
/// carries. Kiro bodies are now handled by the crate's `conversationState`
/// arm (previously routed to the OpenAI arm, a silent no-op).
///
/// Returns `true` if a modification was made.
pub fn inject_caveman(body: &mut Value, format: &Format, level: &str) -> bool {
    let prompt = get_caveman_prompt(level);
    crate::core::rtk::system_inject::inject_system_prompt(body, format.as_str(), prompt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // -----------------------------------------------------------------------
    // CAVEMAN_LEVELS
    // -----------------------------------------------------------------------

    #[test]
    fn caveman_levels_are_six() {
        assert_eq!(CAVEMAN_LEVELS.len(), 6);
    }

    #[test]
    fn caveman_levels_order() {
        assert_eq!(CAVEMAN_LEVELS[0], "lite");
        assert_eq!(CAVEMAN_LEVELS[1], "full");
        assert_eq!(CAVEMAN_LEVELS[2], "ultra");
        assert_eq!(CAVEMAN_LEVELS[3], "wenyan-lite");
        assert_eq!(CAVEMAN_LEVELS[4], "wenyan");
        assert_eq!(CAVEMAN_LEVELS[5], "wenyan-ultra");
    }

    // -----------------------------------------------------------------------
    // get_caveman_prompt
    // -----------------------------------------------------------------------

    #[test]
    fn prompt_for_lite() {
        let p = get_caveman_prompt("lite");
        assert!(p.contains("tersely"));
        assert!(!p.is_empty());
    }

    #[test]
    fn prompt_for_full() {
        let p = get_caveman_prompt("full");
        assert!(p.contains("caveman"));
    }

    #[test]
    fn prompt_for_ultra() {
        let p = get_caveman_prompt("ultra");
        assert!(p.contains("ultra-terse"));
    }

    #[test]
    fn prompt_for_wenyan_lite() {
        let p = get_caveman_prompt("wenyan-lite");
        assert!(p.contains("wenyan"));
    }

    #[test]
    fn prompt_for_wenyan() {
        let p = get_caveman_prompt("wenyan");
        assert!(p.contains("Classical Chinese"));
    }

    #[test]
    fn prompt_for_wenyan_ultra() {
        let p = get_caveman_prompt("wenyan-ultra");
        assert!(p.contains("ultra-terse"));
        assert!(p.contains("Classical Chinese"));
    }

    #[test]
    fn prompt_for_unknown_level_falls_back_to_full() {
        let p = get_caveman_prompt("unknown");
        assert!(p.contains("caveman"));
    }

    #[test]
    fn prompt_is_case_insensitive() {
        let lite = get_caveman_prompt("LITE");
        let full = get_caveman_prompt("FULL");
        assert!(lite.contains("tersely"));
        assert!(full.contains("caveman"));
    }

    #[test]
    fn prompt_trims_whitespace() {
        let p = get_caveman_prompt("  ultra  ");
        assert!(p.contains("ultra-terse"));
    }

    // -----------------------------------------------------------------------
    // inject_caveman -- Claude
    // -----------------------------------------------------------------------

    #[test]
    fn inject_claude_string_system() {
        let mut body = json!({
            "system": "You are Claude.",
            "messages": [{"role": "user", "content": "hi"}]
        });
        assert!(inject_caveman(&mut body, &Format::Claude, "lite"));
        let sys = body["system"].as_str().unwrap();
        assert!(sys.starts_with("You are Claude."));
        assert!(sys.contains("Respond terse"));
    }

    #[test]
    fn inject_claude_block_system() {
        let mut body = json!({
            "system": [{"type": "text", "text": "You are Claude."}],
            "messages": [{"role": "user", "content": "hi"}]
        });
        assert!(inject_caveman(&mut body, &Format::Claude, "full"));
        let blocks = body["system"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert!(blocks[1]["text"].as_str().unwrap().contains("caveman"));
    }

    #[test]
    fn inject_claude_no_system() {
        let mut body = json!({
            "messages": [{"role": "user", "content": "hi"}]
        });
        assert!(inject_caveman(&mut body, &Format::Claude, "ultra"));
        // INTENTIONAL_CHANGE: 9router injectClaudeSystem assigns the prompt
        // string directly when `system` is absent — it does not create a
        // content-block array (systemInject.js absent/null branch).
        let system = body["system"].as_str().unwrap();
        assert!(system.contains("ultra-terse"));
    }

    #[test]
    fn inject_claude_idempotent() {
        let mut body = json!({
            "system": "You are Claude.\nRespond tersely...",
            "messages": [{"role": "user", "content": "hi"}]
        });
        // First injection with a different prompt should still apply
        let result1 = inject_caveman(&mut body, &Format::Claude, "full");
        assert!(result1);
        // Verify the injection added content
        let text = body["system"].as_str().unwrap();
        assert!(text.contains("caveman"));
    }

    #[test]
    fn inject_claude_block_before_cache_control() {
        let mut body = json!({
            "system": [
                {"type": "text", "text": "prefix"},
                {"type": "text", "text": "cached", "cache_control": {"type": "ephemeral"}}
            ],
            "messages": [{"role": "user", "content": "hi"}]
        });
        assert!(inject_caveman(&mut body, &Format::Claude, "lite"));
        let blocks = body["system"].as_array().unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0]["text"], "prefix");
        // The caveman block is injected before the cache_control block
        assert_eq!(blocks[1]["text"], get_caveman_prompt("lite"));
        assert!(blocks[2].get("cache_control").is_some());
    }

    // -----------------------------------------------------------------------
    // inject_caveman -- Gemini / Vertex
    // -----------------------------------------------------------------------

    #[test]
    fn inject_gemini_flat_system_instruction_parts() {
        let mut body = json!({
            "systemInstruction": {"parts": [{"text": "You are Gemini."}]},
            "contents": [{"parts": [{"text": "hi"}]}]
        });
        assert!(inject_caveman(&mut body, &Format::Gemini, "lite"));
        let parts = body["systemInstruction"]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert!(parts[1]["text"].as_str().unwrap().contains("terse"));
    }

    #[test]
    fn inject_gemini_flat_system_instruction_string() {
        let mut body = json!({
            "systemInstruction": "You are Gemini.",
            "contents": [{"parts": [{"text": "hi"}]}]
        });
        assert!(inject_caveman(&mut body, &Format::Gemini, "full"));
        // INTENTIONAL_CHANGE: 9router injectGeminiSystem only appends when
        // `sys.parts` is an array; a bare-string systemInstruction is
        // overwritten with `{parts:[{text:prompt}]}` (systemInject.js).
        let parts = body["systemInstruction"]["parts"].as_array().unwrap();
        assert_eq!(parts[0]["text"], get_caveman_prompt("full"));
    }

    #[test]
    fn inject_gemini_no_system_instruction() {
        let mut body = json!({
            "contents": [{"parts": [{"text": "hi"}]}]
        });
        assert!(inject_caveman(&mut body, &Format::Gemini, "ultra"));
        let parts = body["systemInstruction"]["parts"].as_array().unwrap();
        assert!(parts[0]["text"].as_str().unwrap().contains("ultra-terse"));
    }

    #[test]
    fn inject_vertex() {
        let mut body = json!({
            "systemInstruction": {"parts": [{"text": "Vertex rules."}]},
            "contents": [{"parts": [{"text": "hi"}]}]
        });
        assert!(inject_caveman(&mut body, &Format::Vertex, "lite"));
        let parts = body["systemInstruction"]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
    }

    // -----------------------------------------------------------------------
    // inject_caveman -- OpenAI / Cursor / Kiro / Ollama
    // -----------------------------------------------------------------------

    #[test]
    fn inject_openai_existing_system() {
        let mut body = json!({
            "messages": [
                {"role": "system", "content": "You are helpful."},
                {"role": "user", "content": "hi"}
            ]
        });
        assert!(inject_caveman(&mut body, &Format::OpenAi, "lite"));
        let sys = body["messages"][0]["content"].as_str().unwrap();
        assert!(sys.contains("terse"));
    }

    #[test]
    fn inject_openai_no_system() {
        let mut body = json!({
            "messages": [
                {"role": "user", "content": "hi"}
            ]
        });
        assert!(inject_caveman(&mut body, &Format::OpenAi, "full"));
        assert_eq!(body["messages"][0]["role"], "system");
        assert!(body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("caveman"));
    }

    #[test]
    fn inject_openai_empty_messages() {
        let mut body = json!({"messages": []});
        assert!(inject_caveman(&mut body, &Format::OpenAi, "ultra"));
        assert_eq!(body["messages"][0]["content"], get_caveman_prompt("ultra"));
    }

    #[test]
    fn inject_openai_no_messages_field() {
        let mut body = json!({});
        // INTENTIONAL_CHANGE: injectSystemPrompt never creates a `messages`
        // array — with no instructions/messages/input key the injection is a
        // no-op (the old hand-port fabricated one).
        assert!(!inject_caveman(&mut body, &Format::OpenAi, "lite"));
        assert!(body.get("messages").is_none());
    }

    #[test]
    fn inject_openai_cursor_format() {
        let mut body = json!({
            "messages": [{"role": "user", "content": "hi"}]
        });
        assert!(inject_caveman(&mut body, &Format::Cursor, "full"));
        assert_eq!(body["messages"][0]["role"], "system");
    }

    #[test]
    fn inject_openai_kiro_format() {
        // Format::Kiro selects the crate's `conversationState` arm
        // (9router injectSystemPrompt format="kiro") — an OpenAI-shaped body
        // carries no conversationState, so the injection is a no-op.
        let mut body = json!({
            "messages": [{"role": "user", "content": "hi"}]
        });
        assert!(!inject_caveman(&mut body, &Format::Kiro, "ultra"));
        assert_eq!(body["messages"][0]["role"], "user");

        // A real Kiro wire body does get the prompt appended to the first
        // user turn's content.
        let mut kiro = json!({
            "conversationState": {
                "history": [{"userInputMessage": {"content": "hi"}}],
                "currentMessage": {}
            }
        });
        assert!(inject_caveman(&mut kiro, &Format::Kiro, "ultra"));
        let content = kiro["conversationState"]["history"][0]["userInputMessage"]["content"]
            .as_str()
            .unwrap();
        assert!(content.contains("hi"));
        assert!(content.contains("ultra-terse"));
    }

    #[test]
    fn inject_openai_ollama_format() {
        let mut body = json!({
            "messages": [{"role": "user", "content": "hi"}]
        });
        assert!(inject_caveman(&mut body, &Format::Ollama, "lite"));
        assert_eq!(body["messages"][0]["role"], "system");
    }

    #[test]
    fn inject_openai_developer_role() {
        let mut body = json!({
            "messages": [
                {"role": "developer", "content": "You are helpful."},
                {"role": "user", "content": "hi"}
            ]
        });
        assert!(inject_caveman(&mut body, &Format::OpenAi, "full"));
        let content = body["messages"][0]["content"].as_str().unwrap();
        assert!(content.contains("caveman"));
    }

    #[test]
    fn inject_openai_array_content() {
        let mut body = json!({
            "messages": [
                {
                    "role": "system",
                    "content": [{"type": "input_text", "text": "base rules"}]
                },
                {"role": "user", "content": "hi"}
            ]
        });
        assert!(inject_caveman(&mut body, &Format::OpenAi, "lite"));
        let parts = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1]["type"], "text");
        assert!(parts[1]["text"].as_str().unwrap().contains("terse"));
    }

    // -----------------------------------------------------------------------
    // inject_caveman -- Responses / Codex
    // -----------------------------------------------------------------------

    #[test]
    fn inject_responses_string_instructions() {
        // INTENTIONAL_CHANGE: a string `input` is not an inject target —
        // injectSystemPrompt only creates `instructions` when the key already
        // holds a string, and only walks array `input` items. With neither
        // present the injection is a no-op (the old hand-port fabricated an
        // `instructions` field).
        let mut body = json!({
            "input": "hello"
        });
        assert!(!inject_caveman(&mut body, &Format::OpenAiResponses, "lite"));
        assert!(body.get("instructions").is_none());
    }

    #[test]
    fn inject_responses_existing_instructions() {
        let mut body = json!({
            "instructions": "Be helpful.",
            "input": "hello"
        });
        assert!(inject_caveman(&mut body, &Format::OpenAiResponses, "full"));
        let instr = body["instructions"].as_str().unwrap();
        assert!(instr.starts_with("Be helpful."));
        assert!(instr.contains("caveman"));
    }

    #[test]
    fn inject_codex() {
        let mut body = json!({
            "instructions": "Code rules.",
            "input": "write code"
        });
        assert!(inject_caveman(&mut body, &Format::Codex, "ultra"));
        let instr = body["instructions"].as_str().unwrap();
        assert!(instr.contains("ultra-terse"));
    }

    #[test]
    fn inject_responses_idempotent() {
        let prompt = get_caveman_prompt("lite");
        let mut body = json!({
            // Idempotency is segment-exact on the "\n\n" separator
            // (hasPrompt splits on SEP), not substring `contains`.
            "instructions": format!("Be helpful.\n\n{}", prompt),
            "input": "hello"
        });
        let result = inject_caveman(&mut body, &Format::OpenAiResponses, "lite");
        assert!(!result);
    }

    // -----------------------------------------------------------------------
    // inject_caveman -- Antigravity
    // -----------------------------------------------------------------------

    #[test]
    fn inject_antigravity_via_request() {
        let mut body = json!({
            "request": {
                "systemInstruction": {"parts": [{"text": "Base rules."}]},
                "contents": [{"parts": [{"text": "hi"}]}]
            }
        });
        assert!(inject_caveman(&mut body, &Format::Antigravity, "lite"));
        let parts = body["request"]["systemInstruction"]["parts"]
            .as_array()
            .unwrap();
        assert_eq!(parts.len(), 2);
    }

    #[test]
    fn inject_antigravity_no_request() {
        let mut body = json!({
            "systemInstruction": {"parts": [{"text": "Base."}]}
        });
        assert!(inject_caveman(&mut body, &Format::Antigravity, "full"));
        let parts = body["systemInstruction"]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
    }

    // -----------------------------------------------------------------------
    // Edge cases
    // -----------------------------------------------------------------------

    #[test]
    fn inject_empty_body() {
        let mut body = json!({});
        // INTENTIONAL_CHANGE: no messages/instructions/input key → no-op;
        // injectSystemPrompt never fabricates a messages array.
        assert!(!inject_caveman(&mut body, &Format::OpenAi, "ultra"));
        assert!(body.get("messages").is_none());
    }

    #[test]
    fn inject_non_object_body() {
        let mut body = Value::Array(vec![]);
        assert!(!inject_caveman(&mut body, &Format::OpenAi, "lite"));
    }

    #[test]
    fn inject_wenyan_levels() {
        for level in &["wenyan-lite", "wenyan", "wenyan-ultra"] {
            let mut body = json!({
                "messages": [{"role": "system", "content": "Rules."}]
            });
            assert!(
                inject_caveman(&mut body, &Format::OpenAi, level),
                "should inject {level}"
            );
            let content = body["messages"][0]["content"].as_str().unwrap();
            assert!(content.contains("wenyan") || content.contains("Classical Chinese"));
        }
    }

    #[test]
    fn inject_responses_instructions_array() {
        // INTENTIONAL_CHANGE: only a *string* `instructions` is an inject
        // target in 9router — an array falls through to the messages/input
        // arms, and a string `input` is untouched, so this is a no-op.
        let mut body = json!({
            "instructions": ["Be helpful."],
            "input": "hello"
        });
        assert!(!inject_caveman(&mut body, &Format::OpenAiResponses, "full"));
        assert_eq!(body["instructions"], json!(["Be helpful."]));
    }

    #[test]
    fn inject_responses_instructions_invalid_type() {
        // INTENTIONAL_CHANGE: non-string `instructions` is skipped by
        // injectSystemPrompt (typeof check), and string `input` is untouched.
        let mut body = json!({
            "instructions": 42,
            "input": "hello"
        });
        assert!(!inject_caveman(&mut body, &Format::OpenAiResponses, "lite"));
        assert_eq!(body["instructions"], json!(42));
    }
}
