#![forbid(unsafe_code)]

//! Shared OpenAI chat-completion domain types.
//!
//! Home for the `Chunk` / `Usage` / `ToolCall` / `Message` / `FinishReason`
//! shapes called for by `docs/migration/real-crate-migration.md` §2.3, so
//! the per-module `rust/*` crates (response translators, stream helpers,
//! usage tracking) stop inventing their own. Field sets are deliberately
//! minimal — only members actually read or written by the 9router
//! `open-sse` ports (`rust/*/src/port.rs`) and their JS callers:
//!
//! - [`Chunk`]: `chat.completion.chunk` — `id`, `object`, `created`,
//!   `model`, `choices`, `usage` (the last two are the only members the
//!   ports consume; `object` is the constant [`CHAT_COMPLETION_CHUNK`]).
//! - [`Choice`]: `index`, `delta` (streaming) / `message` (non-streaming),
//!   `finish_reason`.
//! - [`Delta`]: the streaming delta — `role`, `content`, `refusal`,
//!   `reasoning`, `reasoning_content`, `tool_calls`.
//! - [`Message`]: non-streaming / request message — `role`, `content`,
//!   `name`, `tool_call_id`, `tool_calls`, `refusal`.
//! - [`ToolCall`]: `index` (streaming deltas), `id`, `type`, `function`
//!   `{name, arguments}`.
//! - [`Usage`]: token counters across the OpenAI chat (`prompt_tokens`/
//!   `completion_tokens`/`total_tokens`) and Responses (`input_tokens`/
//!   `output_tokens`) shapes, plus the detail sub-objects and the
//!   Anthropic-style cache counters the usage ports canonicalize
//!   (`cached_tokens`, `cache_read_input_tokens`,
//!   `cache_creation_input_tokens`).
//!
//! Every struct carries `#[serde(flatten)] extra` for provider-specific
//! members the typed surface does not name, so a round-trip never drops
//! unknown keys. Optional fields skip serialization when `None`, matching
//! the JS convention of omitting `undefined` members.
//!
//! Deliberate looseness (documented `INTENTIONAL_CHANGE` candidates for
//! consumers):
//! - [`Delta::content`] and [`Message::content`] are `serde_json::Value`,
//!   not `String` — providers emit both plain strings and content-part
//!   arrays, and the ports treat content opaquely.
//! - [`ToolCallFunction::arguments`] is `Option<String>` (the OpenAI wire
//!   form: a JSON-encoded string, possibly a partial fragment in streams).
//!   A non-string `arguments` member fails deserialization.
//! - [`Chunk::created`] is `Option<i64>` (unix seconds); fractional
//!   timestamps are unrepresentable.
//! - `extra` maps are `serde_json::Map`; with the `preserve_order` feature
//!   they keep wire order, without it they sort keys.
//! - JSON `null` on any optional member deserializes as `None` and is
//!   omitted on reserialize — serde's `Option` semantics. `content:
//!   null` and an absent `content` are indistinguishable (the JS ports
//!   likewise treat them interchangeably).
//!

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `object` member of a streaming chat-completion chunk.
pub const CHAT_COMPLETION_CHUNK: &str = "chat.completion.chunk";

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FinishReason(pub String);

impl FinishReason {
    pub const STOP: &'static str = "stop";
    pub const LENGTH: &'static str = "length";
    pub const TOOL_CALLS: &'static str = "tool_calls";
    pub const CONTENT_FILTER: &'static str = "content_filter";
    pub const FUNCTION_CALL: &'static str = "function_call";

    /// The canonical `"stop"` reason.
    pub fn stop() -> Self {
        Self(Self::STOP.to_string())
    }

    /// Wrap an arbitrary provider finish-reason string.
    pub fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }

    /// The reason as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for FinishReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for FinishReason {
    fn from(s: &str) -> Self {
        Self(s.to_string())
    }
}

impl From<String> for FinishReason {
    fn from(s: String) -> Self {
        Self(s)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens_details: Option<UsageDetails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_tokens_details: Option<UsageDetails>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolCallFunction {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<ToolCallFunction>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Delta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Message {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<Delta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<FinishReason>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Chunk {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub choices: Vec<Choice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(default, flatten)]
    pub extra: Map<String, Value>,
}
