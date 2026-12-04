//! Adapter over the `cursor-protobuf` crate — the rust-anything port of
//! `open-sse/utils/cursorProtobuf.js` verified against 1688 recorded oracle
//! cases (`rust/cursor-protobuf`). The crate's `port::*` functions speak
//! `serde_json::Value` with `$bytes` markers (Uint8Array/Buffer) rather than
//! `Vec<u8>`; these wrappers keep the byte-slice call convention the cursor
//! executor already uses.
//!
//! Typed top-level API (returns `Vec<u8>` directly): `encodeMessageId`,
//! `encodeModel`, `encodeInstruction`, `encodeCursorSetting`.
//!
//! Still on `port::*` (typed API not yet converted — arbitrary-JSON tool
//! payloads, see `rust/cursor-protobuf/src/lib.rs`): `encodeMessage` and
//! `encodeMcpTool` (reached through `encodeMessage` field 18). The crate's
//! `napi-compat` feature stays enabled in `Cargo.toml` for these two call
//! sites only.
//!
//! NOT delegated — kept hand-rolled in `executor/cursor.rs`:
//! - `wrapConnectRPCFrame`/`parseConnectRPCFrame` and `encodeMetadata` are
//!   js_only upstream (zlib paths, process.platform/arch/version/cwd + Date).
//! - `encodeRequest`/`buildChatRequest` orchestration stays local: it mixes
//!   uuidv4-per-message generation with field ordering the crate does not
//!   model (the crate has no request-level builder).
//! - The agent.v1 (`AgentService/Run`) builders are openproxy-specific shapes
//!   with no crate counterpart.
//! - Response-side decoding (`decodeMessage`/`decodeField`/`decodeVarint`)
//!   stays local: the crate returns a JS-Map-shaped `Value` (`$map` of
//!   `{wireType, value}` entries), not the executor's
//!   `HashMap<u32, Vec<Vec<u8>>>` byte-map contract that `catalog.rs` and
//!   `extract_from_response` consume (varints as LE-u32 bytes). Its error
//!   semantics also differ — JS slice-clamps truncated LEN fields where the
//!   executor hard-errors — so swapping decoders would change malformed-frame
//!   behavior, not just the representation.

use serde_json::Value;

/// Extract the raw bytes from a `$bytes` result marker. Every encoder in
/// the delegated set returns `bytes_marker(...)`; anything else yields an
/// empty buffer (the JS original would have produced a Uint8Array either
/// way — there is no non-bytes success shape).
fn result_bytes(value: &Value) -> Vec<u8> {
    value
        .get("$bytes")
        .and_then(Value::as_array)
        .map(|bytes| {
            bytes
                .iter()
                .filter_map(Value::as_u64)
                .map(|b| b as u8)
                .collect()
        })
        .unwrap_or_default()
}

/// `encodeMessage(content, role, messageId, chatModeEnum, isLast, hasTools,
/// toolResults, serverBubbleId)` → ConversationMessage bytes.
///
/// `chatModeEnum` is ignored by the JS original (`_chat_modeEnum`) and
/// `serverBubbleId` is never set on the chat path, so both cross as `Null`.
/// `toolResults` elements keep their client JSON shape — the crate applies
/// the JS `toolResult.tool_name || toolResult.name || ""` etc. fallbacks
/// itself.
pub fn encode_message(
    content: &str,
    role: u32,
    message_id: &str,
    is_last: bool,
    has_tools: bool,
    tool_results: &[Value],
) -> Result<Vec<u8>, String> {
    let out = cursor_protobuf::port::encode_message(
        &Value::String(content.to_string()),
        &Value::from(role),
        &Value::String(message_id.to_string()),
        &Value::Null,
        &Value::Bool(is_last),
        &Value::Bool(has_tools),
        &Value::Array(tool_results.to_vec()),
        &Value::Null,
    )?;
    Ok(result_bytes(&out))
}

/// `encodeMcpTool(tool)` → MCPTool bytes (field 34 entries).
pub fn encode_mcp_tool(tool: &Value) -> Result<Vec<u8>, String> {
    Ok(result_bytes(&cursor_protobuf::port::encode_mcp_tool(tool)?))
}

/// `encodeMessageId(messageId, role, summaryId)` — the chat path never sets
/// `summaryId`, so it crosses as `None` (field 2 omitted, matching the
/// previous two-argument hand-roll). Typed API: `cursor_protobuf::
/// encode_message_id` returns `Vec<u8>` directly.
pub fn encode_message_id(message_id: &str, role: u32) -> Result<Vec<u8>, String> {
    Ok(cursor_protobuf::encode_message_id(
        message_id,
        role,
        None,
    ))
}

/// `encodeModel(modelName)` → Model bytes. Typed API:
/// `cursor_protobuf::encode_model` returns `Vec<u8>` directly.
pub fn encode_model(model_name: &str) -> Result<Vec<u8>, String> {
    Ok(cursor_protobuf::encode_model(model_name))
}

/// `encodeInstruction(text)` → Instruction bytes (empty for falsy text).
/// Typed API: `cursor_protobuf::encode_instruction` returns `Vec<u8>`
/// directly.
pub fn encode_instruction(text: &str) -> Result<Vec<u8>, String> {
    Ok(cursor_protobuf::encode_instruction(text))
}

/// `encodeCursorSetting()` → fixed CursorSetting bytes. Typed API:
/// `cursor_protobuf::encode_cursor_setting` returns `Vec<u8>` directly.
pub fn encode_cursor_setting() -> Result<Vec<u8>, String> {
    Ok(cursor_protobuf::encode_cursor_setting())
}
