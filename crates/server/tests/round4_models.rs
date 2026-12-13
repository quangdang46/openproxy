//! Round-4 worker B: `/v1/models` capabilities fields + per-key
//! filtering (oracle `v1/models/route.js` + `keyAccess.js`).
//! Mocked/local only: in-memory store, fixture keys, no upstream.

use std::sync::Arc;

use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt as _;

fn test_store() -> Arc<openproxy_db::sqlite_store::SqliteStore> {
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({"requireLogin": false}))
        .unwrap();
    // Combo whose anthropic member must not be granted by name.
    store
        .create_combo(
            "combo-round4",
            "round4-combo",
            None,
            &json!(["openai/gpt-4o", "anthropic/claude-sonnet-4-20250514"]),
            "2026-12-12T00:00:00.000Z",
        )
        .unwrap();
    // Custom models (llm + imageToText) under a custom alias.
    store
        .kv_set(
            "customModels",
            "mx|my-model|llm",
            &json!({"providerAlias": "mx", "id": "my-model", "type": "llm", "name": "My Model"}),
        )
        .unwrap();
    store
        .kv_set(
            "customModels",
            "mx|vision-custom|imageToText",
            &json!({"providerAlias": "mx", "id": "vision-custom", "type": "imageToText", "name": "Vision Custom"}),
        )
        .unwrap();
    // Model alias spelling for an allowed model.
    store.set_model_alias("fast", "openai/gpt-4o").unwrap();
    // Restricted key: combo + custom model + alias-spelled model.
    store
        .create_api_key(
            &json!("restricted"),
            "machine-round4",
            "sk-round4-restricted",
            "key-restricted",
            "2026-12-12T00:00:00.000Z",
            1,
            r#"["round4-combo", "mx/my-model", "fast"]"#,
        )
        .unwrap();
    // Unrestricted key.
    store
        .create_api_key(
            &json!("open"),
            "machine-round4",
            "sk-round4-open",
            "key-open",
            "2026-12-12T00:00:00.000Z",
            0,
            "[]",
        )
        .unwrap();
    store
}

async fn get_models(app: &axum::Router, headers: &[(&str, &str)], path: &str) -> Vec<Value> {
    let mut builder = Request::builder().method("GET").uri(path);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = builder.body(axum::body::Body::empty()).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["object"], json!("list"));
    body["data"].as_array().unwrap().clone()
}

fn ids(data: &[Value]) -> Vec<&str> {
    data.iter().filter_map(|e| e["id"].as_str()).collect()
}

#[tokio::test]
async fn v1_models_capabilities_and_per_key_filtering() {
    let app = openproxy_server::build_router_with_state(None, Some(test_store()));

    // No key (local): full list, combos first, capabilities present.
    let all = get_models(&app, &[], "/v1/models").await;
    let all_ids = ids(&all);
    assert_eq!(all_ids.first(), Some(&"round4-combo"), "{all_ids:?}");
    assert!(all_ids.contains(&"mx/my-model"), "{all_ids:?}");
    assert!(all_ids.contains(&"mx/vision-custom"), "{all_ids:?}");
    assert!(all.len() > 10, "static catalog kept: {}", all.len());

    // Known model: full capabilities + snake_case limits.
    let known = all
        .iter()
        .find(|e| e["id"] == "cc/claude-fable-5-2")
        .expect("cc/claude-fable-5-2 in catalog");
    assert_eq!(known["capabilities"]["vision"], json!(true));
    assert_eq!(known["capabilities"]["pdf"], json!(true));
    assert_eq!(known["capabilities"]["reasoning"], json!(true));
    assert_eq!(known["capabilities"]["contextWindow"], json!(1_000_000));
    assert_eq!(known["context_length"], json!(1_000_000));
    assert_eq!(known["max_completion_tokens"], json!(128_000));
    assert!(
        known["thinking_levels"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "thinking_levels: {known}"
    );

    // Combo entry: aggregated capabilities + min-seat limits.
    let combo = &all[0];
    assert_eq!(combo["owned_by"], json!("combo"));
    assert!(combo["capabilities"].is_object(), "combo caps: {combo}");
    assert!(combo["capabilities"]["tools"].is_boolean());
    assert!(combo["context_length"].as_u64().is_some_and(|n| n > 0));
    assert!(combo["max_completion_tokens"]
        .as_u64()
        .is_some_and(|n| n > 0));

    // Custom imageToText model: service-kind capabilities.
    let vision = all.iter().find(|e| e["id"] == "mx/vision-custom").unwrap();
    assert_eq!(vision["capabilities"], json!({"vision": true}));
    assert!(vision["context_length"].as_u64().is_some_and(|n| n > 0));

    // Every entry carries a capabilities object.
    assert!(
        all.iter().all(|e| e["capabilities"].is_object()),
        "entry without capabilities"
    );

    // Unrestricted key: identical full list.
    let open = get_models(
        &app,
        &[("authorization", "Bearer sk-round4-open")],
        "/v1/models",
    )
    .await;
    assert_eq!(ids(&open), all_ids);

    // Unknown key locally: unrestricted (oracle getKeyAccessContext
    // returns null; authentication is the guard's job).
    let unknown = get_models(
        &app,
        &[("authorization", "Bearer sk-round4-nope")],
        "/v1/models",
    )
    .await;
    assert_eq!(ids(&unknown), all_ids);

    // Restricted key: only the allowed combo, custom model, and the
    // alias-spelled model. The combo's anthropic member and the
    // other custom model are not granted.
    let restricted = get_models(
        &app,
        &[("authorization", "Bearer sk-round4-restricted")],
        "/v1/models",
    )
    .await;
    assert_eq!(
        ids(&restricted),
        vec!["round4-combo", "openai/gpt-4o", "mx/my-model"]
    );

    // Same via x-api-key and ?key= spellings.
    let via_header = get_models(&app, &[("x-api-key", "sk-round4-restricted")], "/v1/models").await;
    assert_eq!(ids(&via_header), ids(&restricted));
    let via_query = get_models(&app, &[], "/v1/models?key=sk-round4-restricted").await;
    assert_eq!(ids(&via_query), ids(&restricted));
}
