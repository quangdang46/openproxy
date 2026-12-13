#![forbid(unsafe_code)]

//! Translator-load route pure cores (file allowlist pre-check) plus
//! the GET handler, which reads the allowlisted debug file out of
//! the translator logs dir (`<cwd>/logs/translator`, `route.js:24`).

use serde_json::{Value, json};

/// `allowedFiles` (`route.js:12`).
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

/// GET pre-checks (`route.js:8-22`): `{"success": false, "error": …}`
/// (HTTP 400) or `null` when the file may be read. Mirrors the JS
/// `!file` falsy check (empty string counts as missing).
pub fn load_precheck(file: Option<&str>) -> Option<Value> {
    match file {
        None | Some("") => Some(json!({"success": false, "error": "File parameter required"})),
        Some(f) if !ALLOWED_FILES.contains(&f) => {
            Some(json!({"success": false, "error": "Invalid file name"}))
        }
        Some(_) => None,
    }
}

/// Default translator logs dir (`route.js:24`):
/// `<cwd>/logs/translator`.
pub fn default_logs_dir() -> std::path::PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
        .join("logs")
        .join("translator")
}

/// GET handler over an explicit directory (`route.js:8-35`):
/// pre-check failure and a missing file return the `{success:
/// false, error}` envelope as `Ok`; only an unexpected IO failure
/// is an `Err` (JS 500).
pub fn get_from(dir: &std::path::Path, file: &str) -> Result<Value, String> {
    if let Some(err) = load_precheck(Some(file)) {
        return Ok(err);
    }
    match std::fs::read_to_string(dir.join(file)) {
        Ok(content) => Ok(json!({"success": true, "content": content})),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(json!({"success": false, "error": "File not found"}))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// GET handler (`route.js:8-35`): reads `request["file"]` (or
/// `request["query"]["file"]`) out of the default logs dir.
pub async fn get(request: Value) -> Result<Value, String> {
    let file = request
        .get("file")
        .and_then(Value::as_str)
        .or_else(|| {
            request
                .get("query")
                .and_then(|q| q.get("file"))
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    get_from(&default_logs_dir(), file)
}
