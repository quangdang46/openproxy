#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

fn js_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn first_truthy<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .filter_map(|k| obj.get(*k))
        .find(|v| js_truthy(Some(v)))
}

/// Body normalization (`route.js:32-48`), same as codex bulk-import.
pub fn normalize_accounts(body: &Value) -> Result<Vec<Value>, String> {
    let accounts: Option<Vec<Value>> = if body.is_array() {
        Some(body.as_array().unwrap().clone())
    } else if body.is_object() {
        match body.get("accounts") {
            Some(Value::Array(items)) => Some(items.clone()),
            _ => Some(vec![body.clone()]),
        }
    } else {
        None
    };
    match accounts {
        Some(v) if !v.is_empty() => Ok(v),
        _ => Err("No accounts provided".to_string()),
    }
}

/// Per-item shaping (`route.js:57-100`). `decoded_email` is the
/// caller's `decodeXaiIdTokenEmail(idToken) ||
/// extractEmailFromAccessToken(accessToken)` result (or `null`).
/// Returns the `createProviderConnection` payload minus the DB
/// write; `expiresAtMs` carries `now_ms + expiresIn*1000` when the
/// JS would compute `expiresAt` (`:79-81`).
pub fn shape_grok_account(
    raw: &Value,
    decoded_email: Option<&Value>,
    now_ms: i64,
) -> Result<Value, String> {
    if !raw.is_object() {
        return Err("Item is not an object".to_string());
    }
    let access_token = first_truthy(raw, &["access_token", "accessToken"]).cloned();
    let refresh_token = first_truthy(raw, &["refresh_token", "refreshToken"]).cloned();
    let id_token = first_truthy(raw, &["id_token", "idToken"]).cloned();
    let mut email = raw.get("email").filter(|v| js_truthy(Some(v))).cloned();
    match access_token {
        Some(Value::String(_)) => {}
        _ => return Err("Missing access_token / accessToken".to_string()),
    }
    let access_token = access_token.unwrap();
    if email.is_none() {
        email = decoded_email.filter(|v| js_truthy(Some(v))).cloned();
    }
    let mut expires_at = first_truthy(raw, &["expires_at", "expiresAt"]).cloned();
    let expires_in = first_truthy(raw, &["expires_in", "expiresIn"]).cloned();
    let mut expires_at_ms: Option<i64> = None;
    if expires_at.is_none()
        && let Some(exp) = expires_in.as_ref().and_then(Value::as_f64)
        && exp > 0.0
        && expires_in.as_ref().is_some_and(|v| v.is_number())
    {
        expires_at_ms = Some(now_ms + (exp * 1000.0) as i64);
    }
    // psd = {authMethod, ...(idToken?{idToken}:{}), ...(email?{email}:{}),
    //        ...(raw.providerSpecificData || {})} (:83-88)
    let mut psd = Map::new();
    psd.insert("authMethod".into(), json!("device_code"));
    if js_truthy(id_token.as_ref()) {
        psd.insert("idToken".into(), id_token.clone().unwrap());
    }
    if js_truthy(email.as_ref()) {
        psd.insert("email".into(), email.clone().unwrap());
    }
    if let Some(extra) = raw
        .get("providerSpecificData")
        .filter(|v| js_truthy(Some(v)))
        .and_then(Value::as_object)
    {
        for (k, v) in extra {
            psd.insert(k.clone(), v.clone());
        }
    }
    let display_name = first_truthy(raw, &["displayName", "name"]).cloned();
    let mut payload = Map::new();
    payload.insert("provider".into(), json!("grok-cli"));
    payload.insert("authType".into(), json!("oauth"));
    payload.insert("accessToken".into(), access_token);
    payload.insert("refreshToken".into(), refresh_token.unwrap_or(Value::Null));
    payload.insert("expiresAt".into(), expires_at.take().unwrap_or(Value::Null));
    if let Some(ms) = expires_at_ms {
        payload.insert("expiresAtMs".into(), json!(ms));
    }
    payload.insert("email".into(), email.unwrap_or(Value::Null));
    if let Some(dn) = display_name {
        payload.insert("displayName".into(), dn);
    }
    payload.insert("providerSpecificData".into(), Value::Object(psd));
    payload.insert("testStatus".into(), json!("active"));
    Ok(Value::Object(payload))
}

/// Bulk tally (`route.js:110-115`) over per-item outcomes.
pub fn bulk_results(total: usize, outcomes: &[Result<Value, String>]) -> Value {
    let mut success = 0;
    let mut failed = 0;
    let mut results = Vec::new();
    for (i, outcome) in outcomes.iter().enumerate() {
        match outcome {
            Ok(created) => {
                success += 1;
                results.push(json!({
                    "index": i, "ok": true,
                    "id": created.get("id").cloned().unwrap_or(Value::Null),
                    "email": created.get("email").cloned().unwrap_or(Value::Null),
                }));
            }
            Err(e) => {
                failed += 1;
                results.push(json!({"index": i, "ok": false, "error": e}));
            }
        }
    }
    json!({"total": total, "success": success, "failed": failed, "results": results})
}

/// POST core over an injected store (`route.js:32-115`): normalize
/// accounts, shape each (email from id/access token JWT claims),
/// persist via `createProviderConnection`, tally outcomes.
pub fn post_with_store(
    store: &crate::handler_seam::SqliteStore,
    request: &Value,
) -> Result<Value, String> {
    let body = crate::handler_seam::request_body(request);
    let accounts = normalize_accounts(&body)?;
    let now_ms = crate::entropy::now_ms() as i64;
    let outcomes: Vec<Result<Value, String>> = accounts
        .iter()
        .map(|raw| {
            let decoded = ["idToken", "id_token", "accessToken", "access_token"]
                .iter()
                .find_map(|k| raw.get(k).and_then(Value::as_str))
                .and_then(crate::handler_seam::jwt_email)
                .map(Value::String);
            let payload = shape_grok_account(raw, decoded.as_ref(), now_ms)?;
            store.create_provider_connection(&crate::handler_seam::finalize_connection_payload(
                payload,
            ))
        })
        .collect();
    Ok(bulk_results(accounts.len(), &outcomes))
}

/// POST handler — real store write.
pub async fn post(request: Value) -> Result<Value, String> {
    post_with_store(&crate::handler_seam::open_default_store()?, &request)
}
