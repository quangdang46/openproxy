//! JS bindings for `open-sse/utils/cursorProtobuf.js` — the pure codec slice.
//! Request builders that call uuidv4/gzip/env stay JS-side.
//!
//! Preserved verbatim from the rust-anything scaffold for the
//! `napi-compat` transition feature — do not extend; scheduled for
//! deletion with the feature (see `Cargo.toml`).

#![allow(dead_code)]

use napi_derive::napi;
use serde_json::Value;

use crate::port;

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

#[allow(dead_code)]
fn run<T>(f: impl FnOnce() -> Result<T, String>) -> napi::Result<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(result) => result.map_err(napi::Error::from_reason),
        Err(payload) => Err(napi::Error::from_reason(format!(
            "Rust panic: {}",
            panic_message(&*payload)
        ))),
    }
}

fn parse_arg(s: &str) -> Result<Value, String> {
    crate::js::from_json(s)
}

macro_rules! json_fn0 {
    ($rust:ident, $js:literal) => {
        #[napi(js_name = $js)]
        pub fn $rust() -> napi::Result<String> {
            run(move || {
                let out = port::$rust()?;
                crate::js::to_json(&out)
            })
        }
    };
}

macro_rules! json_fn1 {
    ($rust:ident, $js:literal) => {
        #[napi(js_name = $js)]
        pub fn $rust(a0: String) -> napi::Result<String> {
            run(move || {
                let out = port::$rust(&parse_arg(&a0)?)?;
                crate::js::to_json(&out)
            })
        }
    };
}

macro_rules! json_fn2 {
    ($rust:ident, $js:literal) => {
        #[napi(js_name = $js)]
        pub fn $rust(a0: String, a1: String) -> napi::Result<String> {
            run(move || {
                let out = port::$rust(&parse_arg(&a0)?, &parse_arg(&a1)?)?;
                crate::js::to_json(&out)
            })
        }
    };
}

macro_rules! json_fn3 {
    ($rust:ident, $js:literal) => {
        #[napi(js_name = $js)]
        pub fn $rust(a0: String, a1: String, a2: String) -> napi::Result<String> {
            run(move || {
                let out = port::$rust(&parse_arg(&a0)?, &parse_arg(&a1)?, &parse_arg(&a2)?)?;
                crate::js::to_json(&out)
            })
        }
    };
}

macro_rules! json_fn8 {
    ($rust:ident, $js:literal) => {
        #[napi(js_name = $js)]
        #[allow(clippy::too_many_arguments)]
        pub fn $rust(
            a0: String,
            a1: String,
            a2: String,
            a3: String,
            a4: String,
            a5: String,
            a6: String,
            a7: String,
        ) -> napi::Result<String> {
            run(move || {
                let out = port::$rust(
                    &parse_arg(&a0)?,
                    &parse_arg(&a1)?,
                    &parse_arg(&a2)?,
                    &parse_arg(&a3)?,
                    &parse_arg(&a4)?,
                    &parse_arg(&a5)?,
                    &parse_arg(&a6)?,
                    &parse_arg(&a7)?,
                )?;
                crate::js::to_json(&out)
            })
        }
    };
}

json_fn1!(encode_varint, "encodeVarint");
json_fn3!(encode_field, "encodeField");
json_fn2!(decode_varint, "decodeVarint");
json_fn2!(decode_field, "decodeField");
json_fn1!(decode_message, "decodeMessage");
json_fn8!(encode_message, "encodeMessage");
json_fn1!(encode_instruction, "encodeInstruction");
json_fn1!(encode_model, "encodeModel");
json_fn0!(encode_cursor_setting, "encodeCursorSetting");
json_fn3!(encode_message_id, "encodeMessageId");
json_fn1!(encode_mcp_tool, "encodeMcpTool");
json_fn1!(encode_tool_result, "encodeToolResult");
json_fn1!(build_tool_result_request, "buildToolResultRequest");
json_fn1!(extract_text_from_response, "extractTextFromResponse");
json_fn1!(encode_agent_value, "encodeAgentValue");
json_fn1!(decode_agent_value, "decodeAgentValue");
json_fn1!(encode_mcp_tool_definition, "encodeMcpToolDefinition");
json_fn1!(encode_mcp_tools, "encodeMcpTools");
json_fn1!(decode_mcp_args, "decodeMcpArgs");
json_fn1!(
    encode_mcp_result_success,
    "encodeMcpResultSuccess"
);
json_fn1!(encode_mcp_result_error, "encodeMcpResultError");
json_fn1!(
    encode_mcp_result_tool_not_found,
    "encodeMcpResultToolNotFound"
);
