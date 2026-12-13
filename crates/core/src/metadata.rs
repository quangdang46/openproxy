#![forbid(unsafe_code)]

//! Pure helpers ported from `src/app/api/auth/saml/metadata/route.js`
//! (the error XML string and the response header sets); the settings
//! read and `generateSamlMetadata` (samlify SP metadata generation,
//! `src/lib/auth/saml.js:169-172`) stay JS.

use serde_json::{Map, Value, json};

/// Success headers (`route.js:12-15`).
pub fn success_headers() -> Map<String, Value> {
    let mut h = Map::new();
    h.insert("Content-Type".into(), json!("application/xml"));
    h.insert("Cache-Control".into(), json!("no-cache"));
    h
}

/// Error headers (`route.js:20-22`).
pub fn error_headers() -> Map<String, Value> {
    let mut h = Map::new();
    h.insert("Content-Type".into(), json!("application/xml"));
    h
}

/// Error XML body (`route.js:18`): the error message, or
/// `"Failed to generate metadata"` when empty.
pub fn error_body(message: &str) -> String {
    let msg = if message.is_empty() {
        "Failed to generate metadata"
    } else {
        message
    };
    format!("<?xml version=\"1.0\"?><Error>{msg}</Error>")
}

/// GET handler (`route.js`): origin from `request.url`/`origin`,
/// settings from `request.settings` (else read from the default DB
/// store, like `getSettings()`), metadata XML via the ported
/// `generateSamlMetadata` in `lib_auth`. Errors shape to the
/// oracle 500 XML body instead of propagating.
pub async fn get(request: Value) -> Result<Value, String> {
    let origin = request
        .get("origin")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            request
                .get("url")
                .and_then(Value::as_str)
                .and_then(|u| url::Url::parse(u).ok())
                .map(|u| u.origin().ascii_serialization())
        })
        .unwrap_or_default();
    let settings = match request.get("settings") {
        Some(s) if s.is_object() => s.clone(),
        _ => openproxy_db::sqlite_store::SqliteStore::open(&crate::xiaomi_key::default_db_path())
            .and_then(|store| store.get_settings())
            .unwrap_or_else(|_| json!({})),
    };
    match crate::lib_auth::generate_saml_metadata(origin, &settings) {
        Ok(xml) => Ok(json!({
            "status": 200,
            "headers": Value::Object(success_headers()),
            "body": xml,
        })),
        Err(e) => Ok(json!({
            "status": 500,
            "headers": Value::Object(error_headers()),
            "body": error_body(&e),
        })),
    }
}
