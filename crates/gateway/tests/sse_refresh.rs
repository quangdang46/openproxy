//! `selectConnectionsNeedingRefresh` selection contract + not-wired err contracts.

use openproxy_gateway::chat_core::save_usage_stats;
use openproxy_gateway::sse_background_refresh::{
    select_connections_needing_refresh, start_background_token_refresh,
    stop_background_token_refresh,
};
use openproxy_gateway::stream::{
    create_passthrough_stream_with_logger, create_sse_stream,
    create_sse_transform_stream_with_logger,
};
use openproxy_gateway::stream_handler::{create_disconnect_aware_stream, create_stream_controller};
use serde_json::{Value, json};

/// >= 1e12 so `parseTimeMs` reads `expiresAt` as ms, not seconds.
const NOW: i64 = 1_800_000_000_000;
/// `BACKGROUND_REFRESH_LEAD_MS` = 30min; also the floor for unknown providers.
const LEAD: i64 = 30 * 60 * 1000;
/// `getRefreshLeadMs("claude")` > floor.
const CLAUDE_LEAD: i64 = 14_400_000;

fn conn(
    auth_type: &str,
    refresh: Option<&str>,
    expires_diff: Option<i64>,
    provider: Option<&str>,
) -> Value {
    let mut c = json!({"authType": auth_type});
    if let Some(r) = refresh {
        c["refreshToken"] = json!(r);
    }
    if let Some(d) = expires_diff {
        c["expiresAt"] = json!(NOW + d);
    }
    if let Some(p) = provider {
        c["provider"] = json!(p);
    }
    c
}

fn select(connections: Value) -> Vec<Value> {
    select_connections_needing_refresh(connections, Some(json!(NOW)))
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn non_array_and_empty_yield_empty() {
    for v in [
        Value::Null,
        json!({}),
        json!("x"),
        json!(42),
        json!(true),
        json!([]),
    ] {
        assert_eq!(select(v), Vec::<Value>::new());
    }
}

#[test]
fn api_key_auth_skipped_even_when_expiring() {
    for auth in ["api_key", "apikey", "API_KEY"] {
        assert!(
            select(json!([conn(auth, Some("r"), Some(1), None)])).is_empty(),
            "{auth}"
        );
    }
}

#[test]
fn missing_or_empty_refresh_token_skipped() {
    assert!(select(json!([conn("oauth", None, Some(1), None)])).is_empty());
    assert!(select(json!([conn("oauth", Some(""), Some(1), None)])).is_empty());
    let mut null_rt = conn("oauth", Some("r"), Some(1), None);
    null_rt["refreshToken"] = Value::Null;
    assert!(select(json!([null_rt])).is_empty());
}

#[test]
fn oauth_case_and_underscore_normalized_as_candidate() {
    for auth in ["OAUTH", "o_auth", "OAuth", "oAuTh"] {
        let c = conn(auth, Some("r"), Some(1), None);
        assert_eq!(select(json!([c.clone()])), vec![c], "{auth}");
    }
    // Candidate by auth, but far expiry still excluded.
    assert!(select(json!([conn("OAUTH", Some("r"), Some(LEAD * 2), None)])).is_empty());
}

#[test]
fn null_expiry_skipped() {
    // No expiresAt/tokenExpiresAt fields -> getCredentialExpiryMs = null.
    assert!(select(json!([conn("oauth", Some("r"), None, None)])).is_empty());
    // Explicit null expiresAt, no tokenExpiresAt fallback -> null.
    let mut c = conn("oauth", Some("r"), None, None);
    c["expiresAt"] = Value::Null;
    assert!(select(json!([c])).is_empty());
}

#[test]
fn strict_boundary_on_default_lead() {
    // expires - now == lead -> excluded; lead - 1 -> included.
    assert!(select(json!([conn("oauth", Some("r"), Some(LEAD), None)])).is_empty());
    assert!(select(json!([conn("oauth", Some("r"), Some(LEAD + 1), None)])).is_empty());
    let hit = conn("oauth", Some("r"), Some(LEAD - 1), None);
    assert_eq!(select(json!([hit.clone()])), vec![hit]);
    // Already expired (negative diff) is within lead.
    assert_eq!(
        select(json!([conn("oauth", Some("r"), Some(-1), None)])).len(),
        1
    );
}

#[test]
fn provider_lead_extends_via_max() {
    // Diff beyond the 30min floor but inside claude's 4h lead: only claude refreshes.
    let diff = LEAD + 200_000;
    assert!(select(json!([conn("oauth", Some("r"), Some(diff), None)])).is_empty());
    assert!(select(json!([conn("oauth", Some("r"), Some(diff), Some("codex"))])).is_empty());
    assert!(select(json!([conn("oauth", Some("r"), Some(diff), Some("kimi"))])).is_empty());
    let claude = conn("oauth", Some("r"), Some(diff), Some("claude"));
    assert_eq!(select(json!([claude.clone()])), vec![claude]);
}

#[test]
fn provider_lead_strict_boundary() {
    assert!(
        select(json!([conn(
            "oauth",
            Some("r"),
            Some(CLAUDE_LEAD),
            Some("claude")
        )]))
        .is_empty()
    );
    let hit = conn("oauth", Some("r"), Some(CLAUDE_LEAD - 1), Some("claude"));
    assert_eq!(select(json!([hit.clone()])), vec![hit]);
}

#[test]
fn mixed_list_keeps_only_candidates_in_order() {
    let keep1 = conn("oauth", Some("r1"), Some(LEAD - 1), None);
    let keep2 = conn("o_auth", Some("r2"), Some(CLAUDE_LEAD - 1), Some("claude"));
    let list = json!([
        Value::Null,
        keep1.clone(),
        conn("api_key", Some("r"), Some(1), None),
        conn("oauth", Some("r"), Some(LEAD), None),
        conn("oauth", None, Some(1), None),
        0,
        keep2.clone(),
    ]);
    assert_eq!(select(list), vec![keep1, keep2]);
}

#[test]
fn background_refresh_start_stop_outside_runtime() {
    // No tokio runtime in a plain #[test]: oracle non-server guard ->
    // start returns false, stop returns false (was: not-wired Err).
    assert_eq!(start_background_token_refresh(None), Ok(false));
    assert_eq!(
        stop_background_token_refresh(),
        Ok(serde_json::Value::Bool(false))
    );
}

#[test]
fn stream_factories_construct() {
    let d = create_sse_stream(
        json!({"mode": "translate", "sourceFormat": "claude", "targetFormat": "openai"}),
    )
    .unwrap();
    assert_eq!(d["mode"], "translate");
    let d = create_sse_transform_stream_with_logger(json!({})).unwrap();
    assert_eq!(d["mode"], "translate");
    let d = create_passthrough_stream_with_logger(json!({})).unwrap();
    assert_eq!(d["mode"], "passthrough");
    let d = create_stream_controller(json!({"provider": "claude", "model": "m"})).unwrap();
    assert_eq!(d["connected"], true);
    let d = create_disconnect_aware_stream(json!({})).unwrap();
    assert_eq!(d["connected"], true);
}

#[test]
fn sse_stream_passthrough_and_done() {
    let mut s = openproxy_gateway::stream::create_passthrough_stream_typed(&json!({}));
    let frames = s.push("data: {\"id\":1}\n\ndata: [DONE]\n\n").unwrap();
    assert_eq!(frames.len(), 2);
    assert!(frames[0].contains("\"id\":1"));
    assert_eq!(frames[1], "data: [DONE]\n\n");
    assert!(s.finish().unwrap().is_empty());
}

#[test]
fn save_usage_stats_skips_zero_and_writes() {
    // Zero tokens: no DB touch, Ok.
    assert_eq!(save_usage_stats(json!({}), json!(null)), Ok(()));
    assert_eq!(
        save_usage_stats(
            json!({"provider": "claude", "model": "m", "tokens": {"input_tokens": 0, "output_tokens": 0}}),
            json!(null)
        ),
        Ok(())
    );
    // Real write to a temp DB via the dbPath seam.
    let dir = std::env::temp_dir().join(format!("e2-usage-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let db = dir.join("t.db");
    let _ = std::fs::remove_file(&db);
    save_usage_stats(
        json!({"provider": "claude", "model": "m", "silent": true,
               "tokens": {"input_tokens": 10, "output_tokens": 5}}),
        json!(db.display().to_string()),
    )
    .unwrap();
    let store = openproxy_db::sqlite_store::SqliteStore::open(&db).unwrap();
    let rows = store.kv_get_all("usageDetails").unwrap();
    // kv row + compat mirror row(s) may both surface via kv_get_all.
    assert!(!rows.is_empty());
    assert!(rows.iter().any(|(_, v)| v["provider"] == "claude"));
}
