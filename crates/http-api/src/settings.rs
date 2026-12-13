// ===== `rust/api-antigravity-mitm-alias` (micro-crate `api-antigravity-mitm-alias`) =====
//! Pure cores ported from
//! `src/app/api/cli-tools/antigravity-mitm/alias/route.js`
//! (request validation, DNS gate verdict, mapping filter with
//! trim); alias DB read/write and DNS status IO stay JS.

use serde_json::{Value, json};

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        _ => serde_json::to_string(v).unwrap_or_default(),
    }
}

/// GET success envelope (`route.js:14`): `{aliases}` passthrough.
pub fn aliases_body(aliases: &Value) -> Value {
    json!({"aliases": aliases})
}

/// GET catch body (`route.js:17`).
pub fn fetch_error_body() -> (u16, Value) {
    (500, json!({"error": "Failed to fetch aliases"}))
}

/// PUT validation (`route.js:26-28`): `!tool || !mappings ||
/// typeof mappings !== "object"` — JS `typeof null === "object"`,
/// so null mappings pass this gate exactly as in JS.
pub fn validate_put_input(body: &Value) -> Result<(String, Value), (u16, Value)> {
    let tool_ok = truthy(body.get("tool"));
    let mappings = body.get("mappings");
    let mappings_ok = matches!(
        mappings,
        Some(Value::Object(_)) | Some(Value::Array(_)) | Some(Value::Null)
    );
    if !tool_ok || !mappings_ok {
        return Err((400, json!({"error": "tool and mappings required"})));
    }
    let tool = match body.get("tool") {
        Some(Value::String(s)) => s.clone(),
        Some(v) => js_string(v),
        None => String::new(),
    };
    Ok((tool, mappings.cloned().unwrap_or(Value::Null)))
}

/// DNS gate (`route.js:31-37`): verdict over the already-read
/// MITM status (`dnsStatus[tool]` truthiness).
pub fn dns_gate(tool: &str, dns_status: &Value) -> Result<(), (u16, Value)> {
    let ok = dns_status.get(tool).is_some_and(|v| truthy(Some(v)));
    if ok {
        Ok(())
    } else {
        Err((
            403,
            json!({"error": format!("DNS must be enabled for {tool} before editing model mappings")}),
        ))
    }
}

/// Mapping filter (`route.js:39-44`): keeps entries whose model
/// trims non-empty; stored value is the trimmed string.
/// Non-object mappings yield `{}` here (JS `Object.entries(null)`
/// throws into the route catch → save-error 500).
pub fn filter_mappings(mappings: &Value) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(obj) = mappings.as_object() {
        for (alias, model) in obj {
            if let Some(m) = model.as_str() {
                let t = m.trim();
                if !t.is_empty() {
                    out.insert(alias.clone(), json!(t));
                }
            }
        }
    }
    Value::Object(out)
}

/// PUT catch body (`route.js:51`).
pub fn save_error_body() -> (u16, Value) {
    (500, json!({"error": "Failed to save aliases"}))
}

/// GET handler — IO; stays JS.
#[deprecated(
    note = "server-wired: crates/server/src/cli_tools_extra_routes.rs antigravity_mitm_alias_get implements GET /api/cli-tools/antigravity-mitm/alias"
)]
pub async fn get(request: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = (&request, &mut *stdout);
    Err(
        "server-wired: crates/server implements GET /api/cli-tools/antigravity-mitm/alias"
            .to_string(),
    )
}

/// PUT handler — IO; stays JS.
#[deprecated(
    note = "server-wired: crates/server/src/cli_tools_extra_routes.rs antigravity_mitm_alias_put implements PUT /api/cli-tools/antigravity-mitm/alias"
)]
pub async fn put(request: Value, stdout: &mut String) -> Result<Value, String> {
    let _ = (&request, &mut *stdout);
    Err(
        "server-wired: crates/server implements PUT /api/cli-tools/antigravity-mitm/alias"
            .to_string(),
    )
}
