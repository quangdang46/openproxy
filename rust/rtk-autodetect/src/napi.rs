//! NAPI bindings for `open-sse/rtk/autodetect.js`, preserved verbatim
//! from the rust-anything scaffold for the `napi-compat` transition
//! feature. Regenerate-era code — do not extend; scheduled for
//! deletion with the feature (see `Cargo.toml`).

use napi_derive::napi;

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

/// `autoDetectFilterName(text)` — returns the filter name the JS
/// `autoDetectFilter` would select (`"git-log"`, `"git-diff"`, …) or `null`.
/// The JS adapter maps the name back to the filter function.
#[napi(js_name = "autoDetectFilterName")]
pub fn auto_detect_filter_name(text: String) -> napi::Result<String> {
    run(move || {
        let text = crate::js::from_json(&text)?;
        let out = port::auto_detect_filter_name(text)?;
        crate::js::to_json(&out)
    })
}
