// ===== `rust/api-keys` (micro-crate `api-keys`) =====
//! Pure core of `src/app/api/keys/route.js`: POST `name` validation
//! (`route.js:24`). GET/POST handlers need DB.

use serde_json::{Map, Value, json};

/// JS truthiness for a JSON value (`!name`): falsy = null/absent,
/// `false`, `0`, `""` (and NaN, unrepresentable in JSON).
fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None => false,
        Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// POST validation core (`route.js:21-26`): destructures `name` from
/// the body and rejects falsy names. On success returns the name
/// value verbatim (JS passes it uncoerced to `createApiKey`).
/// Returns `{"error": "Name is required"}` on failure.
pub fn validate_create_key_name(body: &Value) -> Value {
    let name = body.get("name");
    if !js_truthy(name) {
        return json!({"error": "Name is required"});
    }
    json!({"name": name.cloned().unwrap_or(Value::Null)})
}

/// POST success-response shaping (`route.js:32-37`): picks
/// `key/name/id/machineId` from the created key. IO needs DB.
pub fn shape_created_key(created: &Value) -> Value {
    json!({
        "key": created.get("key").cloned().unwrap_or(Value::Null),
        "name": created.get("name").cloned().unwrap_or(Value::Null),
        "id": created.get("id").cloned().unwrap_or(Value::Null),
        "machineId": created.get("machineId").cloned().unwrap_or(Value::Null),
    })
}

/// GET handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/lib.rs implements GET /api/keys against the SQLite store"
)]
pub async fn get() -> Result<Value, String> {
    Err("server-wired: crates/server implements GET /api/keys".into())
}

/// POST handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/lib.rs implements POST /api/keys against the SQLite store"
)]
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements POST /api/keys".into())
}

// ===== `rust/api-keys-id` (micro-crate `api-keys-id`) =====
// Pure core of `src/app/api/keys/[id]/route.js`: PUT update
// shaping (`route.js:32-38`). `validateKeyAccessInput` is already
// ported in `rust/shared-utils` and is NOT duplicated here — the
// already-checked access value is passed in. GET/PUT/DELETE
// handlers need DB.

/// PUT update shaping (`route.js:32-38`): builds `updateData` from
/// the fields present (`!== undefined`) in the body. `isActive` is
/// copied verbatim; `access` is replaced by the pre-validated value
/// (`checked.value` from `validateKeyAccessInput`, shared-utils).
/// `access_checked` is only consulted when `access` is present.
pub fn shape_key_update(body: &Value, access_checked: Option<&Value>) -> Value {
    let mut update = Map::new();
    if let Some(v) = body.get("isActive")
        && !v.is_null()
    {
        update.insert("isActive".into(), v.clone());
    }
    if let Some(v) = body.get("access")
        && !v.is_null()
        && let Some(checked) = access_checked
    {
        update.insert("access".into(), checked.clone());
    }
    Value::Object(update)
}

/// Existing-key check verdict (`route.js:28-30,55-57`): a falsy
/// stored key means 404 `"Key not found"`. Pass the looked-up key
/// (or null) in; returns the error object or null when found.
pub fn key_not_found_error(existing: Option<&Value>) -> Option<Value> {
    // JS `!key`: null/absent/false/0/"" are all "not found".
    let falsy = match existing {
        None | Some(Value::Null) | Some(Value::Bool(false)) => true,
        Some(Value::String(s)) => s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() == Some(0.0),
        _ => false,
    };
    if falsy {
        Some(json!({"error": "Key not found"}))
    } else {
        None
    }
}

/// GET handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server implements GET /api/keys/:id against the SQLite store"
)]
pub async fn get_keys_id(request: Value, arg1: Value) -> Result<Value, String> {
    let _ = (&request, &arg1);
    Err("server-wired: crates/server implements GET /api/keys/:id".into())
}

/// PUT handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server implements PUT /api/keys/:id against the SQLite store"
)]
pub async fn put(request: Value, arg1: Value) -> Result<Value, String> {
    let _ = (&request, &arg1);
    Err("server-wired: crates/server implements PUT /api/keys/:id".into())
}

/// DELETE handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server implements DELETE /api/keys/:id against the SQLite store"
)]
pub async fn delete(request: Value, arg1: Value) -> Result<Value, String> {
    let _ = (&request, &arg1);
    Err("server-wired: crates/server implements DELETE /api/keys/:id".into())
}
