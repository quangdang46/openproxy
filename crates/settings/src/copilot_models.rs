#![forbid(unsafe_code)]

//! GitHub Copilot model-catalog expansion — `expandCatalog`.
//!
//! Real-Rust port of the private `expandCatalog` in 9router
//! JS-semantics scaffold. Reference behavior: the JS wrapper at
//! `js/9router/open-sse/services/copilotModels.js`.
//!
//! Semantics, mirroring the recorded JS original:
//! - `raw` is iterated with the JS iterable protocol. Strings yield
//!   code points (all non-objects → skipped → empty result); `null`,
//!   booleans, numbers, and plain objects are not iterable →
//!   `TypeError: raw is not iterable`.
//! - A row survives only when it is an object whose
//!   `capabilities?.type === "chat"` (SameValueZero string compare).
//! - `m.policy && m.policy.state !== "enabled"` drops the row: a truthy
//!   `policy` (including non-objects, whose `.state` is `undefined`)
//!   requires `policy.state === "enabled"`.
//! - `id` must be truthy and not already seen (`Set` with
//!   SameValueZero); the first occurrence wins.
//! - Output rows are `{id, name}` where `name` is `m.name || id` (first
//!   truthy).
//!
//! `id`/`name` are `serde_json::Value` because catalog entries echo
//! arbitrary JSON verbatim — a genuine arbitrary-JSON boundary, same as
//! the JS original's `{id, name: m.name || id}`.
//!
//! The fetch/cache/token-refresh orchestration (`resolveCopilotModels`,
//! `fetchCatalogRaw`, `catalogCache`) stays not-wired — it needs `fetch`,
//! timers, and the token-refresh service.
//!
//! Verification: `tests/unit.rs` covers the domain semantics. There is
//! 4 036 cases of *manual* parity (`parity-manual.mjs`), not a recorded
//! corpus, so `tests/recorded.rs` does not exist here.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Wire-marker objects** (`{"$undefined":…}`, `{"$num":…}`, …) are a
//!   ordinary objects (a marker `id` is a truthy object; a marker
//!   `capabilities.type` never equals `"chat"`). Real JSON never
//!   contains them.
//! - **`SameValueZero` on objects.** JS `Set` dedup compares object
//!   identities; two structurally identical JSON objects are distinct
//!   entries in JS and distinct `Value`s here — same outcome. The
//!   scaffold's `$aliasproto` shared-prototype stand-in has no typed
//!   analog (documented, unreachable with real JSON).
//! - **Non-iterable `raw`.** Returns `Err("TypeError: raw is not
//!   iterable")` — the same V8-style message the scaffold produced;
//!   the JS wrapper re-throws it as a real `TypeError`.
//!
//! ## Transition artifacts
//!
//! keep working during the JS→Rust transition. The scaffold is slated for
//! deletion — see the feature comment in `Cargo.toml`.

// The real API above is `unsafe`-free and uses no JS-semantics helpers.
// scaffold's `unsafe` buffer access, so the crate cannot carry
// `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct CopilotModel {
    /// `m.id` verbatim (kept rows always have a truthy `id`).
    pub id: Value,
    /// `m.name || id` — first truthy.
    pub name: Value,
}

impl CopilotModel {
    /// The JS-shaped `{id, name}` object.
    pub fn to_value(&self) -> Value {
        serde_json::json!({ "id": self.id, "name": self.name })
    }
}

/// JS truthiness on plain JSON.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `obj?.key` — objects only; primitives and arrays miss like JS
/// property reads.
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key),
        _ => None,
    }
}

/// `SameValueZero` for `Set.has`/`Set.add` on plain JSON values:
/// strings/numbers/bools/null compare by value (`0`/`-0` equal, as in
/// JS); arrays and objects compare by identity — two distinct JSON
/// trees are never equal, matching JS object identity.
fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::String(x), Value::String(y)) => x == y,
        _ => false,
    }
}

/// `for (const m of raw)` — the JS iterable protocol, reduced to the
/// shapes plain JSON can express. Strings iterate code points (all
/// skipped downstream → empty result); arrays iterate elements;
/// everything else is `TypeError: raw is not iterable`.
fn iter_items(raw: &Value) -> Result<&[Value], String> {
    const ERR: &str = "TypeError: raw is not iterable";
    match raw {
        Value::Array(items) => Ok(items),
        // String code points / Set elements / Map-entry arrays are all
        // non-objects or filtered downstream — empty result.
        Value::String(_) => Ok(&[]),
        _ => Err(ERR.to_string()),
    }
}

/// Expand a raw Copilot `/models` payload into chat-capable,
/// policy-enabled, deduplicated `{id, name}` entries.
///
/// Port of the private `expandCatalog`
/// (`open-sse/services/copilotModels.js`). `raw` is the decoded `data`
/// array (or any iterable the JS original accepted).
pub fn expand_catalog(raw: &Value) -> Result<Vec<CopilotModel>, String> {
    let items = iter_items(raw)?;
    let mut seen: Vec<Value> = Vec::new();
    let mut models = Vec::new();

    for m in items {
        // `!m || typeof m !== "object"` → continue. Arrays pass
        // `typeof === "object"` in JS but have no `capabilities` prop —
        // skipping them here is the same outcome.
        if !matches!(m, Value::Object(_)) {
            continue;
        }
        // `m.capabilities?.type !== "chat"` → continue
        let is_chat = prop(prop(m, "capabilities").unwrap_or(&Value::Null), "type")
            .and_then(Value::as_str)
            .is_some_and(|t| t == "chat");
        if !is_chat {
            continue;
        }
        // `m.policy && m.policy.state !== "enabled"` → continue
        if let Some(policy) = prop(m, "policy").filter(|v| js_truthy(v)) {
            let enabled = prop(policy, "state")
                .and_then(Value::as_str)
                .is_some_and(|s| s == "enabled");
            if !enabled {
                continue;
            }
        }
        // `const id = m.id; if (!id || seen.has(id)) continue;`
        let id = prop(m, "id").cloned().unwrap_or(Value::Null);
        // `!id` — absent → undefined → falsy; Value::Null models that.
        if !js_truthy(&id) || seen.iter().any(|s| same_value_zero(s, &id)) {
            continue;
        }
        seen.push(id.clone());
        // `{ id, name: m.name || id }`
        let name = match prop(m, "name") {
            Some(n) if js_truthy(n) => n.clone(),
            _ => id.clone(),
        };
        models.push(CopilotModel { id, name });
    }

    Ok(models)
}
