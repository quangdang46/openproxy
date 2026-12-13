//! Gap coverage for `session.rs` / `saml.rs` pure helpers
//! (`isValidComboPresetName`, `isXaiModel`, `normalizeProviderSpecificData`,
//! not-wired SAML trio).

use serde_json::{Value, json};

use openproxy_auth::session::{
    is_valid_combo_preset_name, is_xai_model, normalize_provider_specific_data,
};

fn preset_ok(name: &str) -> bool {
    is_valid_combo_preset_name(name.to_string()).unwrap()
}

fn xai_ok(model: &str) -> bool {
    is_xai_model(model.to_string()).unwrap()
}

fn norm(provider: Value, body: Option<Value>, psd: Option<Value>) -> Value {
    normalize_provider_specific_data(provider, body, psd).unwrap()
}

#[test]
fn preset_name_table() {
    // /^[a-zA-Z0-9_.\-]+$/ (comboPresets.js:26)
    for ok in ["a", "Z9", "my-model.v2", "a_b-c.d9", "-", ".", "_"] {
        assert!(preset_ok(ok), "{ok:?} should be valid");
    }
    for bad in ["", "bad name", "a/b", "a:b", "héllo", "name!", "a,b", " x"] {
        assert!(!preset_ok(bad), "{bad:?} should be invalid");
    }
}

#[test]
fn xai_model_table() {
    // /^grok[-_]/i.test(modelId.trim()) (providerNormalization.js:8)
    for ok in ["grok-4", "GROK_code", "grok-", "  grok_x  ", "\tgrok-2\t"] {
        assert!(xai_ok(ok), "{ok:?} should be xai");
    }
    for bad in ["grok", "grok4", "grok.4", "xgrok-4", "other", "", " grok "] {
        assert!(!xai_ok(bad), "{bad:?} should not be xai");
    }
}

#[test]
fn normalize_non_object_psd_yields_null() {
    // psd falsy or non-object → `{}` → `next` empty → null (session.rs:692).
    for psd in [
        Value::Null,
        json!(false),
        json!(0),
        json!("str"),
        json!(42),
        json!({"$undefined": true}),
    ] {
        assert_eq!(
            norm(json!("openai"), None, Some(psd.clone())),
            Value::Null,
            "psd={psd}"
        );
    }
    assert_eq!(norm(json!("openai"), None, None), Value::Null);
}

#[test]
fn normalize_object_psd_spreads() {
    // Object psd → `{...psd}` returned as an object.
    assert_eq!(
        norm(json!("openai"), None, Some(json!({"k": 1}))),
        json!({"k": 1})
    );
    // Array psd → index properties (JS spread of an array).
    assert_eq!(
        norm(json!("openai"), None, Some(json!(["a", "b"]))),
        json!({"0": "a", "1": "b"})
    );
    // $map/$set/$date markers spread to {} → empty → null.
    for marker in ["$map", "$set", "$date"] {
        assert_eq!(
            norm(json!("openai"), None, Some(json!({marker: []}))),
            Value::Null,
            "marker={marker}"
        );
    }
}

#[test]
fn normalize_ollama_local_base_url_pick() {
    // Trimmed pick from psd.baseUrl wins.
    assert_eq!(
        norm(
            json!("ollama-local"),
            Some(json!({})),
            Some(json!({"baseUrl": "  http://h:11434  "}))
        ),
        json!({"baseUrl": "http://h:11434"})
    );
    // Empty psd → falls back to body.baseUrl.
    assert_eq!(
        norm(
            json!("ollama-local"),
            Some(json!({"baseUrl": "http://b"})),
            Some(json!({}))
        ),
        json!({"baseUrl": "http://b"})
    );
    // Whitespace-only pick → trimmed empty → nothing inserted → null.
    assert_eq!(
        norm(
            json!("ollama-local"),
            Some(json!({"baseUrl": "   "})),
            Some(json!({}))
        ),
        Value::Null
    );
    // Non-ollama provider: baseUrl from body is NOT picked.
    assert_eq!(
        norm(
            json!("openai"),
            Some(json!({"baseUrl": "http://b"})),
            Some(json!({}))
        ),
        Value::Null
    );
}

#[test]
fn saml_runtime_config_and_metadata_are_wired() {
    // get_saml_runtime_config with an injected (empty) store returns
    // the unconfigured runtime config instead of a "not wired" error.
    let store = openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap();
    let mut fut = Box::pin(openproxy_auth::saml::get_saml_runtime_config_with_store(
        &store,
    ));
    let waker = noop_waker();
    let mut cx = std::task::Context::from_waker(&waker);
    let cfg = match fut.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(Ok(v)) => v,
        std::task::Poll::Ready(Err(e)) => panic!("expected Ok, got Err({e})"),
        std::task::Poll::Pending => {
            panic!("get_saml_runtime_config_with_store should complete immediately")
        }
    };
    assert_eq!(cfg["configured"], false);

    // createSamlInstance returns the SAML client configuration.
    let cfg = openproxy_auth::saml::create_saml_instance(json!({}), json!("http://o")).unwrap();
    assert_eq!(cfg["entryPoint"], "https://example.com/sso");
    assert_eq!(cfg["callbackUrl"], "http://o/api/auth/saml/acs");

    // generateSamlMetadata returns SP metadata XML when a cert is
    // configured; with none it errors instead of emitting the oracle
    // dummy cert (round 2 — the server route generates a real SP cert).
    assert!(
        openproxy_auth::saml::generate_saml_metadata("http://o".to_string(), json!({})).is_err()
    );
    let xml = openproxy_auth::saml::generate_saml_metadata(
        "http://o".to_string(),
        json!({"samlSpCert": "QUJDREVG"}),
    )
    .unwrap();
    assert!(xml.contains("entityID=\"urn:9router:sp\""), "{xml}");
    assert!(
        xml.contains("Location=\"http://o/api/auth/saml/acs\""),
        "{xml}"
    );
}

/// Minimal no-op waker (std-only; auth dev-deps have no futures/tokio).
fn noop_waker() -> std::task::Waker {
    std::task::Waker::noop().clone()
}
