//! NAPI bindings for `open-sse/rtk/systemInject.js`, preserved verbatim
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

/// `injectSystemPromptEdits` — adapter export returning `{ edits }`;
/// `{"op":"set","path","value"}` assigns a property,
/// `{"op":"insert","path","index","value"}` splices into the array at `path`.
#[napi(js_name = "injectSystemPromptEdits")]
pub fn inject_system_prompt_edits(
    body: String,
    format: String,
    prompt: String,
) -> napi::Result<String> {
    run(move || {
        let body = crate::js::from_json(&body)?;
        let format = crate::js::from_json(&format)?;
        let prompt = crate::js::from_json(&prompt)?;
        let out = port::inject_system_prompt_edits(body, format, prompt)?;
        crate::js::to_json(&out)
    })
}
