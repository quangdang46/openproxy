#![forbid(unsafe_code)]

use serde_json::{Map, Value};

/// `PROVIDER_DEFAULTS.format` (`schema.js:54`).
pub const DEFAULT_FORMAT: &str = "openai";

/// `OAUTH_INJECT_FIELDS` (`index.js:9`).
pub const OAUTH_INJECT_FIELDS: &[&str] = &["clientId", "clientSecret", "tokenUrl"];

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `buildTransport(transport, oauth)` (`index.js:12`): shallow
/// copy, fill `format` when falsy, inject oauth fields only where
/// the transport field is `undefined` (absent).
pub fn build_transport(transport: &Value, oauth: Option<&Value>) -> Value {
    let mut t: Map<String, Value> = match transport.as_object() {
        Some(o) => o.clone(),
        None => Map::new(),
    };
    let format_missing = t.get("format").is_none_or(|v| !truthy(v));
    if format_missing {
        t.insert("format".to_string(), Value::String(DEFAULT_FORMAT.into()));
    }
    if let Some(oauth_obj) = oauth.and_then(Value::as_object) {
        for f in OAUTH_INJECT_FIELDS {
            if !t.contains_key(*f)
                && let Some(v) = oauth_obj.get(*f)
            {
                t.insert((*f).to_string(), v.clone());
            }
        }
    }
    Value::Object(t)
}
