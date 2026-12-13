#![forbid(unsafe_code)]

//! Translator-save route pure cores (body/file pre-checks) plus the
//! POST handler, which writes the allowlisted debug file into the
//! translator logs dir (`<cwd>/logs/translator`, `route.js:22`).

use serde_json::{Value, json};

/// `allowedFiles` (`route.js:13`, same list as load).
pub const ALLOWED_FILES: &[&str] = &[
    "1_req_client.json",
    "2_req_source.json",
    "3_req_openai.json",
    "4_req_target.json",
    "5_res_provider.txt",
    "6_res_openai.txt",
    "7_res_client.txt",
    "7_res_client.json",
];

/// POST pre-checks (`route.js:8-20`): `{"success": false, "error": …}`
/// or `null` when the write may proceed. `content === undefined`
/// (absent) fails; `null`/empty string are writable in JS.
pub fn save_precheck(body: &Value) -> Option<Value> {
    let file = body.get("file");
    let file_ok = file.is_some_and(|f| match f {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        _ => true,
    });
    if !file_ok || !body.as_object().is_some_and(|o| o.contains_key("content")) {
        return Some(json!({"success": false, "error": "File and content required"}));
    }
    let name = file.and_then(Value::as_str).unwrap_or_default();
    if !ALLOWED_FILES.contains(&name) {
        return Some(json!({"success": false, "error": "Invalid file name"}));
    }
    None
}

/// Default translator logs dir (`route.js:22`):
/// `<cwd>/logs/translator` (created when missing).
pub fn default_logs_dir() -> std::path::PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
        .join("logs")
        .join("translator")
}

/// POST handler over an explicit directory (`route.js:8-34`):
/// pre-check failures return the `{success: false, error}`
/// envelope as `Ok`; only an unexpected IO failure is an `Err`
/// (JS 500). Non-string `content` is stringified, as the server
/// does for the same route.
pub fn post_to(dir: &std::path::Path, body: &Value) -> Result<Value, String> {
    if let Some(err) = save_precheck(body) {
        return Ok(err);
    }
    let file = body.get("file").and_then(Value::as_str).unwrap_or_default();
    let content = body.get("content").unwrap();
    let content_str = match content {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    match std::fs::write(dir.join(file), content_str.as_bytes()) {
        Ok(()) => Ok(json!({"success": true})),
        Err(e) => Err(e.to_string()),
    }
}

/// POST handler (`route.js:8-34`): writes into the default logs dir.
pub async fn post(request: Value) -> Result<Value, String> {
    post_to(&default_logs_dir(), &request)
}
