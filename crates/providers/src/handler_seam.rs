#![forbid(unsafe_code)]

//! Shared seams for the route-handler / executor IO cores: the real
//! SQLite store (same path resolution as the server binary) and an
//! HTTP transport descriptor executed with reqwest, injectable in
//! tests as a closure over `{method,url,headers,body}` ->
//! `{status, json, text}`.

use openproxy_core::upstream_body::{MAX_UPSTREAM_BODY_BYTES, read_text_capped};
use serde_json::{Map, Value, json};

pub use openproxy_db::sqlite_store::SqliteStore;

/// Open the product database exactly like `crates/server/src/main.rs`:
/// `DATA_DIR` (else `~/.9router` via the db crate), preferring
/// `openproxy.db`, falling back to the JS layout `db/data.sqlite`.
pub fn open_default_store() -> Result<SqliteStore, String> {
    let dir = openproxy_db::sqlite_store::data_dir();
    let preferred = dir.join("openproxy.db");
    let js_layout = dir.join("db").join("data.sqlite");
    let path = if preferred.exists() || !js_layout.exists() {
        preferred
    } else {
        js_layout
    };
    SqliteStore::open(&path)
}

/// Body of a handler `request` value: `request.body` / `request.json`
/// when present, else the request itself (hosts pass either shape).
pub fn request_body(request: &Value) -> Value {
    for key in ["body", "json", "data"] {
        if let Some(v) = request.get(key)
            && (v.is_object() || v.is_array())
        {
            return v.clone();
        }
    }
    request.clone()
}

/// Route id from `arg1` (string or `{id}`/`{params:{id}}`) or the
/// request (`id`/`providerId`/`connectionId`/`params.id`).
pub fn request_id(request: &Value, arg1: &Value) -> Option<String> {
    let from = |v: &Value| -> Option<String> {
        match v {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            Value::Object(_) => ["id", "providerId", "connectionId"]
                .iter()
                .find_map(|k| v.get(k).and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    v.get("params")
                        .and_then(|p| p.get("id"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                }),
            _ => None,
        }
    };
    from(arg1).or_else(|| from(request))
}

/// Injectable HTTP transport: descriptor in, `{status,json,text}` out.
pub type Transport<'a> = &'a dyn Fn(&Value) -> Result<Value, String>;

/// Build a transport descriptor.
pub fn http_request(method: &str, url: &str, headers: Value, body: Option<Value>) -> Value {
    let mut o = Map::new();
    o.insert("method".into(), json!(method));
    o.insert("url".into(), json!(url));
    o.insert("headers".into(), headers);
    if let Some(b) = body {
        o.insert("body".into(), b);
    }
    Value::Object(o)
}

/// Execute a descriptor with reqwest (the default transport).
pub async fn execute_http(descriptor: &Value) -> Result<Value, String> {
    let method = descriptor
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET");
    let url = descriptor
        .get("url")
        .and_then(Value::as_str)
        .ok_or("transport descriptor missing url")?;
    let client = reqwest::Client::new();
    let mut req = client.request(method.parse().map_err(|e| format!("{e}"))?, url);
    if let Some(headers) = descriptor.get("headers").and_then(Value::as_object) {
        for (k, v) in headers {
            if let Some(s) = v.as_str() {
                req = req.header(k, s);
            }
        }
    }
    if let Some(body) = descriptor.get("body") {
        req = match body {
            Value::String(s) => req.body(s.clone()),
            other => req.json(other),
        };
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let text = read_text_capped(resp, MAX_UPSTREAM_BODY_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    let json_body =
        openproxy_core::json_depth::parse_guarded_json_str(&text).unwrap_or(Value::Null);
    Ok(json!({"status": status, "json": json_body, "text": text}))
}

pub fn status_of(resp: &Value) -> u64 {
    resp.get("status").and_then(Value::as_u64).unwrap_or(0)
}

pub fn json_of(resp: &Value) -> Value {
    resp.get("json").cloned().unwrap_or(Value::Null)
}

/// ISO-8601 UTC from epoch millis (`new Date(ms).toISOString()`).
pub fn iso_from_ms(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86400);
    let tod = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `extractEmailFromJWT`: payload `email || preferred_username || sub`.
pub fn jwt_email(token: &str) -> Option<String> {
    use base64::Engine;
    let payload = token.split('.').nth(1)?;
    if token.split('.').count() != 3 {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    ["email", "preferred_username", "sub"]
        .iter()
        .find_map(|k| claims.get(k).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Convert a shaped connection payload's `expiresAtMs` to ISO
/// `expiresAt` for the store (which persists `expiresAt` only).
pub fn finalize_connection_payload(mut payload: Value) -> Value {
    if let Some(obj) = payload.as_object_mut()
        && let Some(ms) = obj.remove("expiresAtMs").and_then(|v| v.as_i64())
        && obj.get("expiresAt").is_none_or(Value::is_null)
    {
        obj.insert("expiresAt".into(), json!(iso_from_ms(ms)));
    }
    payload
}

/// Static model catalog (`crates/core/provider-models.json`, the
/// Rust PROVIDER_MODELS source). Cloned from core's single embedded
/// copy — re-embedding the file here duplicated it in the binary
/// (round 54 dedup). The table is compile-time JSON parsed once by
/// core, so the old parse-failure fallback (`{}`) was unreachable.
pub fn static_model_catalog() -> Value {
    openproxy_core::constants::provider_models_table().clone()
}

/// Provider metadata (`crates/core/provider-data.json`), cloned from
/// core's single embedded copy (see [`static_model_catalog`]).
pub fn provider_data() -> Value {
    openproxy_core::constants::provider_data_table().clone()
}

/// Alias for a provider id (provider-data `alias`, else the id).
pub fn provider_alias(provider_id: &str) -> String {
    provider_data()
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r.get("id").and_then(Value::as_str) == Some(provider_id))
        })
        .and_then(|r| r.get("alias").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .unwrap_or(provider_id)
        .to_string()
}

/// Resolve an alias or id to the canonical provider id.
pub fn resolve_provider_id(alias_or_id: &str) -> String {
    provider_data()
        .as_array()
        .and_then(|rows| {
            rows.iter().find(|r| {
                r.get("id").and_then(Value::as_str) == Some(alias_or_id)
                    || r.get("alias").and_then(Value::as_str) == Some(alias_or_id)
            })
        })
        .and_then(|r| r.get("id").and_then(Value::as_str))
        .unwrap_or(alias_or_id)
        .to_string()
}

/// Static models for a provider as `{id,name}` rows.
pub fn static_models(provider_id: &str) -> Vec<Value> {
    static_model_catalog()
        .get(provider_id)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|m| match m {
                    Value::String(id) => Some(json!({"id": id, "name": id})),
                    Value::Object(_) => {
                        let id = m.get("id")?.clone();
                        let name = m.get("name").cloned().unwrap_or_else(|| id.clone());
                        let mut row = m.clone();
                        row["name"] = name;
                        Some(row)
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_and_id_extraction() {
        assert_eq!(request_body(&json!({"body": {"a": 1}})), json!({"a": 1}));
        assert_eq!(request_body(&json!({"a": 1})), json!({"a": 1}));
        assert_eq!(
            request_id(&json!({"params": {"id": "x"}}), &Value::Null).as_deref(),
            Some("x")
        );
        assert_eq!(request_id(&json!({}), &json!("y")).as_deref(), Some("y"));
    }

    #[test]
    fn embedded_tables_come_from_core_single_copy() {
        // Round 54 dedup: these used to re-embed core's JSON files.
        // Output must stay byte-identical to core's parsed tables.
        let models = static_model_catalog();
        assert!(models.as_object().is_some_and(|o| !o.is_empty()));
        assert_eq!(
            serde_json::to_string(&models).unwrap(),
            serde_json::to_string(openproxy_core::constants::provider_models_table()).unwrap()
        );
        let data = provider_data();
        assert!(data.as_array().is_some_and(|a| !a.is_empty()));
        assert_eq!(
            serde_json::to_string(&data).unwrap(),
            serde_json::to_string(openproxy_core::constants::provider_data_table()).unwrap()
        );
    }
}

#[cfg(test)]
mod handler_core_tests {
    use super::*;
    use serde_json::json;

    fn mem_store() -> SqliteStore {
        SqliteStore::open_in_memory().expect("in-memory store")
    }

    #[test]
    fn iso_and_jwt_helpers() {
        assert_eq!(iso_from_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_from_ms(1_700_000_000_123), "2023-11-14T22:13:20.123Z");
        // {"email":"a@b.c"} base64url payload
        let token = "x.eyJlbWFpbCI6ImFAYi5jIn0.y";
        assert_eq!(jwt_email(token).as_deref(), Some("a@b.c"));
        assert_eq!(jwt_email("nope"), None);
    }

    #[test]
    fn custom_models_roundtrip() {
        let store = mem_store();
        let out = crate::models_custom::post_with_store(
            &store,
            &json!({"providerAlias": "oc", "id": "m1", "caps": {"vision": true}}),
        )
        .unwrap();
        assert_eq!(out, json!({"success": true, "added": true}));
        let listed = crate::models_custom::get_with_store(&store).unwrap();
        assert_eq!(listed["models"][0]["id"], "m1");
        crate::models_custom::delete_with_store(
            &store,
            &json!({"providerAlias": "oc", "id": "m1"}),
        )
        .unwrap();
        assert_eq!(
            crate::models_custom::get_with_store(&store).unwrap()["models"],
            json!([])
        );
    }

    #[test]
    fn registry_nodes_and_overrides_roundtrip() {
        let store = mem_store();
        let out = crate::registry_nodes::post_with_store(
            &store,
            &json!({"name": "N", "prefix": "n", "type": "openai-compatible", "apiType": "chat"}),
        )
        .unwrap();
        assert!(
            out["node"]["id"]
                .as_str()
                .unwrap()
                .starts_with("openai-compatible-chat-")
        );
        let listed = crate::registry_nodes::get_with_store(&store).unwrap();
        assert_eq!(listed["nodes"].as_array().unwrap().len(), 1);

        let put = crate::registry_overrides::put_with_store(
            &store,
            &json!({"headers": {"X-Test": "1"}}),
            &json!("openai"),
        )
        .unwrap();
        assert_eq!(put["headers"]["X-Test"], "1");
        let got = crate::registry_overrides::get_with_store(&store, &json!({}), &json!("openai"))
            .unwrap();
        assert_eq!(got["headers"]["X-Test"], "1");
    }

    #[test]
    fn kiro_api_key_with_mock_transport() {
        let store = mem_store();
        let out = crate::kiro_api_key::post_with(
            &store,
            &|_| Ok(json!({"status": 200, "json": {"models": [{"modelId": "m"}]}})),
            &json!({"apiKey": "k-123"}),
        )
        .unwrap();
        assert_eq!(out["success"], true);
        assert_eq!(out["connection"]["provider"], "kiro");
        let bad = crate::kiro_api_key::post_with(
            &store,
            &|_| Ok(json!({"status": 403, "json": {}})),
            &json!({"apiKey": "k-123"}),
        )
        .unwrap();
        assert_eq!(bad["status"], 500);
    }

    #[test]
    fn grok_bulk_and_test_batch_with_mocks() {
        let store = mem_store();
        let out = crate::grok_cli_bulk_import::post_with_store(
            &store,
            &json!([{"accessToken": "tok", "email": "g@x.y"}]),
        )
        .unwrap();
        assert_eq!(out["success"], 1);
        let batch = crate::providers_test_batch::post_with(
            &store,
            &|_| Ok(json!({"valid": true, "latencyMs": 5})),
            &json!({"mode": "all"}),
        )
        .unwrap();
        assert_eq!(batch["summary"]["passed"], 1);
    }

    #[test]
    fn deepseek_pow_parse() {
        let resp = json!({"status": 200, "json": {"data": {"biz_data": {"challenge": {
            "algorithm": "DeepSeekHashV1", "challenge": "c", "salt": "s",
            "signature": "sig", "difficulty": 10, "expire_at": 123,
        }}}}});
        let out =
            crate::deepseek_web::parse_pow_challenge(&resp, &json!("/api/v0/chat/completion"))
                .unwrap();
        assert_eq!(out["target_path"], "/api/v0/chat/completion");
        assert!(
            crate::deepseek_web::parse_pow_challenge(
                &json!({"status": 500, "json": {}}),
                &json!("/x")
            )
            .is_err()
        );
    }

    #[test]
    fn executor_dispatch_and_entropy_shapes() {
        let d = crate::executors_index::get_executor(json!("windsurf")).unwrap();
        assert_eq!(d["executor"], "WindsurfExecutor");
        assert_eq!(d["specialized"], true);
        let d = crate::executors_index::get_executor(json!("nope")).unwrap();
        assert_eq!(d["executor"], "DefaultExecutor");

        let frame = crate::executors_cursor::build_agent_run_frame(
            json!([{"role": "user", "content": "hi"}]),
            json!("gpt-5"),
            None,
            Some(json!("high")),
        )
        .unwrap();
        let bytes = frame["$bytes"].as_array().unwrap();
        assert_eq!(bytes[0], 0);
        let len = u32::from_be_bytes([
            bytes[1].as_u64().unwrap() as u8,
            bytes[2].as_u64().unwrap() as u8,
            bytes[3].as_u64().unwrap() as u8,
            bytes[4].as_u64().unwrap() as u8,
        ]) as usize;
        assert_eq!(len, bytes.len() - 5);

        let ws = crate::executors_windsurf::build_get_chat_message_request(
            json!("key"),
            json!("model"),
            json!([{"role": "user", "content": "hi"}]),
        )
        .unwrap();
        assert!(!ws["$bytes"].as_array().unwrap().is_empty());

        let body = crate::executors_perplexity_web::build_pplx_request_body(
            json!("q"),
            json!("model"),
            json!("mode"),
            Value::Null,
        )
        .unwrap();
        assert_eq!(body["params"]["version"], "2.18");
        assert_eq!(body["params"]["frontend_uuid"].as_str().unwrap().len(), 36);
    }

    #[test]
    fn grok_turn_store_monotonic() {
        crate::executors_grok_cli::_reset_grok_cli_turn_store();
        let input = json!([{"role": "user", "content": "a"}]);
        let t1 = crate::executors_grok_cli::resolve_grok_cli_turn_idx(
            json!("sess-1"),
            input.clone(),
            Some(json!("req-1")),
        )
        .unwrap();
        let t2 = crate::executors_grok_cli::resolve_grok_cli_turn_idx(
            json!("sess-1"),
            input.clone(),
            Some(json!("req-1")),
        )
        .unwrap();
        let t3 = crate::executors_grok_cli::resolve_grok_cli_turn_idx(
            json!("sess-1"),
            input,
            Some(json!("req-2")),
        )
        .unwrap();
        assert_eq!(t1, t2);
        assert!(t3.as_u64().unwrap() > t1.as_u64().unwrap());
        let sid = crate::executors_grok_cli::resolve_grok_cli_session_id(
            json!({"connectionId": "c1"}),
            json!({}),
        )
        .unwrap();
        let sid2 = crate::executors_grok_cli::resolve_grok_cli_session_id(
            json!({"connectionId": "c1"}),
            json!({}),
        )
        .unwrap();
        assert_eq!(sid, sid2);
    }
}
