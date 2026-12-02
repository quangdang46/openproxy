//! OpenAI chat.completion → Claude `message` collapse.
//!
//! Port of 9router `open-sse/translator/concerns/claudeMessage.js` +
//! `concerns/finishReason.js` (`fromOpenAIFinish`, claude direction).
//!
//! Used by the forced SSE→JSON path: when a provider streams but the client
//! asked for JSON and speaks the Claude Messages format (`/v1/messages`), the
//! collapsed `chat.completion` must be re-rendered as a Claude `message`
//! object (text/thinking/tool_use blocks, `stop_reason`, `usage`) — a
//! `choices[]` body is unparseable for that client.
//!
//! The conversion itself delegates to the `translator-concerns` crate — the
//! rust-anything port of `open-sse/translator/concerns/` verified against
//! 6867 recorded oracle cases — via
//! [`translator_concerns::port::open_ai_completion_to_claude_message`]. The
//! `msg_<now>`/`toolu_<now>_<i>` id fallbacks stay nondeterministic, exactly
//! like the JS `Date.now()` originals.

use serde_json::Value;

/// Convert an OpenAI chat.completion JSON body into the Claude Messages API
/// shape (9router `openAICompletionToClaudeMessage`, claudeMessage.js:15-53).
///
/// Returns the body unchanged when it has no `choices[0]` (upstream guard at
/// claudeMessage.js:16), matching the JS early return. `Err` carries the JS
/// error message for inputs the original would have thrown on (e.g. a
/// `tool_calls` entry that is `null` — `tc.function` throws in JS).
pub fn openai_completion_to_claude_message(response_body: &Value) -> Result<Value, String> {
    translator_concerns::port::open_ai_completion_to_claude_message(response_body.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn completion(content: &str, finish: &str) -> Value {
        json!({
            "id": "chatcmpl-abc123",
            "object": "chat.completion",
            "created": 1712345678,
            "model": "claude-sonnet-4-6",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": content },
                "finish_reason": finish,
            }],
            "usage": { "prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18 },
        })
    }

    #[test]
    fn text_completion_becomes_claude_message() {
        let result = openai_completion_to_claude_message(&completion("Hello", "stop")).unwrap();
        assert_eq!(result["type"], "message");
        assert_eq!(result["role"], "assistant");
        assert_eq!(result["model"], "claude-sonnet-4-6");
        // chatcmpl- prefix stripped, NOT re-prefixed with msg_ (upstream quirk).
        assert_eq!(result["id"], "abc123");
        assert_eq!(result["stop_reason"], "end_turn");
        assert_eq!(result["stop_sequence"], Value::Null);
        assert_eq!(
            result["content"],
            json!([{ "type": "text", "text": "Hello" }])
        );
        assert_eq!(result["usage"]["input_tokens"], 11);
        assert_eq!(result["usage"]["output_tokens"], 7);
        assert!(result.get("choices").is_none());
        assert!(result.get("object").is_none());
    }

    #[test]
    fn reasoning_becomes_thinking_block_first() {
        let mut body = completion("answer", "stop");
        body["choices"][0]["message"]["reasoning_content"] = json!("let me think");
        let result = openai_completion_to_claude_message(&body).unwrap();
        assert_eq!(
            result["content"],
            json!([
                { "type": "thinking", "thinking": "let me think" },
                { "type": "text", "text": "answer" },
            ])
        );
    }

    #[test]
    fn tool_calls_become_tool_use_blocks() {
        let mut body = completion("", "tool_calls");
        body["choices"][0]["message"]["content"] = Value::Null;
        body["choices"][0]["message"]["tool_calls"] = json!([{
            "id": "call_1",
            "type": "function",
            "function": { "name": "get_weather", "arguments": "{\"location\":\"SF\"}" },
        }]);
        let result = openai_completion_to_claude_message(&body).unwrap();
        assert_eq!(result["stop_reason"], "tool_use");
        assert_eq!(
            result["content"],
            json!([{
                "type": "tool_use",
                "id": "call_1",
                "name": "get_weather",
                "input": { "location": "SF" },
            }])
        );
    }

    #[test]
    fn invalid_tool_arguments_parse_to_empty_object() {
        let mut body = completion("", "tool_calls");
        body["choices"][0]["message"]["content"] = Value::Null;
        body["choices"][0]["message"]["tool_calls"] = json!([{
            "function": { "name": "f", "arguments": "{not json" },
        }]);
        let result = openai_completion_to_claude_message(&body).unwrap();
        assert_eq!(result["content"][0]["input"], json!({}));
        // Missing id falls back to toolu_<ts>_<block index>.
        assert!(result["content"][0]["id"]
            .as_str()
            .unwrap()
            .starts_with("toolu_"));
    }

    #[test]
    fn finish_reason_mapping_matches_upstream() {
        for (finish, stop) in [
            ("stop", "end_turn"),
            ("length", "max_tokens"),
            ("tool_calls", "tool_use"),
            ("content_filter", "refusal"),
            ("anything_else", "end_turn"),
        ] {
            let body = completion("x", finish);
            assert_eq!(
                openai_completion_to_claude_message(&body).unwrap()["stop_reason"],
                stop,
                "finish_reason={finish}"
            );
        }
        // Missing finish_reason also defaults to end_turn (JS `default` arm).
        let mut body = completion("x", "stop");
        body["choices"][0]
            .as_object_mut()
            .unwrap()
            .remove("finish_reason");
        assert_eq!(
            openai_completion_to_claude_message(&body).unwrap()["stop_reason"],
            "end_turn"
        );
    }

    #[test]
    fn empty_content_gets_empty_text_block() {
        let result = openai_completion_to_claude_message(&completion("", "stop")).unwrap();
        assert_eq!(result["content"], json!([{ "type": "text", "text": "" }]));
    }

    #[test]
    fn body_without_choices_passes_through_unchanged() {
        let body = json!({ "error": "upstream failed" });
        assert_eq!(
            openai_completion_to_claude_message(&body).unwrap(),
            body
        );
    }

    #[test]
    fn zero_prompt_tokens_falls_through_to_input_tokens() {
        // JS `usage.prompt_tokens || usage.input_tokens || 0`: 0 is falsy.
        let mut body = completion("x", "stop");
        body["usage"] = json!({ "prompt_tokens": 0, "input_tokens": 42, "completion_tokens": 0, "output_tokens": 9 });
        let result = openai_completion_to_claude_message(&body).unwrap();
        assert_eq!(result["usage"]["input_tokens"], 42);
        assert_eq!(result["usage"]["output_tokens"], 9);
    }
}
