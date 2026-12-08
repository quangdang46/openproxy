//! NAPI bindings for `open-sse/rtk/filters/*`, preserved verbatim from the
//! rust-anything scaffold for the `napi-compat` transition feature. Do not
//! extend; scheduled for deletion with the feature (see `Cargo.toml`).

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

/// `buildOutput`.
#[napi(js_name = "buildOutput")]
pub fn build_output(input: String) -> napi::Result<String> {
    run(move || {
        let input = crate::js::from_json(&input)?;
        let out = port::build_output(input)?;
        crate::js::to_json(&out)
    })
}

/// `dedupLog`.
#[napi(js_name = "dedupLog")]
pub fn dedup_log(input: String) -> napi::Result<String> {
    run(move || {
        let input = crate::js::from_json(&input)?;
        let out = port::dedup_log(input)?;
        crate::js::to_json(&out)
    })
}

/// `find`.
#[napi(js_name = "find")]
pub fn find(input: String) -> napi::Result<String> {
    run(move || {
        let input = crate::js::from_json(&input)?;
        let out = port::find(input)?;
        crate::js::to_json(&out)
    })
}

/// `gitDiff`.
#[napi(js_name = "gitDiff")]
pub fn git_diff(diff: String, max_lines: String) -> napi::Result<String> {
    run(move || {
        let diff = crate::js::from_json(&diff)?;
        let max_lines = crate::js::from_json(&max_lines)?;
        let out = port::git_diff(diff, max_lines)?;
        crate::js::to_json(&out)
    })
}

/// `gitLog`.
#[napi(js_name = "gitLog")]
pub fn git_log(text: String, max_lines: String) -> napi::Result<String> {
    run(move || {
        let text = crate::js::from_json(&text)?;
        let max_lines = crate::js::from_json(&max_lines)?;
        let out = port::git_log(text, max_lines)?;
        crate::js::to_json(&out)
    })
}

/// `gitStatus`.
#[napi(js_name = "gitStatus")]
pub fn git_status(input: String) -> napi::Result<String> {
    run(move || {
        let input = crate::js::from_json(&input)?;
        let out = port::git_status(input)?;
        crate::js::to_json(&out)
    })
}

/// `grep`.
#[napi(js_name = "grep")]
pub fn grep(input: String) -> napi::Result<String> {
    run(move || {
        let input = crate::js::from_json(&input)?;
        let out = port::grep(input)?;
        crate::js::to_json(&out)
    })
}

/// `ls`.
#[napi(js_name = "ls")]
pub fn ls(input: String) -> napi::Result<String> {
    run(move || {
        let input = crate::js::from_json(&input)?;
        let out = port::ls(input)?;
        crate::js::to_json(&out)
    })
}

/// `readNumbered`.
#[napi(js_name = "readNumbered")]
pub fn read_numbered(input: String) -> napi::Result<String> {
    run(move || {
        let input = crate::js::from_json(&input)?;
        let out = port::read_numbered(input)?;
        crate::js::to_json(&out)
    })
}

/// `searchList`.
#[napi(js_name = "searchList")]
pub fn search_list(input: String) -> napi::Result<String> {
    run(move || {
        let input = crate::js::from_json(&input)?;
        let out = port::search_list(input)?;
        crate::js::to_json(&out)
    })
}

/// `smartTruncate`.
#[napi(js_name = "smartTruncate")]
pub fn smart_truncate(input: String) -> napi::Result<String> {
    run(move || {
        let input = crate::js::from_json(&input)?;
        let out = port::smart_truncate(input)?;
        crate::js::to_json(&out)
    })
}

/// `tree`.
#[napi(js_name = "tree")]
pub fn tree(input: String) -> napi::Result<String> {
    run(move || {
        let input = crate::js::from_json(&input)?;
        let out = port::tree(input)?;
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

static S_BUILD_OUTPUT_0: wire::Schema = wire::Schema::Dyn;
static S_BUILD_OUTPUT_OUT: wire::Schema = wire::Schema::Dyn;

/// `buildOutput` over the binary wire.
#[napi(js_name = "buildOutputWire")]
pub fn build_output_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let input: Value = wire::read_value(r, &S_BUILD_OUTPUT_0)?;
        let out = &port::build_output(input)?;
        wire::write_value(w, out, &S_BUILD_OUTPUT_OUT)?;
        Ok(())
    })
}

static S_DEDUP_LOG_0: wire::Schema = wire::Schema::Dyn;
static S_DEDUP_LOG_OUT: wire::Schema = wire::Schema::Dyn;

/// `dedupLog` over the binary wire.
#[napi(js_name = "dedupLogWire")]
pub fn dedup_log_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let input: Value = wire::read_value(r, &S_DEDUP_LOG_0)?;
        let out = &port::dedup_log(input)?;
        wire::write_value(w, out, &S_DEDUP_LOG_OUT)?;
        Ok(())
    })
}

static S_FIND_0: wire::Schema = wire::Schema::Dyn;
static S_FIND_OUT: wire::Schema = wire::Schema::Dyn;

/// `find` over the binary wire.
#[napi(js_name = "findWire")]
pub fn find_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let input: Value = wire::read_value(r, &S_FIND_0)?;
        let out = &port::find(input)?;
        wire::write_value(w, out, &S_FIND_OUT)?;
        Ok(())
    })
}

static S_GIT_DIFF_0: wire::Schema = wire::Schema::Dyn;
static S_GIT_DIFF_1: wire::Schema = wire::Schema::Dyn;
static S_GIT_DIFF_OUT: wire::Schema = wire::Schema::Dyn;

/// `gitDiff` over the binary wire.
#[napi(js_name = "gitDiffWire")]
pub fn git_diff_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let diff: Value = wire::read_value(r, &S_GIT_DIFF_0)?;
        let max_lines: Value = wire::read_value(r, &S_GIT_DIFF_1)?;
        let out = &port::git_diff(diff, max_lines)?;
        wire::write_value(w, out, &S_GIT_DIFF_OUT)?;
        Ok(())
    })
}

static S_GIT_LOG_0: wire::Schema = wire::Schema::Dyn;
static S_GIT_LOG_1: wire::Schema = wire::Schema::Dyn;
static S_GIT_LOG_OUT: wire::Schema = wire::Schema::Dyn;

/// `gitLog` over the binary wire.
#[napi(js_name = "gitLogWire")]
pub fn git_log_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let text: Value = wire::read_value(r, &S_GIT_LOG_0)?;
        let max_lines: Value = wire::read_value(r, &S_GIT_LOG_1)?;
        let out = &port::git_log(text, max_lines)?;
        wire::write_value(w, out, &S_GIT_LOG_OUT)?;
        Ok(())
    })
}

static S_GIT_STATUS_0: wire::Schema = wire::Schema::Dyn;
static S_GIT_STATUS_OUT: wire::Schema = wire::Schema::Dyn;

/// `gitStatus` over the binary wire.
#[napi(js_name = "gitStatusWire")]
pub fn git_status_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let input: Value = wire::read_value(r, &S_GIT_STATUS_0)?;
        let out = &port::git_status(input)?;
        wire::write_value(w, out, &S_GIT_STATUS_OUT)?;
        Ok(())
    })
}

static S_GREP_0: wire::Schema = wire::Schema::Dyn;
static S_GREP_OUT: wire::Schema = wire::Schema::Dyn;

/// `grep` over the binary wire.
#[napi(js_name = "grepWire")]
pub fn grep_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let input: Value = wire::read_value(r, &S_GREP_0)?;
        let out = &port::grep(input)?;
        wire::write_value(w, out, &S_GREP_OUT)?;
        Ok(())
    })
}

static S_LS_0: wire::Schema = wire::Schema::Dyn;
static S_LS_OUT: wire::Schema = wire::Schema::Dyn;

/// `ls` over the binary wire.
#[napi(js_name = "lsWire")]
pub fn ls_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let input: Value = wire::read_value(r, &S_LS_0)?;
        let out = &port::ls(input)?;
        wire::write_value(w, out, &S_LS_OUT)?;
        Ok(())
    })
}

static S_READ_NUMBERED_0: wire::Schema = wire::Schema::Dyn;
static S_READ_NUMBERED_OUT: wire::Schema = wire::Schema::Dyn;

/// `readNumbered` over the binary wire.
#[napi(js_name = "readNumberedWire")]
pub fn read_numbered_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let input: Value = wire::read_value(r, &S_READ_NUMBERED_0)?;
        let out = &port::read_numbered(input)?;
        wire::write_value(w, out, &S_READ_NUMBERED_OUT)?;
        Ok(())
    })
}

static S_SEARCH_LIST_0: wire::Schema = wire::Schema::Dyn;
static S_SEARCH_LIST_OUT: wire::Schema = wire::Schema::Dyn;

/// `searchList` over the binary wire.
#[napi(js_name = "searchListWire")]
pub fn search_list_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let input: Value = wire::read_value(r, &S_SEARCH_LIST_0)?;
        let out = &port::search_list(input)?;
        wire::write_value(w, out, &S_SEARCH_LIST_OUT)?;
        Ok(())
    })
}

static S_SMART_TRUNCATE_0: wire::Schema = wire::Schema::Dyn;
static S_SMART_TRUNCATE_OUT: wire::Schema = wire::Schema::Dyn;

/// `smartTruncate` over the binary wire.
#[napi(js_name = "smartTruncateWire")]
pub fn smart_truncate_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let input: Value = wire::read_value(r, &S_SMART_TRUNCATE_0)?;
        let out = &port::smart_truncate(input)?;
        wire::write_value(w, out, &S_SMART_TRUNCATE_OUT)?;
        Ok(())
    })
}

static S_TREE_0: wire::Schema = wire::Schema::Dyn;
static S_TREE_OUT: wire::Schema = wire::Schema::Dyn;

/// `tree` over the binary wire.
#[napi(js_name = "treeWire")]
pub fn tree_wire() -> napi::Result<f64> {
    wire_io(|r, w| {
        let input: Value = wire::read_value(r, &S_TREE_0)?;
        let out = &port::tree(input)?;
        wire::write_value(w, out, &S_TREE_OUT)?;
        Ok(())
    })
}
