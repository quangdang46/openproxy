//! JS bindings for `open-sse/shared/qoder/cosy.js`: generated from the signatures in `port.rs` by rust-anything.
//! Regenerate with `rust-anything refresh` after changing them.

use napi_derive::napi;

pub mod js;
pub mod port;
pub mod utf16;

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

/// `generateMachineId`.
#[napi(js_name = "generateMachineId")]
pub fn generate_machine_id(entropy: String) -> napi::Result<String> {
    run(move || {
        let entropy = crate::js::from_json(&entropy)?;
        let out = port::generate_machine_id(entropy)?;
        crate::js::to_json(&out)
    })
}

/// `deriveMachineId`.
#[napi(js_name = "deriveMachineId")]
pub fn derive_machine_id(seed: String, entropy: String) -> napi::Result<String> {
    run(move || {
        let seed = crate::js::from_json(&seed)?;
        let entropy = crate::js::from_json(&entropy)?;
        let out = port::derive_machine_id(seed, entropy)?;
        crate::js::to_json(&out)
    })
}

/// `buildCosyHeaders`.
#[napi(js_name = "buildCosyHeaders")]
pub fn build_cosy_headers(
    body: String,
    request_url: String,
    creds: String,
    entropy: String,
) -> napi::Result<String> {
    run(move || {
        let body = crate::js::from_json(&body)?;
        let request_url = crate::js::from_json(&request_url)?;
        let creds = crate::js::from_json(&creds)?;
        let entropy = crate::js::from_json(&entropy)?;
        let out = port::build_cosy_headers(body, request_url, creds, entropy)?;
        crate::js::to_json(&out)
    })
}
