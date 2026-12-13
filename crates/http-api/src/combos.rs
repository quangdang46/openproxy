// ===== `rust/api-combos` (micro-crate `api-combos`) =====
//! Pure core of `src/app/api/combos/route.js`: name validation
//! (`route.js:7,26-33`) and POST body shaping (`route.js:41`).
//! GET/POST handlers need DB.

use serde_json::{Map, Value, json};

/// `VALID_NAME_REGEX = /^[a-zA-Z0-9_.\-]+$/` (`route.js:7`).
/// JS `RegExp.test` coerces its argument via `String()` first.
pub fn valid_combo_name(name: &Value) -> bool {
    let s = match name {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => return false,
    };
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

/// JS truthiness (`!name`): falsy = null/absent, `false`, `0`, `""`.
fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None => false,
        Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// POST validation core (`route.js:26-33`): required-name check,
/// then format check. Duplicate-name check (`route.js:36-39`) is
/// DB IO and needs DB. Returns the error object or null.
pub fn validate_combo_name(body: &Value) -> Option<Value> {
    let name = body.get("name");
    if !js_truthy(name) {
        return Some(json!({"error": "Name is required"}));
    }
    if !valid_combo_name(name.unwrap()) {
        return Some(json!({"error": "Name can only contain letters, numbers, -, _ and ."}));
    }
    None
}

/// Duplicate-name verdict (`route.js:36-39`): a truthy existing
/// combo means `"Combo name already exists"`.
pub fn combo_duplicate_error_create(existing: Option<&Value>) -> Option<Value> {
    if js_truthy(existing) {
        Some(json!({"error": "Combo name already exists"}))
    } else {
        None
    }
}

/// POST body shaping (`route.js:41`): `{ name, models: models || [], kind: kind || null }`.
pub fn shape_create_combo(body: &Value) -> Value {
    let models = match body.get("models") {
        Some(v) if js_truthy(Some(v)) => v.clone(),
        _ => Value::Array(vec![]),
    };
    let kind = match body.get("kind") {
        Some(v) if js_truthy(Some(v)) => v.clone(),
        _ => Value::Null,
    };
    let mut m = Map::new();
    m.insert(
        "name".into(),
        body.get("name").cloned().unwrap_or(Value::Null),
    );
    m.insert("models".into(), models);
    m.insert("kind".into(), kind);
    Value::Object(m)
}

/// GET handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/lib.rs implements GET /api/combos against the SQLite store"
)]
pub async fn get() -> Result<Value, String> {
    Err("server-wired: crates/server implements GET /api/combos".into())
}

/// POST handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server/src/lib.rs implements POST /api/combos against the SQLite store"
)]
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err("server-wired: crates/server implements POST /api/combos".into())
}

// ===== `rust/combos-id` (micro-crate `combos-id`) =====
// Pure core of `src/app/api/combos/[id]/route.js`: PUT name
// validation (`route.js:6,32-35`), duplicate verdict excluding
// self (`route.js:39-41`), and rotation-reset name selection
// (`route.js:53-54,74`). Handlers need DB.

/// PUT format check (`route.js:32-35`): only when `body.name` is
/// truthy. Duplicate check is DB IO (needs DB); see
/// `combo_duplicate_error_update`. Returns the error object or null.
pub fn validate_update_name(body: &Value) -> Option<Value> {
    let name = body.get("name");
    if js_truthy(name) && !valid_combo_name(name.unwrap()) {
        return Some(json!({"error": "Name can only contain letters, numbers, -, _ and ."}));
    }
    None
}

/// Duplicate verdict (`route.js:39-41`): existing combo with a
/// different id (`existing.id !== id`, strict) blocks the rename;
/// same-id or no existing combo is fine.
pub fn combo_duplicate_error_update(existing: Option<&Value>, id: &Value) -> Option<Value> {
    let existing = existing?;
    if js_truthy(Some(existing)) && existing.get("id") != Some(id) {
        return Some(json!({"error": "Combo name already exists"}));
    }
    None
}

/// Rotation-reset names after PUT (`route.js:53-54`): the previous
/// name (when truthy) and the new name when it differs from the
/// previous one. The server combo handlers perform the resets via
/// `search_combo::reset_combo_rotation_names` after a successful PUT.
pub fn rotation_reset_names(prev: Option<&Value>, combo: &Value) -> Vec<Value> {
    let mut names = Vec::new();
    let prev_name = prev.and_then(|p| p.get("name"));
    if js_truthy(prev_name) {
        names.push(prev_name.unwrap().clone());
    }
    let new_name = combo.get("name");
    if js_truthy(new_name) && new_name != prev_name {
        names.push(new_name.unwrap().clone());
    }
    names
}

/// Rotation-reset name after DELETE (`route.js:74`): `prev?.name`
/// when truthy.
pub fn delete_reset_name(prev: Option<&Value>) -> Option<Value> {
    let name = prev.and_then(|p| p.get("name"));
    if js_truthy(name) { name.cloned() } else { None }
}

/// GET handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server implements GET /api/combos/:id against the SQLite store"
)]
pub async fn get_combos_id(request: Value, arg1: Value) -> Result<Value, String> {
    let _ = (&request, &arg1);
    Err("server-wired: crates/server implements GET /api/combos/:id".into())
}

/// PUT handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server implements PUT /api/combos/:id against the SQLite store"
)]
pub async fn put(request: Value, arg1: Value) -> Result<Value, String> {
    let _ = (&request, &arg1);
    Err("server-wired: crates/server implements PUT /api/combos/:id".into())
}

/// DELETE handler — needs DB.
#[deprecated(
    note = "server-wired: crates/server implements DELETE /api/combos/:id against the SQLite store"
)]
pub async fn delete(request: Value, arg1: Value) -> Result<Value, String> {
    let _ = (&request, &arg1);
    Err("server-wired: crates/server implements DELETE /api/combos/:id".into())
}
