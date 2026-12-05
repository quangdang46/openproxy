//! JS bindings for `open-sse/utils/usageTracking.js`: generated from the signatures in `port.rs` by rust-anything.
//! Regenerate with `rust-anything refresh` after changing them.

use napi_derive::napi;

use crate::{port, wire};

#[allow(unused_imports)]
use serde_json::Value;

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

/// `addBufferToUsage`.
#[napi(js_name = "addBufferToUsage")]
pub fn add_buffer_to_usage(usage: String) -> napi::Result<String> {
    run(move || {
        let usage = crate::js::from_json(&usage)?;
        let out = port::add_buffer_to_usage(usage)?;
        crate::js::to_json(&out)
    })
}

/// `filterUsageForFormat`.
#[napi(js_name = "filterUsageForFormat")]
pub fn filter_usage_for_format(usage: String, target_format: String) -> napi::Result<String> {
    run(move || {
        let usage = crate::js::from_json(&usage)?;
        let target_format = crate::js::from_json(&target_format)?;
        let out = port::filter_usage_for_format(usage, target_format)?;
        crate::js::to_json(&out)
    })
}

/// `normalizeUsage`.
#[napi(js_name = "normalizeUsage")]
pub fn normalize_usage(usage: String) -> napi::Result<String> {
    run(move || {
        let usage = crate::js::from_json(&usage)?;
        let out = port::normalize_usage(usage)?;
        crate::js::to_json(&out)
    })
}

/// `canonicalizeUsage`.
#[napi(js_name = "canonicalizeUsage")]
pub fn canonicalize_usage(usage: String) -> napi::Result<String> {
    run(move || {
        let usage = crate::js::from_json(&usage)?;
        let out = port::canonicalize_usage(usage)?;
        crate::js::to_json(&out)
    })
}

/// `hasValidUsage`.
#[napi(js_name = "hasValidUsage")]
pub fn has_valid_usage(usage: String) -> napi::Result<String> {
    run(move || {
        let usage = crate::js::from_json(&usage)?;
        let out = port::has_valid_usage(usage)?;
        crate::js::to_json(&out)
    })
}

/// `extractUsage`.
#[napi(js_name = "extractUsage")]
pub fn extract_usage(chunk: String) -> napi::Result<String> {
    run(move || {
        let chunk = crate::js::from_json(&chunk)?;
        let out = port::extract_usage(chunk)?;
        crate::js::to_json(&out)
    })
}

/// `mergeUsage`.
#[napi(js_name = "mergeUsage")]
pub fn merge_usage(prev: String, next: String) -> napi::Result<String> {
    run(move || {
        let prev = crate::js::from_json(&prev)?;
        let next = crate::js::from_json(&next)?;
        let out = port::merge_usage(prev, next)?;
        crate::js::to_json(&out)
    })
}

/// `estimateInputTokens`.
#[napi(js_name = "estimateInputTokens")]
pub fn estimate_input_tokens(body: String) -> napi::Result<String> {
    run(move || {
        let body = crate::js::from_json(&body)?;
        let out = port::estimate_input_tokens(body)?;
        crate::js::to_json(&out)
    })
}

/// `estimateOutputTokens`.
#[napi(js_name = "estimateOutputTokens")]
pub fn estimate_output_tokens(content_length: String) -> napi::Result<String> {
    run(move || {
        let content_length = crate::js::from_json(&content_length)?;
        let out = port::estimate_output_tokens(content_length)?;
        crate::js::to_json(&out)
    })
}

/// `formatUsage`.
#[napi(js_name = "formatUsage")]
pub fn format_usage(
    input_tokens: String,
    output_tokens: String,
    target_format: String,
) -> napi::Result<String> {
    run(move || {
        let input_tokens = crate::js::from_json(&input_tokens)?;
        let output_tokens = crate::js::from_json(&output_tokens)?;
        let target_format = crate::js::from_json(&target_format)?;
        let out = port::format_usage(input_tokens, output_tokens, target_format)?;
        crate::js::to_json(&out)
    })
}

/// `estimateUsage`.
#[napi(js_name = "estimateUsage")]
pub fn estimate_usage(
    body: String,
    content_length: String,
    target_format: Option<String>,
) -> napi::Result<String> {
    run(move || {
        let body = crate::js::from_json(&body)?;
        let content_length = crate::js::from_json(&content_length)?;
        let out = port::estimate_usage(body, content_length, target_format)?;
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

static S_ADD_BUFFER_TO_USAGE_0: wire::Schema = wire::Schema::Dyn;
static S_ADD_BUFFER_TO_USAGE_OUT: wire::Schema = wire::Schema::Dyn;

/// `addBufferToUsage` over the binary wire.
#[napi(js_name = "addBufferToUsageWire")]
pub fn add_buffer_to_usage_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let usage: Value = wire::read_value(r, &S_ADD_BUFFER_TO_USAGE_0)?;
        let out = &port::add_buffer_to_usage(usage)?;
        wire::write_value(w, out, &S_ADD_BUFFER_TO_USAGE_OUT)?;
        Ok(())
    })
}

static S_FILTER_USAGE_FOR_FORMAT_0: wire::Schema = wire::Schema::Dyn;
static S_FILTER_USAGE_FOR_FORMAT_1: wire::Schema = wire::Schema::Dyn;
static S_FILTER_USAGE_FOR_FORMAT_OUT: wire::Schema = wire::Schema::Dyn;

/// `filterUsageForFormat` over the binary wire.
#[napi(js_name = "filterUsageForFormatWire")]
pub fn filter_usage_for_format_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let usage: Value = wire::read_value(r, &S_FILTER_USAGE_FOR_FORMAT_0)?;
        let target_format: Value = wire::read_value(r, &S_FILTER_USAGE_FOR_FORMAT_1)?;
        let out = &port::filter_usage_for_format(usage, target_format)?;
        wire::write_value(w, out, &S_FILTER_USAGE_FOR_FORMAT_OUT)?;
        Ok(())
    })
}

static S_NORMALIZE_USAGE_0: wire::Schema = wire::Schema::Dyn;
static S_NORMALIZE_USAGE_OUT: wire::Schema = wire::Schema::Dyn;

/// `normalizeUsage` over the binary wire.
#[napi(js_name = "normalizeUsageWire")]
pub fn normalize_usage_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let usage: Value = wire::read_value(r, &S_NORMALIZE_USAGE_0)?;
        let out = &port::normalize_usage(usage)?;
        wire::write_value(w, out, &S_NORMALIZE_USAGE_OUT)?;
        Ok(())
    })
}

static S_CANONICALIZE_USAGE_0: wire::Schema = wire::Schema::Dyn;

/// `canonicalizeUsage` over the binary wire.
#[napi(js_name = "canonicalizeUsageWire")]
pub fn canonicalize_usage_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let usage: Value = wire::read_value(r, &S_CANONICALIZE_USAGE_0)?;
        let out = &port::canonicalize_usage(usage)?;
        wire::write_dyn(w, &serde_json::to_value(out).map_err(|e| e.to_string())?);
        Ok(())
    })
}

static S_HAS_VALID_USAGE_0: wire::Schema = wire::Schema::Dyn;
static S_HAS_VALID_USAGE_OUT: wire::Schema = wire::Schema::Dyn;

/// `hasValidUsage` over the binary wire.
#[napi(js_name = "hasValidUsageWire")]
pub fn has_valid_usage_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let usage: Value = wire::read_value(r, &S_HAS_VALID_USAGE_0)?;
        let out = &port::has_valid_usage(usage)?;
        wire::write_value(w, out, &S_HAS_VALID_USAGE_OUT)?;
        Ok(())
    })
}

static S_EXTRACT_USAGE_0: wire::Schema = wire::Schema::Dyn;
static S_EXTRACT_USAGE_OUT: wire::Schema = wire::Schema::Dyn;

/// `extractUsage` over the binary wire.
#[napi(js_name = "extractUsageWire")]
pub fn extract_usage_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let chunk: Value = wire::read_value(r, &S_EXTRACT_USAGE_0)?;
        let out = &port::extract_usage(chunk)?;
        wire::write_value(w, out, &S_EXTRACT_USAGE_OUT)?;
        Ok(())
    })
}

static S_MERGE_USAGE_0: wire::Schema = wire::Schema::Dyn;
static S_MERGE_USAGE_1: wire::Schema = wire::Schema::Dyn;
static S_MERGE_USAGE_OUT: wire::Schema = wire::Schema::Dyn;

/// `mergeUsage` over the binary wire.
#[napi(js_name = "mergeUsageWire")]
pub fn merge_usage_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let prev: Value = wire::read_value(r, &S_MERGE_USAGE_0)?;
        let next: Value = wire::read_value(r, &S_MERGE_USAGE_1)?;
        let out = &port::merge_usage(prev, next)?;
        wire::write_value(w, out, &S_MERGE_USAGE_OUT)?;
        Ok(())
    })
}

static S_ESTIMATE_INPUT_TOKENS_0: wire::Schema = wire::Schema::Dyn;
static S_ESTIMATE_INPUT_TOKENS_OUT: wire::Schema = wire::Schema::Dyn;

/// `estimateInputTokens` over the binary wire.
#[napi(js_name = "estimateInputTokensWire")]
pub fn estimate_input_tokens_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let body: Value = wire::read_value(r, &S_ESTIMATE_INPUT_TOKENS_0)?;
        let out = &port::estimate_input_tokens(body)?;
        wire::write_value(w, out, &S_ESTIMATE_INPUT_TOKENS_OUT)?;
        Ok(())
    })
}

static S_ESTIMATE_OUTPUT_TOKENS_0: wire::Schema = wire::Schema::Dyn;
static S_ESTIMATE_OUTPUT_TOKENS_OUT: wire::Schema = wire::Schema::Dyn;

/// `estimateOutputTokens` over the binary wire.
#[napi(js_name = "estimateOutputTokensWire")]
pub fn estimate_output_tokens_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let content_length: Value = wire::read_value(r, &S_ESTIMATE_OUTPUT_TOKENS_0)?;
        let out = &port::estimate_output_tokens(content_length)?;
        wire::write_value(w, out, &S_ESTIMATE_OUTPUT_TOKENS_OUT)?;
        Ok(())
    })
}

static S_FORMAT_USAGE_0: wire::Schema = wire::Schema::Dyn;
static S_FORMAT_USAGE_1: wire::Schema = wire::Schema::Dyn;
static S_FORMAT_USAGE_2: wire::Schema = wire::Schema::Dyn;
static S_FORMAT_USAGE_OUT: wire::Schema = wire::Schema::Dyn;

/// `formatUsage` over the binary wire.
#[napi(js_name = "formatUsageWire")]
pub fn format_usage_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let input_tokens: Value = wire::read_value(r, &S_FORMAT_USAGE_0)?;
        let output_tokens: Value = wire::read_value(r, &S_FORMAT_USAGE_1)?;
        let target_format: Value = wire::read_value(r, &S_FORMAT_USAGE_2)?;
        let out = &port::format_usage(input_tokens, output_tokens, target_format)?;
        wire::write_value(w, out, &S_FORMAT_USAGE_OUT)?;
        Ok(())
    })
}

static S_ESTIMATE_USAGE_0: wire::Schema = wire::Schema::Dyn;
static S_ESTIMATE_USAGE_1: wire::Schema = wire::Schema::Dyn;
static S_ESTIMATE_USAGE_OUT: wire::Schema = wire::Schema::Dyn;

/// `estimateUsage` over the binary wire.
#[napi(js_name = "estimateUsageWire")]
pub fn estimate_usage_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let body: Value = wire::read_value(r, &S_ESTIMATE_USAGE_0)?;
        let content_length: Value = wire::read_value(r, &S_ESTIMATE_USAGE_1)?;
        let target_format: Option<String> = r.opt_js(|r| r.string16())?;
        let out = &port::estimate_usage(body, content_length, target_format)?;
        wire::write_value(w, out, &S_ESTIMATE_USAGE_OUT)?;
        Ok(())
    })
}
