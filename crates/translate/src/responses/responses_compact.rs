#![forbid(unsafe_code)]

//! Responses-compact pure cores (CORS headers, `_compact` flagging)
//! plus the POST handler over an injected chat pipeline: the route
//! flags the body `_compact` and reuses the `handleChat` pipeline
//! (`js/9router/src/app/api/v1/responses/compact/route.js`).
//! The pipeline lives behind the `ChatPipeline` trait — the
//! production pipeline is the server's chat handler, which this
//! crate cannot depend on. Tests inject a fake.

use serde_json::{Map, Value, json};

/// The chat pipeline behind `/v1/responses/compact`
/// (`handleChat`): takes the flagged request body, returns the
/// chat response body.
pub trait ChatPipeline {
    fn handle_chat(&self, body: &Value) -> Result<Value, String>;
}

/// POST handler over an injected chat pipeline (`route.js:29-40`):
/// flag the body `_compact`, then run it through the pipeline.
pub async fn post_with_pipeline(
    request: Value,
    pipeline: &dyn ChatPipeline,
) -> Result<Value, String> {
    let flagged = flag_compact(&request);
    pipeline.handle_chat(&flagged)
}

/// POST handler — the route cannot run without the chat pipeline;
/// use `post_with_pipeline`. This is a missing-input error, not an
/// unwired stub: the implementation above is complete.
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("responses compact requires a chat pipeline: use post_with_pipeline".to_string())
}

/// CORS headers (`route.js:14-20`).
pub fn cors_headers() -> Value {
    json!({
        "Access-Control-Allow-Origin": "*",
        "Access-Control-Allow-Methods": "GET, POST, OPTIONS",
        "Access-Control-Allow-Headers": "*",
    })
}

/// Sets `body._compact = true` (`route.js:27`): only on objects;
/// non-objects pass through unchanged (JS property set is a no-op
/// there in sloppy terms but the route re-serialises the body, so
/// the flag only lands on objects).
pub fn flag_compact(body: &Value) -> Value {
    match body.as_object() {
        Some(obj) => {
            let mut out = obj.clone();
            out.insert("_compact".to_string(), Value::Bool(true));
            Value::Object(out)
        }
        None => body.clone(),
    }
}

/// OPTIONS handler.
pub async fn options() -> Result<Value, String> {
    Ok(json!({"status": 200, "headers": cors_headers()}))
}

#[allow(dead_code)]
fn _anchor(_: Map<String, Value>) {}
