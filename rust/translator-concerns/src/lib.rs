//! Typed API for `open-sse/translator/concerns/` — see [`api`] for the
//! supported Rust surface. `port` is the pure-Rust port engine it delegates
//! to and stays compiled unconditionally (six sibling crates consume
//! `concerns_rs::port` directly).
//!
//! The `napi-compat` feature keeps the rust-anything JS↔Rust scaffold
//! (`js`/`utf16`/`wire` + the `#[napi]` bridge below) so `index.cjs` keeps
//! working during the transition (GOAL.md directive 4). Sunset: delete the
//! feature, `src/{js,utf16,wire}.rs`, `index.cjs` once the JS concerns
//! wrappers are retired.

pub mod api;
pub mod js;
pub mod port;
#[cfg(feature = "napi-compat")]
pub mod wire;

#[allow(unused_imports)]
use serde_json::Value;
pub mod utf16;

pub use api::*;

// ---- transition-only NAPI bridge (feature `napi-compat`) --------------------
//
// Everything below is the rust-anything JS↔Rust scaffold kept ONLY so
// `index.cjs` / the JS adapter keep working during the transition
// (GOAL.md directive 4). Pure-Rust consumers (other crates' `port` modules)
// depend on this crate without the feature and never link the napi layer —
// that also avoids the shared `rustAnythingWireInit` export collision when
// several crates are compiled into one cdylib.

#[cfg(feature = "napi-compat")]
mod napi_bridge {
    use napi_derive::napi;

    use crate::{port, wire};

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

    /// `toOpenAIFinish`.
    #[napi(js_name = "toOpenAIFinish")]
    pub fn to_open_ai_finish(reason: String, format: String) -> napi::Result<String> {
        run(move || {
            let reason = crate::js::from_json(&reason)?;
            let format = crate::js::from_json(&format)?;
            let out = port::to_open_ai_finish(reason, format)?;
            crate::js::to_json(&out)
        })
    }

    /// `fromOpenAIFinish`.
    #[napi(js_name = "fromOpenAIFinish")]
    pub fn from_open_ai_finish(reason: String, format: String) -> napi::Result<String> {
        run(move || {
            let reason = crate::js::from_json(&reason)?;
            let format = crate::js::from_json(&format)?;
            let out = port::from_open_ai_finish(reason, format)?;
            crate::js::to_json(&out)
        })
    }

    /// `encodeDataUri`.
    #[napi(js_name = "encodeDataUri")]
    pub fn encode_data_uri(mime_type: String, base64: String) -> napi::Result<String> {
        run(move || {
            let mime_type = crate::js::from_json(&mime_type)?;
            let base64 = crate::js::from_json(&base64)?;
            let out = port::encode_data_uri(mime_type, base64)?;
            crate::js::to_json(&out)
        })
    }

    /// `parseDataUri`.
    #[napi(js_name = "parseDataUri")]
    pub fn parse_data_uri(url: String) -> napi::Result<String> {
        run(move || {
            let url = crate::js::from_json(&url)?;
            let out = port::parse_data_uri(url)?;
            crate::js::to_json(&out)
        })
    }

    /// `safeParseJSON`.
    #[napi(js_name = "safeParseJSON")]
    pub fn safe_parse_json(str: String, fallback: String) -> napi::Result<String> {
        run(move || {
            let str = crate::js::from_json(&str)?;
            let fallback = crate::js::from_json(&fallback)?;
            let out = port::safe_parse_json(str, fallback)?;
            crate::js::to_json(&out)
        })
    }

    /// `reasoningDelta`.
    #[napi(js_name = "reasoningDelta")]
    pub fn reasoning_delta(text: String, with_role: Option<bool>) -> napi::Result<String> {
        run(move || {
            let text = crate::js::from_json(&text)?;
            let out = port::reasoning_delta(text, with_role)?;
            crate::js::to_json(&out)
        })
    }

    /// `liftReasoningAliases`.
    #[napi(js_name = "liftReasoningAliases")]
    pub fn lift_reasoning_aliases(delta: String) -> napi::Result<String> {
        run(move || {
            let delta = crate::js::from_json(&delta)?;
            let out = port::lift_reasoning_aliases(delta)?;
            crate::js::to_json(&out)
        })
    }

    /// `extractReasoningText`.
    #[napi(js_name = "extractReasoningText")]
    pub fn extract_reasoning_text(delta: String) -> napi::Result<String> {
        run(move || {
            let delta = crate::js::from_json(&delta)?;
            let out = port::extract_reasoning_text(delta)?;
            crate::js::to_json(&out)
        })
    }

    /// `effortToBudget`.
    #[napi(js_name = "effortToBudget")]
    pub fn effort_to_budget(effort: String) -> napi::Result<String> {
        run(move || {
            let effort = crate::js::from_json(&effort)?;
            let out = port::effort_to_budget(effort)?;
            crate::js::to_json(&out)
        })
    }

    /// `effortToThinkingLevel`.
    #[napi(js_name = "effortToThinkingLevel")]
    pub fn effort_to_thinking_level(effort: String) -> napi::Result<String> {
        run(move || {
            let effort = crate::js::from_json(&effort)?;
            let out = port::effort_to_thinking_level(effort)?;
            crate::js::to_json(&out)
        })
    }

    /// `budgetToLevel`.
    #[napi(js_name = "budgetToLevel")]
    pub fn budget_to_level(budget: String) -> napi::Result<String> {
        run(move || {
            let budget = crate::js::from_json(&budget)?;
            let out = port::budget_to_level(budget)?;
            crate::js::to_json(&out)
        })
    }

    /// `budgetToEffort`.
    #[napi(js_name = "budgetToEffort")]
    pub fn budget_to_effort(budget: String) -> napi::Result<String> {
        run(move || {
            let budget = crate::js::from_json(&budget)?;
            let out = port::budget_to_effort(budget)?;
            crate::js::to_json(&out)
        })
    }

    /// `stripThinkingSuffix`.
    #[napi(js_name = "stripThinkingSuffix")]
    pub fn strip_thinking_suffix(model: String) -> napi::Result<String> {
        run(move || {
            let model = crate::js::from_json(&model)?;
            let out = port::strip_thinking_suffix(model)?;
            crate::js::to_json(&out)
        })
    }

    /// `parseSuffix`.
    #[napi(js_name = "parseSuffix")]
    pub fn parse_suffix(model: String) -> napi::Result<String> {
        run(move || {
            let model = crate::js::from_json(&model)?;
            let out = port::parse_suffix(model)?;
            crate::js::to_json(&out)
        })
    }

    /// `extractThinking`.
    #[napi(js_name = "extractThinking")]
    pub fn extract_thinking(body: String) -> napi::Result<String> {
        run(move || {
            let body = crate::js::from_json(&body)?;
            let out = port::extract_thinking(body)?;
            crate::js::to_json(&out)
        })
    }

    /// `captureThinking`.
    #[napi(js_name = "captureThinking")]
    pub fn capture_thinking(body: String) -> napi::Result<String> {
        run(move || {
            let body = crate::js::from_json(&body)?;
            let out = port::capture_thinking(body)?;
            crate::js::to_json(&out)
        })
    }

    /// `generateToolCallId`.
    #[napi(js_name = "generateToolCallId")]
    pub fn generate_tool_call_id(
        msg_index: Option<f64>,
        tc_index: Option<f64>,
        tool_name: Option<String>,
    ) -> napi::Result<String> {
        run(move || {
            let out = port::generate_tool_call_id(msg_index, tc_index, tool_name)?;
            crate::js::to_json(&out)
        })
    }

    /// `getToolCallIds`.
    #[napi(js_name = "getToolCallIds")]
    pub fn get_tool_call_ids(msg: String) -> napi::Result<String> {
        run(move || {
            let msg = crate::js::from_json(&msg)?;
            let out = port::get_tool_call_ids(msg)?;
            crate::js::to_json(&out)
        })
    }

    /// `hasToolResults`.
    #[napi(js_name = "hasToolResults")]
    pub fn has_tool_results(msg: String, tool_call_ids: String) -> napi::Result<String> {
        run(move || {
            let msg = crate::js::from_json(&msg)?;
            let tool_call_ids = crate::js::from_json(&tool_call_ids)?;
            let out = port::has_tool_results(msg, tool_call_ids)?;
            crate::js::to_json(&out)
        })
    }

    /// `defaultClaudeToolType`.
    #[napi(js_name = "defaultClaudeToolType")]
    pub fn default_claude_tool_type(tools: String) -> napi::Result<String> {
        run(move || {
            let tools = crate::js::from_json(&tools)?;
            let out = port::default_claude_tool_type(tools)?;
            crate::js::to_json(&out)
        })
    }

    /// `shouldDefaultClaudeToolType`.
    #[napi(js_name = "shouldDefaultClaudeToolType")]
    pub fn should_default_claude_tool_type(
        provider: String,
        final_format: String,
        tools: String,
        providers: String,
    ) -> napi::Result<String> {
        run(move || {
            let provider = crate::js::from_json(&provider)?;
            let final_format = crate::js::from_json(&final_format)?;
            let tools = crate::js::from_json(&tools)?;
            let providers = crate::js::from_json(&providers)?;
            let out =
                port::should_default_claude_tool_type(provider, final_format, tools, providers)?;
            crate::js::to_json(&out)
        })
    }

    /// `buildUsage`.
    #[napi(js_name = "buildUsage")]
    pub fn build_usage(arg0: String) -> napi::Result<String> {
        run(move || {
            let arg0 = crate::js::from_json(&arg0)?;
            let out = port::build_usage(arg0)?;
            crate::js::to_json(&out)
        })
    }

    /// `toOpenAIUsage`.
    #[napi(js_name = "toOpenAIUsage")]
    pub fn to_open_ai_usage(raw: String, kind: String) -> napi::Result<String> {
        run(move || {
            let raw = crate::js::from_json(&raw)?;
            let kind = crate::js::from_json(&kind)?;
            let out = port::to_open_ai_usage(raw, kind)?;
            crate::js::to_json(&out)
        })
    }

    /// `collapseTextParts`.
    #[napi(js_name = "collapseTextParts")]
    pub fn collapse_text_parts(parts: String, opts: String) -> napi::Result<String> {
        run(move || {
            let parts = crate::js::from_json(&parts)?;
            let opts = crate::js::from_json(&opts)?;
            let out = port::collapse_text_parts(parts, opts)?;
            crate::js::to_json(&out)
        })
    }

    /// `kiroEmptyUserContent`.
    #[napi(js_name = "kiroEmptyUserContent")]
    pub fn kiro_empty_user_content(has_tool_results: String) -> napi::Result<String> {
        run(move || {
            let has_tool_results = crate::js::from_json(&has_tool_results)?;
            let out = port::kiro_empty_user_content(has_tool_results)?;
            crate::js::to_json(&out)
        })
    }

    /// `normalizeKiroToolSpecs`.
    #[napi(js_name = "normalizeKiroToolSpecs")]
    pub fn normalize_kiro_tool_specs(tools: String) -> napi::Result<String> {
        run(move || {
            let tools = crate::js::from_json(&tools)?;
            let out = port::normalize_kiro_tool_specs(tools)?;
            crate::js::to_json(&out)
        })
    }

    /// `validateKiroConversation`.
    #[napi(js_name = "validateKiroConversation")]
    pub fn validate_kiro_conversation(
        history: String,
        current_message: String,
        tool_specs: String,
    ) -> napi::Result<String> {
        run(move || {
            let history = crate::js::from_json(&history)?;
            let current_message = crate::js::from_json(&current_message)?;
            let tool_specs = crate::js::from_json(&tool_specs)?;
            let out = port::validate_kiro_conversation(history, current_message, tool_specs)?;
            crate::js::to_json(&out)
        })
    }

    /// `canonicalizeKiroConversation`.
    #[napi(js_name = "canonicalizeKiroConversation")]
    pub fn canonicalize_kiro_conversation(arg0: String) -> napi::Result<String> {
        run(move || {
            let arg0 = crate::js::from_json(&arg0)?;
            let out = port::canonicalize_kiro_conversation(arg0)?;
            crate::js::to_json(&out)
        })
    }

    // ---- the binary wire ------------------------------------------------------------------------

    type WireBuffers = (
        napi::bindgen_prelude::Uint8Array,
        napi::bindgen_prelude::Uint8Array,
        napi::bindgen_prelude::Uint32Array,
    );

    thread_local! {
        static WIRE: std::cell::RefCell<Option<WireBuffers>> = const { std::cell::RefCell::new(None) };
        static PENDING: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        static SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Registers the argument, result and argument-length buffers `index.cjs` uses.
    #[napi(js_name = "rustAnythingWireInit")]
    pub fn rust_anything_wire_init(
        input: napi::bindgen_prelude::Uint8Array,
        output: napi::bindgen_prelude::Uint8Array,
        len: napi::bindgen_prelude::Uint32Array,
    ) {
        WIRE.with(|w| *w.borrow_mut() = Some((input, output, len)));
    }

    /// Copies a result that did not fit into the (now larger) result buffer.
    #[napi(js_name = "rustAnythingWireFlush")]
    pub fn rust_anything_wire_flush() -> f64 {
        let bytes = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
        WIRE.with(|w| {
            let mut w = w.borrow_mut();
            let Some((_, output, _)) = w.as_mut() else {
                return -1.0;
            };
            // SAFETY: the call is synchronous; JS does not touch `output` until it returns.
            let out = unsafe { output.as_mut() };
            let n = bytes.len().min(out.len());
            out[..n].copy_from_slice(&bytes[..n]);
            n as f64
        })
    }

    /// Reads the argument bytes (`wLen[0]` of them), runs `f`, and writes its result; a negative
    /// return is the size of a result that did not fit, kept for `rustAnythingWireFlush`.
    fn wire_io(
        f: impl FnOnce(&mut wire::Reader, &mut wire::Writer) -> Result<(), String>,
    ) -> napi::Result<f64> {
        WIRE.with(|cell| {
            let mut guard = cell.borrow_mut();
            let Some((input, output, len)) = guard.as_mut() else {
                return Err(napi::Error::from_reason(
                    "rust-anything: the wire buffers are not registered",
                ));
            };
            let len = (len.first().copied().unwrap_or(0) as usize).min(input.len());
            let mut w = wire::Writer(SCRATCH.with(|s| std::mem::take(&mut *s.borrow_mut())));
            w.0.clear();
            let result = run(|| f(&mut wire::Reader::new(&input[..len]), &mut w));
            let keep = |w: wire::Writer| SCRATCH.with(|s| *s.borrow_mut() = w.0);
            match result {
                // A result of another shape than the TS type: JS runs the call through JSON.
                Err(e) if e.reason.starts_with(wire::MISMATCH) => {
                    keep(w);
                    return Ok(f64::NAN);
                }
                Err(e) => {
                    keep(w);
                    let mut m = wire::Writer::default();
                    m.string16(&e.reason);
                    // SAFETY: the call is synchronous; JS does not touch `output` until it returns.
                    let out = unsafe { output.as_mut() };
                    if m.0.len() > out.len() {
                        return Err(e);
                    }
                    out[..m.0.len()].copy_from_slice(&m.0);
                    return Ok(f64::INFINITY);
                }
                Ok(()) => {}
            }
            // SAFETY: the call is synchronous; JS does not touch `output` until it returns.
            let out = unsafe { output.as_mut() };
            let n = w.0.len();
            if n > out.len() {
                PENDING.with(|p| *p.borrow_mut() = w.0);
                return Ok(-(n as f64));
            }
            out[..n].copy_from_slice(&w.0);
            keep(w);
            Ok(n as f64)
        })
    }

    static S_TO_OPEN_AI_FINISH_0: wire::Schema = wire::Schema::Dyn;
    static S_TO_OPEN_AI_FINISH_1: wire::Schema = wire::Schema::Dyn;
    static S_TO_OPEN_AI_FINISH_OUT: wire::Schema = wire::Schema::Dyn;

    /// `toOpenAIFinish` over the binary wire.
    #[napi(js_name = "toOpenAIFinishWire")]
    pub fn to_open_ai_finish_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let reason: serde_json::Value = wire::read_value(r, &S_TO_OPEN_AI_FINISH_0)?;
            let format: serde_json::Value = wire::read_value(r, &S_TO_OPEN_AI_FINISH_1)?;
            let out = &port::to_open_ai_finish(reason, format)?;
            wire::write_value(w, out, &S_TO_OPEN_AI_FINISH_OUT)?;
            Ok(())
        })
    }

    static S_FROM_OPEN_AI_FINISH_0: wire::Schema = wire::Schema::Dyn;
    static S_FROM_OPEN_AI_FINISH_1: wire::Schema = wire::Schema::Dyn;
    static S_FROM_OPEN_AI_FINISH_OUT: wire::Schema = wire::Schema::Dyn;

    /// `fromOpenAIFinish` over the binary wire.
    #[napi(js_name = "fromOpenAIFinishWire")]
    pub fn from_open_ai_finish_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let reason: serde_json::Value = wire::read_value(r, &S_FROM_OPEN_AI_FINISH_0)?;
            let format: serde_json::Value = wire::read_value(r, &S_FROM_OPEN_AI_FINISH_1)?;
            let out = &port::from_open_ai_finish(reason, format)?;
            wire::write_value(w, out, &S_FROM_OPEN_AI_FINISH_OUT)?;
            Ok(())
        })
    }

    static S_ENCODE_DATA_URI_0: wire::Schema = wire::Schema::Dyn;
    static S_ENCODE_DATA_URI_1: wire::Schema = wire::Schema::Dyn;
    static S_ENCODE_DATA_URI_OUT: wire::Schema = wire::Schema::Dyn;

    /// `encodeDataUri` over the binary wire.
    #[napi(js_name = "encodeDataUriWire")]
    pub fn encode_data_uri_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let mime_type: serde_json::Value = wire::read_value(r, &S_ENCODE_DATA_URI_0)?;
            let base64: serde_json::Value = wire::read_value(r, &S_ENCODE_DATA_URI_1)?;
            let out = &port::encode_data_uri(mime_type, base64)?;
            wire::write_value(w, out, &S_ENCODE_DATA_URI_OUT)?;
            Ok(())
        })
    }

    static S_PARSE_DATA_URI_0: wire::Schema = wire::Schema::Dyn;
    static S_PARSE_DATA_URI_OUT: wire::Schema = wire::Schema::Dyn;

    /// `parseDataUri` over the binary wire.
    #[napi(js_name = "parseDataUriWire")]
    pub fn parse_data_uri_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let url: serde_json::Value = wire::read_value(r, &S_PARSE_DATA_URI_0)?;
            let out = &port::parse_data_uri(url)?;
            wire::write_value(w, out, &S_PARSE_DATA_URI_OUT)?;
            Ok(())
        })
    }

    static S_SAFE_PARSE_JSON_0: wire::Schema = wire::Schema::Dyn;
    static S_SAFE_PARSE_JSON_1: wire::Schema = wire::Schema::Dyn;
    static S_SAFE_PARSE_JSON_OUT: wire::Schema = wire::Schema::Dyn;

    /// `safeParseJSON` over the binary wire.
    #[napi(js_name = "safeParseJSONWire")]
    pub fn safe_parse_json_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let str: serde_json::Value = wire::read_value(r, &S_SAFE_PARSE_JSON_0)?;
            let fallback: serde_json::Value = wire::read_value(r, &S_SAFE_PARSE_JSON_1)?;
            let out = &port::safe_parse_json(str, fallback)?;
            wire::write_value(w, out, &S_SAFE_PARSE_JSON_OUT)?;
            Ok(())
        })
    }

    static S_REASONING_DELTA_0: wire::Schema = wire::Schema::Dyn;
    static S_REASONING_DELTA_OUT: wire::Schema = wire::Schema::Dyn;

    /// `reasoningDelta` over the binary wire.
    #[napi(js_name = "reasoningDeltaWire")]
    pub fn reasoning_delta_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let text: serde_json::Value = wire::read_value(r, &S_REASONING_DELTA_0)?;
            let with_role: Option<bool> = r.opt_js(|r| r.bool())?;
            let out = &port::reasoning_delta(text, with_role)?;
            wire::write_value(w, out, &S_REASONING_DELTA_OUT)?;
            Ok(())
        })
    }

    static S_LIFT_REASONING_ALIASES_0: wire::Schema = wire::Schema::Dyn;
    static S_LIFT_REASONING_ALIASES_OUT: wire::Schema = wire::Schema::Dyn;

    /// `liftReasoningAliases` over the binary wire.
    #[napi(js_name = "liftReasoningAliasesWire")]
    pub fn lift_reasoning_aliases_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let delta: serde_json::Value = wire::read_value(r, &S_LIFT_REASONING_ALIASES_0)?;
            let out = &port::lift_reasoning_aliases(delta)?;
            wire::write_value(w, out, &S_LIFT_REASONING_ALIASES_OUT)?;
            Ok(())
        })
    }

    static S_EXTRACT_REASONING_TEXT_0: wire::Schema = wire::Schema::Dyn;
    static S_EXTRACT_REASONING_TEXT_OUT: wire::Schema = wire::Schema::Dyn;

    /// `extractReasoningText` over the binary wire.
    #[napi(js_name = "extractReasoningTextWire")]
    pub fn extract_reasoning_text_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let delta: serde_json::Value = wire::read_value(r, &S_EXTRACT_REASONING_TEXT_0)?;
            let out = &port::extract_reasoning_text(delta)?;
            wire::write_value(w, out, &S_EXTRACT_REASONING_TEXT_OUT)?;
            Ok(())
        })
    }

    static S_EFFORT_TO_BUDGET_0: wire::Schema = wire::Schema::Dyn;
    static S_EFFORT_TO_BUDGET_OUT: wire::Schema = wire::Schema::Dyn;

    /// `effortToBudget` over the binary wire.
    #[napi(js_name = "effortToBudgetWire")]
    pub fn effort_to_budget_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let effort: serde_json::Value = wire::read_value(r, &S_EFFORT_TO_BUDGET_0)?;
            let out = &port::effort_to_budget(effort)?;
            wire::write_value(w, out, &S_EFFORT_TO_BUDGET_OUT)?;
            Ok(())
        })
    }

    static S_EFFORT_TO_THINKING_LEVEL_0: wire::Schema = wire::Schema::Dyn;
    static S_EFFORT_TO_THINKING_LEVEL_OUT: wire::Schema = wire::Schema::Dyn;

    /// `effortToThinkingLevel` over the binary wire.
    #[napi(js_name = "effortToThinkingLevelWire")]
    pub fn effort_to_thinking_level_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let effort: serde_json::Value = wire::read_value(r, &S_EFFORT_TO_THINKING_LEVEL_0)?;
            let out = &port::effort_to_thinking_level(effort)?;
            wire::write_value(w, out, &S_EFFORT_TO_THINKING_LEVEL_OUT)?;
            Ok(())
        })
    }

    static S_BUDGET_TO_LEVEL_0: wire::Schema = wire::Schema::Dyn;
    static S_BUDGET_TO_LEVEL_OUT: wire::Schema = wire::Schema::Dyn;

    /// `budgetToLevel` over the binary wire.
    #[napi(js_name = "budgetToLevelWire")]
    pub fn budget_to_level_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let budget: serde_json::Value = wire::read_value(r, &S_BUDGET_TO_LEVEL_0)?;
            let out = &port::budget_to_level(budget)?;
            wire::write_value(w, out, &S_BUDGET_TO_LEVEL_OUT)?;
            Ok(())
        })
    }

    static S_BUDGET_TO_EFFORT_0: wire::Schema = wire::Schema::Dyn;
    static S_BUDGET_TO_EFFORT_OUT: wire::Schema = wire::Schema::Dyn;

    /// `budgetToEffort` over the binary wire.
    #[napi(js_name = "budgetToEffortWire")]
    pub fn budget_to_effort_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let budget: serde_json::Value = wire::read_value(r, &S_BUDGET_TO_EFFORT_0)?;
            let out = &port::budget_to_effort(budget)?;
            wire::write_value(w, out, &S_BUDGET_TO_EFFORT_OUT)?;
            Ok(())
        })
    }

    static S_STRIP_THINKING_SUFFIX_0: wire::Schema = wire::Schema::Dyn;
    static S_STRIP_THINKING_SUFFIX_OUT: wire::Schema = wire::Schema::Dyn;

    /// `stripThinkingSuffix` over the binary wire.
    #[napi(js_name = "stripThinkingSuffixWire")]
    pub fn strip_thinking_suffix_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let model: serde_json::Value = wire::read_value(r, &S_STRIP_THINKING_SUFFIX_0)?;
            let out = &port::strip_thinking_suffix(model)?;
            wire::write_value(w, out, &S_STRIP_THINKING_SUFFIX_OUT)?;
            Ok(())
        })
    }

    static S_PARSE_SUFFIX_0: wire::Schema = wire::Schema::Dyn;
    static S_PARSE_SUFFIX_OUT: wire::Schema = wire::Schema::Dyn;

    /// `parseSuffix` over the binary wire.
    #[napi(js_name = "parseSuffixWire")]
    pub fn parse_suffix_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let model: serde_json::Value = wire::read_value(r, &S_PARSE_SUFFIX_0)?;
            let out = &port::parse_suffix(model)?;
            wire::write_value(w, out, &S_PARSE_SUFFIX_OUT)?;
            Ok(())
        })
    }

    static S_EXTRACT_THINKING_0: wire::Schema = wire::Schema::Dyn;
    static S_EXTRACT_THINKING_OUT: wire::Schema = wire::Schema::Dyn;

    /// `extractThinking` over the binary wire.
    #[napi(js_name = "extractThinkingWire")]
    pub fn extract_thinking_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let body: serde_json::Value = wire::read_value(r, &S_EXTRACT_THINKING_0)?;
            let out = &port::extract_thinking(body)?;
            wire::write_value(w, out, &S_EXTRACT_THINKING_OUT)?;
            Ok(())
        })
    }

    static S_CAPTURE_THINKING_0: wire::Schema = wire::Schema::Dyn;
    static S_CAPTURE_THINKING_OUT: wire::Schema = wire::Schema::Dyn;

    /// `captureThinking` over the binary wire.
    #[napi(js_name = "captureThinkingWire")]
    pub fn capture_thinking_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let body: serde_json::Value = wire::read_value(r, &S_CAPTURE_THINKING_0)?;
            let out = &port::capture_thinking(body)?;
            wire::write_value(w, out, &S_CAPTURE_THINKING_OUT)?;
            Ok(())
        })
    }

    static S_GENERATE_TOOL_CALL_ID_OUT: wire::Schema = wire::Schema::Dyn;

    /// `generateToolCallId` over the binary wire.
    #[napi(js_name = "generateToolCallIdWire")]
    pub fn generate_tool_call_id_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let msg_index: Option<f64> = r.opt_js(|r| r.f64())?;
            let tc_index: Option<f64> = r.opt_js(|r| r.f64())?;
            let tool_name: Option<String> = r.opt_js(|r| r.string16())?;
            let out = &port::generate_tool_call_id(msg_index, tc_index, tool_name)?;
            wire::write_value(w, out, &S_GENERATE_TOOL_CALL_ID_OUT)?;
            Ok(())
        })
    }

    static S_GET_TOOL_CALL_IDS_0: wire::Schema = wire::Schema::Dyn;
    static S_GET_TOOL_CALL_IDS_OUT: wire::Schema = wire::Schema::Dyn;

    /// `getToolCallIds` over the binary wire.
    #[napi(js_name = "getToolCallIdsWire")]
    pub fn get_tool_call_ids_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let msg: serde_json::Value = wire::read_value(r, &S_GET_TOOL_CALL_IDS_0)?;
            let out = &port::get_tool_call_ids(msg)?;
            wire::write_value(w, out, &S_GET_TOOL_CALL_IDS_OUT)?;
            Ok(())
        })
    }

    static S_HAS_TOOL_RESULTS_0: wire::Schema = wire::Schema::Dyn;
    static S_HAS_TOOL_RESULTS_1: wire::Schema = wire::Schema::Dyn;
    static S_HAS_TOOL_RESULTS_OUT: wire::Schema = wire::Schema::Dyn;

    /// `hasToolResults` over the binary wire.
    #[napi(js_name = "hasToolResultsWire")]
    pub fn has_tool_results_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let msg: serde_json::Value = wire::read_value(r, &S_HAS_TOOL_RESULTS_0)?;
            let tool_call_ids: serde_json::Value = wire::read_value(r, &S_HAS_TOOL_RESULTS_1)?;
            let out = &port::has_tool_results(msg, tool_call_ids)?;
            wire::write_value(w, out, &S_HAS_TOOL_RESULTS_OUT)?;
            Ok(())
        })
    }

    static S_DEFAULT_CLAUDE_TOOL_TYPE_0: wire::Schema = wire::Schema::Dyn;
    static S_DEFAULT_CLAUDE_TOOL_TYPE_OUT: wire::Schema = wire::Schema::Dyn;

    /// `defaultClaudeToolType` over the binary wire.
    #[napi(js_name = "defaultClaudeToolTypeWire")]
    pub fn default_claude_tool_type_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let tools: serde_json::Value = wire::read_value(r, &S_DEFAULT_CLAUDE_TOOL_TYPE_0)?;
            let out = &port::default_claude_tool_type(tools)?;
            wire::write_value(w, out, &S_DEFAULT_CLAUDE_TOOL_TYPE_OUT)?;
            Ok(())
        })
    }

    static S_SHOULD_DEFAULT_CLAUDE_TOOL_TYPE_0: wire::Schema = wire::Schema::Dyn;
    static S_SHOULD_DEFAULT_CLAUDE_TOOL_TYPE_1: wire::Schema = wire::Schema::Dyn;
    static S_SHOULD_DEFAULT_CLAUDE_TOOL_TYPE_2: wire::Schema = wire::Schema::Dyn;
    static S_SHOULD_DEFAULT_CLAUDE_TOOL_TYPE_3: wire::Schema = wire::Schema::Dyn;
    static S_SHOULD_DEFAULT_CLAUDE_TOOL_TYPE_OUT: wire::Schema = wire::Schema::Dyn;

    /// `shouldDefaultClaudeToolType` over the binary wire.
    #[napi(js_name = "shouldDefaultClaudeToolTypeWire")]
    pub fn should_default_claude_tool_type_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let provider: serde_json::Value =
                wire::read_value(r, &S_SHOULD_DEFAULT_CLAUDE_TOOL_TYPE_0)?;
            let final_format: serde_json::Value =
                wire::read_value(r, &S_SHOULD_DEFAULT_CLAUDE_TOOL_TYPE_1)?;
            let tools: serde_json::Value =
                wire::read_value(r, &S_SHOULD_DEFAULT_CLAUDE_TOOL_TYPE_2)?;
            let providers: serde_json::Value =
                wire::read_value(r, &S_SHOULD_DEFAULT_CLAUDE_TOOL_TYPE_3)?;
            let out =
                &port::should_default_claude_tool_type(provider, final_format, tools, providers)?;
            wire::write_value(w, out, &S_SHOULD_DEFAULT_CLAUDE_TOOL_TYPE_OUT)?;
            Ok(())
        })
    }

    static S_BUILD_USAGE_0: wire::Schema = wire::Schema::Dyn;
    static S_BUILD_USAGE_OUT: wire::Schema = wire::Schema::Dyn;

    /// `buildUsage` over the binary wire.
    #[napi(js_name = "buildUsageWire")]
    pub fn build_usage_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let arg0: serde_json::Value = wire::read_value(r, &S_BUILD_USAGE_0)?;
            let out = &port::build_usage(arg0)?;
            wire::write_value(w, out, &S_BUILD_USAGE_OUT)?;
            Ok(())
        })
    }

    static S_TO_OPEN_AI_USAGE_0: wire::Schema = wire::Schema::Dyn;
    static S_TO_OPEN_AI_USAGE_1: wire::Schema = wire::Schema::Dyn;
    static S_TO_OPEN_AI_USAGE_OUT: wire::Schema = wire::Schema::Dyn;

    /// `toOpenAIUsage` over the binary wire.
    #[napi(js_name = "toOpenAIUsageWire")]
    pub fn to_open_ai_usage_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let raw: serde_json::Value = wire::read_value(r, &S_TO_OPEN_AI_USAGE_0)?;
            let kind: serde_json::Value = wire::read_value(r, &S_TO_OPEN_AI_USAGE_1)?;
            let out = &port::to_open_ai_usage(raw, kind)?;
            wire::write_value(w, out, &S_TO_OPEN_AI_USAGE_OUT)?;
            Ok(())
        })
    }

    static S_COLLAPSE_TEXT_PARTS_0: wire::Schema = wire::Schema::Dyn;
    static S_COLLAPSE_TEXT_PARTS_1: wire::Schema = wire::Schema::Dyn;
    static S_COLLAPSE_TEXT_PARTS_OUT: wire::Schema = wire::Schema::Dyn;

    /// `collapseTextParts` over the binary wire.
    #[napi(js_name = "collapseTextPartsWire")]
    pub fn collapse_text_parts_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let parts: serde_json::Value = wire::read_value(r, &S_COLLAPSE_TEXT_PARTS_0)?;
            let opts: serde_json::Value = wire::read_value(r, &S_COLLAPSE_TEXT_PARTS_1)?;
            let out = &port::collapse_text_parts(parts, opts)?;
            wire::write_value(w, out, &S_COLLAPSE_TEXT_PARTS_OUT)?;
            Ok(())
        })
    }

    static S_KIRO_EMPTY_USER_CONTENT_0: wire::Schema = wire::Schema::Dyn;
    static S_KIRO_EMPTY_USER_CONTENT_OUT: wire::Schema = wire::Schema::Dyn;

    /// `kiroEmptyUserContent` over the binary wire.
    #[napi(js_name = "kiroEmptyUserContentWire")]
    pub fn kiro_empty_user_content_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let has_tool_results: serde_json::Value =
                wire::read_value(r, &S_KIRO_EMPTY_USER_CONTENT_0)?;
            let out = &port::kiro_empty_user_content(has_tool_results)?;
            wire::write_value(w, out, &S_KIRO_EMPTY_USER_CONTENT_OUT)?;
            Ok(())
        })
    }

    static S_NORMALIZE_KIRO_TOOL_SPECS_0: wire::Schema = wire::Schema::Dyn;
    static S_NORMALIZE_KIRO_TOOL_SPECS_OUT: wire::Schema = wire::Schema::Dyn;

    /// `normalizeKiroToolSpecs` over the binary wire.
    #[napi(js_name = "normalizeKiroToolSpecsWire")]
    pub fn normalize_kiro_tool_specs_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let tools: serde_json::Value = wire::read_value(r, &S_NORMALIZE_KIRO_TOOL_SPECS_0)?;
            let out = &port::normalize_kiro_tool_specs(tools)?;
            wire::write_value(w, out, &S_NORMALIZE_KIRO_TOOL_SPECS_OUT)?;
            Ok(())
        })
    }

    static S_VALIDATE_KIRO_CONVERSATION_0: wire::Schema = wire::Schema::Dyn;
    static S_VALIDATE_KIRO_CONVERSATION_1: wire::Schema = wire::Schema::Dyn;
    static S_VALIDATE_KIRO_CONVERSATION_2: wire::Schema = wire::Schema::Dyn;
    static S_VALIDATE_KIRO_CONVERSATION_OUT: wire::Schema = wire::Schema::Dyn;

    /// `validateKiroConversation` over the binary wire.
    #[napi(js_name = "validateKiroConversationWire")]
    pub fn validate_kiro_conversation_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let history: serde_json::Value = wire::read_value(r, &S_VALIDATE_KIRO_CONVERSATION_0)?;
            let current_message: serde_json::Value =
                wire::read_value(r, &S_VALIDATE_KIRO_CONVERSATION_1)?;
            let tool_specs: serde_json::Value =
                wire::read_value(r, &S_VALIDATE_KIRO_CONVERSATION_2)?;
            let out = &port::validate_kiro_conversation(history, current_message, tool_specs)?;
            wire::write_value(w, out, &S_VALIDATE_KIRO_CONVERSATION_OUT)?;
            Ok(())
        })
    }

    static S_CANONICALIZE_KIRO_CONVERSATION_0: wire::Schema = wire::Schema::Dyn;
    static S_CANONICALIZE_KIRO_CONVERSATION_OUT: wire::Schema = wire::Schema::Dyn;

    /// `canonicalizeKiroConversation` over the binary wire.
    #[napi(js_name = "canonicalizeKiroConversationWire")]
    pub fn canonicalize_kiro_conversation_wire() -> napi::Result<f64> {
        wire_io(|r, w| {
            let arg0: serde_json::Value = wire::read_value(r, &S_CANONICALIZE_KIRO_CONVERSATION_0)?;
            let out = &port::canonicalize_kiro_conversation(arg0)?;
            wire::write_value(w, out, &S_CANONICALIZE_KIRO_CONVERSATION_OUT)?;
            Ok(())
        })
    }

    /// `openAICompletionToClaudeMessage` (claudeMessage.js) — JSON path only;
    /// `Date.now()` id fallbacks are nondeterministic (smoke-verified).
    #[napi(js_name = "openAICompletionToClaudeMessage")]
    pub fn open_ai_completion_to_claude_message(response_body: String) -> napi::Result<String> {
        run(move || {
            let response_body = crate::js::from_json(&response_body)?;
            let out = port::open_ai_completion_to_claude_message(response_body)?;
            crate::js::to_json(&out)
        })
    }

    /// `fallbackToolCallId` (toolCall.js) — `call_<ts>` ids; nondeterministic.
    #[napi(js_name = "fallbackToolCallId")]
    pub fn fallback_tool_call_id(index: String) -> napi::Result<String> {
        run(move || {
            let index = crate::js::from_json(&index)?;
            let out = port::fallback_tool_call_id(index)?;
            crate::js::to_json(&out)
        })
    }

    /// `ensureToolCallIds` (toolCall.js) — mutating; diff path returns the body.
    #[napi(js_name = "ensureToolCallIds")]
    pub fn ensure_tool_call_ids(body: String) -> napi::Result<String> {
        run(move || {
            let body = crate::js::from_json(&body)?;
            let out = port::ensure_tool_call_ids(body)?;
            crate::js::to_json(&out)
        })
    }

    /// `ensureToolCallIdsEdits` — adapter export returning `{ edits, error? }`;
    /// the JS wrapper replays the edits onto `body` (N-API cannot mutate).
    #[napi(js_name = "ensureToolCallIdsEdits")]
    pub fn ensure_tool_call_ids_edits(body: String) -> napi::Result<String> {
        run(move || {
            let body = crate::js::from_json(&body)?;
            let out = port::ensure_tool_call_ids_edits(body)?;
            crate::js::to_json(&out)
        })
    }

    /// `fixMissingToolResponses` (toolCall.js) — mutating; diff path.
    #[napi(js_name = "fixMissingToolResponses")]
    pub fn fix_missing_tool_responses(body: String) -> napi::Result<String> {
        run(move || {
            let body = crate::js::from_json(&body)?;
            let out = port::fix_missing_tool_responses(body)?;
            crate::js::to_json(&out)
        })
    }

    /// `fixMissingToolResponsesEdits` — adapter export returning `{ items }`;
    /// `{"$ref": i}` entries resolve against the original `body.messages`.
    #[napi(js_name = "fixMissingToolResponsesEdits")]
    pub fn fix_missing_tool_responses_edits(body: String) -> napi::Result<String> {
        run(move || {
            let body = crate::js::from_json(&body)?;
            let out = port::fix_missing_tool_responses_edits(body)?;
            crate::js::to_json(&out)
        })
    }

    /// `stripUnsupportedModalities` (modality.js) — mutating; diff path returns
    /// the boolean.
    #[napi(js_name = "stripUnsupportedModalities")]
    pub fn strip_unsupported_modalities(
        body: String,
        source_format: String,
        caps: String,
    ) -> napi::Result<String> {
        run(move || {
            let body = crate::js::from_json(&body)?;
            let source_format = crate::js::from_json(&source_format)?;
            let caps = crate::js::from_json(&caps)?;
            let out = port::strip_unsupported_modalities(body, source_format, caps)?;
            crate::js::to_json(&out)
        })
    }

    /// `stripUnsupportedModalitiesEdits` — adapter export returning
    /// `{ result, edits }` (`{"$ref": i}` items resolve against the array being
    /// replaced) or `{ edits, error }` on a mid-mutation throw.
    #[napi(js_name = "stripUnsupportedModalitiesEdits")]
    pub fn strip_unsupported_modalities_edits(
        body: String,
        source_format: String,
        caps: String,
    ) -> napi::Result<String> {
        run(move || {
            let body = crate::js::from_json(&body)?;
            let source_format = crate::js::from_json(&source_format)?;
            let caps = crate::js::from_json(&caps)?;
            let out = port::strip_unsupported_modalities_edits(body, source_format, caps)?;
            crate::js::to_json(&out)
        })
    }

    /// `stripUnsupportedParams` (paramSupport.js) — mutating; diff path returns
    /// the mutated body. `model_max_output` (capability table) is unavailable on
    /// this path — see module note.
    #[napi(js_name = "stripUnsupportedParams")]
    pub fn strip_unsupported_params(
        provider: String,
        model: String,
        body: String,
    ) -> napi::Result<String> {
        run(move || {
            let provider = crate::js::from_json(&provider)?;
            let model = crate::js::from_json(&model)?;
            let body = crate::js::from_json(&body)?;
            let out = port::strip_unsupported_params(provider, model, body)?;
            crate::js::to_json(&out)
        })
    }

    /// `stripUnsupportedParamsEdits` — adapter export returning `{ edits }`;
    /// `model_max_output` is the JS-computed
    /// `getCapabilitiesForModel(provider, model).maxOutput` (number or null).
    #[napi(js_name = "stripUnsupportedParamsEdits")]
    pub fn strip_unsupported_params_edits(
        provider: String,
        model: String,
        body: String,
        model_max_output: String,
    ) -> napi::Result<String> {
        run(move || {
            let provider = crate::js::from_json(&provider)?;
            let model = crate::js::from_json(&model)?;
            let body = crate::js::from_json(&body)?;
            let model_max_output = crate::js::from_json(&model_max_output)?;
            let out =
                port::strip_unsupported_params_edits(provider, model, body, model_max_output)?;
            crate::js::to_json(&out)
        })
    }

    /// `applyThinking` (thinkingUnified.js) — mutating; diff path returns the
    /// mutated body. `deps` (`{ caps, supportedLevels, transportFmt,
    /// providerFmt }`) is computed JS-side; recorded cases pass it as a 6th arg
    /// the JS original ignores.
    #[napi(js_name = "applyThinking")]
    pub fn apply_thinking(
        target_format: String,
        model: String,
        body: String,
        provider: String,
        intent: String,
        deps: String,
    ) -> napi::Result<String> {
        run(move || {
            let target_format = crate::js::from_json(&target_format)?;
            let model = crate::js::from_json(&model)?;
            let body = crate::js::from_json(&body)?;
            let provider = crate::js::from_json(&provider)?;
            let intent = crate::js::from_json(&intent)?;
            let deps = crate::js::from_json(&deps)?;
            let out = port::apply_thinking(target_format, model, body, provider, intent, deps)?;
            crate::js::to_json(&out)
        })
    }

    /// `applyThinkingEdits` (thinkingUnified.js) — adapter export returning
    /// `{ edits }`; `deps` is `{ caps, supportedLevels, transportFmt,
    /// providerFmt }` computed JS-side from the capability/provider tables.
    #[napi(js_name = "applyThinkingEdits")]
    pub fn apply_thinking_edits(
        target_format: String,
        model: String,
        body: String,
        provider: String,
        intent: String,
        deps: String,
    ) -> napi::Result<String> {
        run(move || {
            let target_format = crate::js::from_json(&target_format)?;
            let model = crate::js::from_json(&model)?;
            let body = crate::js::from_json(&body)?;
            let provider = crate::js::from_json(&provider)?;
            let intent = crate::js::from_json(&intent)?;
            let deps = crate::js::from_json(&deps)?;
            let out =
                port::apply_thinking_edits(target_format, model, body, provider, intent, deps)?;
            crate::js::to_json(&out)
        })
    }
}
