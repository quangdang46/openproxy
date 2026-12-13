//! Round-7 worker E: security/robustness sweep.
//!
//! Malformed-input (fuzz-ish) tests for the SAML XML parser, OIDC
//! JWT verification, and translator request parsers, plus guard /
//! error-envelope parity probes against the oracle
//! (`js/9router/src/dashboardGuard.js`, `open-sse/utils/error.js`,
//! `src/sse/handlers/chat.js`). Mocked/local only: in-memory store,
//! fixture keys, no network, no real credentials.
//!
//! Remote requests are simulated with `x-9r-via-proxy: 1`, which
//! the guard (oracle `isLocalRequest`) treats as non-local even
//! from a loopback socket; oneshot tests have no TCP peer and are
//! otherwise treated as loopback.

use std::sync::Arc;

use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt as _;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn test_app() -> axum::Router {
    test_app_with(true, false).0
}

/// `require_api_key` is explicit because the DB default is true:
/// most guard/envelope tests run with it off (handler behavior),
/// the requireApiKey test turns it on.
fn test_app_with(
    require_login: bool,
    require_api_key: bool,
) -> (axum::Router, Arc<openproxy_db::sqlite_store::SqliteStore>) {
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({
            "requireLogin": require_login,
            "requireApiKey": require_api_key,
        }))
        .unwrap();
    let app = openproxy_server::build_router_with_state(None, Some(store.clone()));
    (app, store)
}

/// Simulate a remote TCP peer (oneshot otherwise looks loopback):
/// the guard/handler ConnectInfo extractors read this extension.
fn with_peer(app: axum::Router, ip: &str) -> axum::Router {
    let addr: std::net::SocketAddr = format!("{ip}:43210").parse().unwrap();
    app.layer(axum::Extension(axum::extract::ConnectInfo(addr)))
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let body = match body {
        Some(payload) => {
            builder = builder.header("content-type", "application/json");
            axum::body::Body::from(payload.to_string())
        }
        None => axum::body::Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

const REMOTE: &[(&str, &str)] = &[("x-9r-via-proxy", "1")];

// ---------------------------------------------------------------------------
// Guard + error envelopes (oracle dashboardGuard.js / error.js)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn remote_v1_without_key_is_401_string_envelope() {
    let app = test_app();
    // Oracle guard: NextResponse.json({error: "API key required for
    // remote API access"}, 401) — a bare string, NOT the OpenAI
    // {error:{message,type,code}} envelope (that is handler-level).
    for headers in [
        REMOTE.to_vec(),
        vec![
            ("x-9r-via-proxy", "1"),
            ("authorization", "Bearer sk-not-a-real-key"),
        ],
        vec![("x-9r-via-proxy", "1"), ("x-api-key", "sk-nope")],
    ] {
        let (status, body) = call(
            &app,
            "POST",
            "/v1/chat/completions",
            &headers,
            Some(r#"{"model":"openai/gpt-4o","messages":[]}"#),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
        assert_eq!(
            body,
            json!({"error": "API key required for remote API access"})
        );
    }
    // Every public-LLM prefix is gated the same way remotely.
    for uri in [
        "/v1/models",
        "/v1/responses",
        "/v1/messages",
        "/v1/embeddings",
        "/v1beta/models",
        "/api/v1/chat/completions",
        "/codex/responses",
        "/responses",
    ] {
        let (status, _) = call(&app, "GET", uri, REMOTE, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "uri: {uri}");
    }
}

#[tokio::test]
async fn remote_api_without_auth_is_401_and_local_only_is_403() {
    let app = test_app();
    let (status, body) = call(&app, "GET", "/api/settings", REMOTE, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, json!({"error": "Unauthorized"}));
    // LOCAL_ONLY_PATHS (spawn/host-secret routes): 403 remotely even
    // though the same path family is otherwise JWT-gated.
    for uri in [
        "/api/mcp/servers",
        "/api/tunnel/enable",
        "/api/auth/reset-password",
        "/api/headroom/start",
    ] {
        let (status, body) = call(&app, "POST", uri, REMOTE, Some("{}")).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "uri: {uri} body: {body}");
        assert_eq!(body, json!({"error": "Local only: CLI token required"}));
    }
    // ALWAYS_PROTECTED overlaps LOCAL_ONLY for auto-import/lease;
    // local-only gate runs first (403), shutdown is JWT-only (401).
    let (status, _) = call(&app, "POST", "/api/shutdown", REMOTE, Some("{}")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn encoded_and_dot_segment_paths_do_not_reach_handlers_remotely() {
    let app = test_app();
    // Path-spelling variants must never produce a successful
    // handler response for a remote unauthenticated caller: either
    // the guard classifies them (401/403) or the router does not
    // match them (404 / SPA fallback without API payload).
    for uri in [
        "/%76%31/chat/completions",
        "/v1%2fchat/completions",
        "//v1/chat/completions",
        "/./v1/chat/completions",
        "/v1/./chat/completions",
        "/V1/chat/completions",
        "/api%2fsettings",
        "/%61pi/settings",
        "//api/settings",
        "/api/./settings",
        "/api/settings.js",
        "/api/settings.css",
        "/dashboard.js",
        "/v1/models.js",
    ] {
        let (status, body) = call(
            &app,
            "POST",
            uri,
            REMOTE,
            Some(r#"{"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}]}"#),
        )
        .await;
        assert_ne!(status, StatusCode::OK, "uri: {uri} body: {body}");
        assert!(
            body.get("choices").is_none(),
            "uri {uri} reached chat handler: {body}"
        );
    }
}

#[tokio::test]
async fn malformed_chat_bodies_are_400() {
    let app = test_app();
    // Local (oneshot loopback, requireApiKey off) so the handler
    // envelope is what is under test. Oracle chat.js:43/92 ->
    // errorResponse(400, "Invalid JSON body" / "Missing model")
    // = {error:{message,type:invalid_request_error,code:bad_request}}.
    for payload in ["{not json", ""] {
        let (status, body) = call(&app, "POST", "/v1/chat/completions", &[], Some(payload)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "payload {payload}");
        assert_eq!(body["error"]["message"], json!("Invalid JSON body"));
        assert_eq!(body["error"]["type"], json!("invalid_request_error"));
        assert_eq!(body["error"]["code"], json!("bad_request"));
    }
    for payload in [
        "[]",
        "{}",
        r#"{"model":""}"#,
        r#"{"model":123}"#,
        r#"{"model":null}"#,
    ] {
        let (status, body) = call(&app, "POST", "/v1/chat/completions", &[], Some(payload)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "payload {payload}: {body}");
        assert_eq!(
            body["error"]["message"],
            json!("Missing model"),
            "payload: {payload}"
        );
        assert_eq!(body["error"]["type"], json!("invalid_request_error"));
        assert_eq!(body["error"]["code"], json!("bad_request"));
    }
}

#[tokio::test]
async fn deeply_nested_chat_body_is_400_not_a_crash() {
    let app = test_app();
    // serde_json unbounded_depth is enabled workspace-wide; the
    // guard depth check (openproxy_core::json_depth) must reject
    // before any parser recurses.
    let depth = 200;
    let payload = format!(
        "{{\"model\":\"openai/gpt-4o\",\"messages\":{}{}}}",
        "[".repeat(depth),
        "]".repeat(depth)
    );
    let (status, body) = call(&app, "POST", "/v1/chat/completions", &[], Some(&payload)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert_eq!(body["error"]["message"], json!("Invalid JSON body"));
    // /api/* JSON bodies get the depth check too (string envelope;
    // handler rejection shapes otherwise unchanged).
    let deep_api = format!("{{\"password\":{}}}", "[".repeat(200) + &"]".repeat(200));
    let (status, body) = call(&app, "POST", "/api/auth/login", &[], Some(&deep_api)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert_eq!(body, json!({"error": "Invalid JSON body"}));
}

#[tokio::test]
async fn spoofed_real_ip_does_not_grant_ssrf_exemption() {
    // Remote peer + spoofed x-9r-real-ip: 127.0.0.1 must not make
    // provider-nodes/validate or cowork-mcp-tools treat the caller
    // as local (guard strips/stamps, handlers use ConnectInfo).
    let (app, _store) = test_app_with(false, false);
    let app = with_peer(app, "203.0.113.78");
    let spoof = [("x-9r-real-ip", "127.0.0.1")];
    let (status, body) = call(
        &app,
        "POST",
        "/api/provider-nodes/validate",
        &spoof,
        Some(r#"{"baseUrl":"http://127.0.0.1:9/v1","apiKey":"sk-x","type":"openai-compatible"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert_eq!(body, json!({"error": "URL not allowed"}));
    // CGNAT + metadata hostnames are blocked by the core guard too.
    for base in [
        "http://100.64.0.1/v1",
        "http://metadata.google.internal./v1",
    ] {
        let payload = format!(r#"{{"baseUrl":"{base}","apiKey":"sk-x"}}"#);
        let (status, _) = call(
            &app,
            "POST",
            "/api/provider-nodes/validate",
            &spoof,
            Some(&payload),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "base: {base}");
    }
    let (status, body) = call(
        &app,
        "POST",
        "/api/cli-tools/cowork-mcp-tools",
        &spoof,
        Some(r#"{"url":"http://127.0.0.1:9/mcp"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert_eq!(body, json!({"error": "URL targets a non-public host"}));
}

#[tokio::test]
async fn saml_acs_limiter_bucket_cannot_be_rotated_by_header() {
    // Rotating a spoofed x-9r-real-ip must not escape the ACS
    // lockout: bucket is the ConnectInfo peer.
    let (app, _store) = test_app_with(true, false);
    let app = with_peer(app, "203.0.113.77");
    let mut last_status = StatusCode::OK;
    for i in 0..7 {
        let spoof = format!("198.51.100.{}", 10 + i);
        let req = Request::builder()
            .method("POST")
            .uri("/api/auth/saml/acs")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("x-9r-real-ip", spoof)
            .body(axum::body::Body::from("SAMLResponse="))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        last_status = resp.status();
        let location = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        if i >= 5 {
            assert!(
                location.contains("Too%20many%20failed%20attempts")
                    || location.contains("Too many failed attempts"),
                "attempt {i} should be locked, location: {location}"
            );
        }
    }
    assert!(last_status.is_redirection());
}

// ---------------------------------------------------------------------------
// SAML XML parser malformed input
// ---------------------------------------------------------------------------

#[test]
fn saml_xml_malformed_battery() {
    use openproxy_auth::saml_dsig::parse_xml;
    let nested = format!("{}x{}", "<a>".repeat(10_000), "</a>".repeat(10_000));
    let huge = format!("<a>{}</a>", "x".repeat(9 * 1024 * 1024));
    let attr_flood = format!(
        "<a {}/>",
        (0..300)
            .map(|i| format!("a{i}=\"1\""))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let cases: Vec<String> = vec![
        String::new(),
        "<".into(),
        "<a".into(),
        "<a>".into(),
        "<a></b>".into(),
        "<a></a>trailing".into(),
        "<a/><b/>".into(),
        // XXE / billion-laughs shapes: DOCTYPE is rejected outright.
        "<!DOCTYPE r [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]><r>&xxe;</r>".into(),
        "<!DOCTYPE lolz [<!ENTITY lol \"lollollol\">]><r>&lol;</r>".into(),
        "<r><!ENTITY x \"y\"></r>".into(),
        "<r>&undefined;</r>".into(),
        "<r>&amp</r>".into(),
        "<r>&#0;</r>".into(),
        "<r>&#xD800;</r>".into(),
        "<r>&#xFFFE;</r>".into(),
        "<r>&#999999999999;</r>".into(),
        "<r>\u{1}</r>".into(),
        "<r a=\"1\" a=\"2\"/>".into(),
        "<r a=1/>".into(),
        "<r a=\"<\"/>".into(),
        "<r><![CDATA[unterminated</r>".into(),
        "<r><!-- unterminated</r>".into(),
        "<?pi unterminated <r/>".into(),
        "<p:r/>".into(), // unbound prefix
        "<r>]]></r>".into(),
        nested,
        huge,
        attr_flood,
    ];
    for case in &cases {
        assert!(
            parse_xml(case).is_err(),
            "should reject: {:.80}",
            case.escape_debug()
        );
    }
    // Well-formed controls still parse, incl. predefined/numeric
    // entities, CDATA, comments, PIs, namespaces.
    for ok in [
        "<r/>",
        "<r a=\"&quot;x&quot;\">text &amp; &#65;&#x42;</r>",
        "<r><![CDATA[<not-markup>]]><!-- c --><?pi data?></r>",
        "<p:r xmlns:p=\"urn:x\"><p:c/></p:r>",
    ] {
        assert!(parse_xml(ok).is_ok(), "should accept: {ok}");
    }
}

// ---------------------------------------------------------------------------
// OIDC JWT malformed input
// ---------------------------------------------------------------------------

fn b64url(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

fn hs256_token(header: Value, payload: Value, secret: &[u8]) -> String {
    use sha2::Digest as _;
    let input = format!(
        "{}.{}",
        b64url(header.to_string().as_bytes()),
        b64url(payload.to_string().as_bytes())
    );
    // HMAC-SHA256 (RFC 2104) over the signing input.
    let mut key_block = [0u8; 64];
    if secret.len() > 64 {
        key_block[..32].copy_from_slice(&sha2::Sha256::digest(secret));
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }
    let ipad: Vec<u8> = key_block.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = key_block.iter().map(|b| b ^ 0x5c).collect();
    let mut inner = ipad;
    inner.extend_from_slice(input.as_bytes());
    let inner_hash = sha2::Sha256::digest(&inner);
    let mut outer = opad;
    outer.extend_from_slice(&inner_hash);
    format!("{input}.{}", b64url(&sha2::Sha256::digest(&outer)))
}

#[test]
fn oidc_jwt_malformed_battery() {
    use openproxy_auth::oidc_jwt::{verify_oidc_id_token, OidcVerifyOptions};
    let secret = b"round7-fixture-client-secret";
    let opts = OidcVerifyOptions {
        issuer: Some("https://idp.example"),
        audience: Some("cid"),
        client_secret: Some("round7-fixture-client-secret"),
        now_epoch_secs: Some(1_700_000_000),
        ..Default::default()
    };
    let good_payload = json!({
        "iss": "https://idp.example", "aud": "cid", "sub": "u1",
        "exp": 1_700_003_600i64, "iat": 1_700_000_000i64,
    });
    let header = json!({"alg": "HS256", "typ": "JWT"});
    let good = hs256_token(header.clone(), good_payload.clone(), secret);
    assert!(verify_oidc_id_token(&json!({"keys": []}), &good, &opts).is_ok());

    let mut bad: Vec<String> = vec![
        String::new(),
        "abc".into(),
        "a.b".into(),
        "a.b.c.d".into(),
        "..".into(),
        "!!!.@@@.###".into(),
        format!("{}.{}", b64url(b"{}"), b64url(b"{}")), // two parts
        // alg=none with empty signature
        format!(
            "{}.{}.",
            b64url(br#"{"alg":"none"}"#),
            b64url(good_payload.to_string().as_bytes())
        ),
        // crit extension we do not implement
        hs256_token(
            json!({"alg": "HS256", "crit": ["exp"], "exp": 1}),
            good_payload.clone(),
            secret,
        ),
        // header / payload not JSON objects
        hs256_token(json!(["HS256"]), good_payload.clone(), secret),
        hs256_token(header.clone(), json!(["not", "claims"]), secret),
        hs256_token(header.clone(), json!("claims"), secret),
    ];
    // Claim-shape attacks, all correctly signed with the secret so
    // only claim validation can reject them.
    for payload in [
        // exp missing / non-numeric / expired: must not verify forever
        json!({"iss": "https://idp.example", "aud": "cid", "sub": "u1"}),
        json!({"iss": "https://idp.example", "aud": "cid", "exp": "1700003600"}),
        json!({"iss": "https://idp.example", "aud": "cid", "exp": null}),
        json!({"iss": "https://idp.example", "aud": "cid", "exp": 1_600_000_000i64}),
        // nbf future / non-numeric
        json!({"iss": "https://idp.example", "aud": "cid", "exp": 1_700_003_600i64, "nbf": 1_800_000_000i64}),
        json!({"iss": "https://idp.example", "aud": "cid", "exp": 1_700_003_600i64, "nbf": "soon"}),
        // iat non-numeric
        json!({"iss": "https://idp.example", "aud": "cid", "exp": 1_700_003_600i64, "iat": "now"}),
        // aud with non-string entries (azp undercount) / multi-aud no azp
        json!({"iss": "https://idp.example", "aud": ["cid", 123], "exp": 1_700_003_600i64}),
        json!({"iss": "https://idp.example", "aud": ["cid", "other"], "exp": 1_700_003_600i64}),
        json!({"iss": "https://idp.example", "aud": ["cid", "other"], "azp": "other", "exp": 1_700_003_600i64}),
        // iss / aud mismatch
        json!({"iss": "https://evil.example", "aud": "cid", "exp": 1_700_003_600i64}),
        json!({"iss": "https://idp.example", "aud": "other", "exp": 1_700_003_600i64}),
    ] {
        bad.push(hs256_token(header.clone(), payload, secret));
    }
    // Oversized token.
    bad.push(format!("{good}{}", "A".repeat(200_000)));
    for token in &bad {
        assert!(
            verify_oidc_id_token(&json!({"keys": []}), token, &opts).is_err(),
            "should reject: {:.80}",
            token.escape_debug()
        );
    }

    // Empty oct JWK key must not be forgeable from the public JWKS.
    let forged = hs256_token(
        json!({"alg": "HS256", "kid": "oct1"}),
        good_payload.clone(),
        b"",
    );
    let jwks = json!({"keys": [{"kty": "oct", "kid": "oct1", "k": ""}]});
    assert!(verify_oidc_id_token(&jwks, &forged, &opts).is_err());
    // RSA JWK with an oversized modulus is rejected before verify.
    let huge_n = b64url(&vec![0xffu8; 4096]);
    let rs_token = format!(
        "{}.{}.{}",
        b64url(br#"{"alg":"RS256","kid":"big"}"#),
        b64url(good_payload.to_string().as_bytes()),
        b64url(&[1u8; 256])
    );
    let jwks = json!({"keys": [{"kty": "RSA", "kid": "big", "n": huge_n, "e": "AQAB"}]});
    assert!(verify_oidc_id_token(&jwks, &rs_token, &opts).is_err());
}

// ---------------------------------------------------------------------------
// Translator malformed input: never panic, always a Result
// ---------------------------------------------------------------------------

#[test]
fn translator_malformed_battery() {
    use openproxy_translate::claude::claude_to_openai_request::claude_to_open_ai_request;
    use openproxy_translate::gemini::gemini_to_openai_request::gemini_to_open_ai_request;
    use openproxy_translate::openai::openai_to_claude_request::openai_to_claude_request;
    use openproxy_translate::shared::concerns::safe_parse_json;

    let model = json!("fixture-model");
    let bodies: Vec<Value> = vec![
        Value::Null,
        json!(42),
        json!("text"),
        json!([]),
        json!({}),
        json!({"messages": "not-an-array"}),
        json!({"messages": [null, 42, "x", [], {}]}),
        json!({"messages": [{"role": 1, "content": [{"type": "text", "text": 2}]}]}),
        json!({"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": 3}}]}]}),
        json!({"contents": [{"parts": [{"text": null}, {"inlineData": {"data": 1}}]}]}),
        json!({"system": [{"type": "text"}], "tools": [{"name": 1, "input_schema": "x"}]}),
        json!({"max_tokens": -1, "temperature": "hot", "messages": [{"role": "user", "content": "hi"}]}),
        // Wide (not deep) flood: 5k messages.
        json!({"messages": (0..5000).map(|_| json!({"role": "user", "content": "hi"})).collect::<Vec<_>>() }),
    ];
    for body in &bodies {
        // Each translator either shapes a result or returns Err;
        // a panic on hostile shapes is the failure mode under test.
        let _ = openai_to_claude_request(&model, body, &json!(false), &json!({}));
        let _ = claude_to_open_ai_request(&model, body, &json!(false), &json!({}), &json!({}));
        let _ = gemini_to_open_ai_request(&model, body, &json!(false));
    }
    // safeParseJSON on truncated / huge / nested text.
    for text in [
        "",
        "{",
        "[1,2",
        "{\"a\":}",
        "nul",
        "1e999999",
        &"[".repeat(500),
        &"x".repeat(1_000_000),
    ] {
        let _ = safe_parse_json(text, &json!({"fallback": true}));
    }
}

// ---------------------------------------------------------------------------
// Core guards used by the server wiring
// ---------------------------------------------------------------------------

#[test]
fn core_security_helpers() {
    use openproxy_core::json_depth::{check_json_depth, MAX_JSON_DEPTH};
    use openproxy_core::lib_auth::{client_ip_from_peer, constant_time_eq};
    use openproxy_core::ssrf_guard::{assert_public_url, is_blocked_host};

    assert!(constant_time_eq("abc", "abc"));
    assert!(!constant_time_eq("abc", "abd"));
    assert!(!constant_time_eq("abc", "abcd"));
    assert_eq!(client_ip_from_peer("203.0.113.9"), "203.0.113.9");
    assert_eq!(client_ip_from_peer(""), "unknown");

    let deep = "[".repeat(MAX_JSON_DEPTH + 1);
    assert!(check_json_depth(deep.as_bytes()).is_err());
    assert!(check_json_depth(br#"{"a":[1,2,3]}"#).is_ok());

    for host in ["LOCALHOST.", "[::1]", "metadata.google.internal."] {
        assert!(is_blocked_host(host), "{host}");
    }
    assert!(assert_public_url("http://169.254.169.254/latest/meta-data/").is_err());
    assert!(assert_public_url("https://user:pass@example.com/").is_err());
    assert!(assert_public_url("https://example.com/").is_ok());
}

#[tokio::test]
async fn require_api_key_enforced_even_for_local_callers() {
    // Oracle chat.js:78-89: settings.requireApiKey (default true in
    // db settings) rejects missing/invalid keys with the OpenAI
    // envelope even for local callers — the guard's local bypass is
    // not a substitute.
    let (app, store) = test_app_with(true, true);
    store
        .create_api_key(
            &json!("valid"),
            "machine",
            "sk-test-valid",
            "key-valid",
            "2026-12-12T00:00:00.000Z",
            1,
            "[]",
        )
        .unwrap();
    let (status, body) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &[],
        Some(r#"{"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    assert_eq!(
        body,
        json!({"error": {
            "message": "Missing API key",
            "type": "authentication_error",
            "code": "invalid_api_key",
        }})
    );
    let (status, body) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        &[("authorization", "Bearer sk-invalid")],
        Some(r#"{"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    assert_eq!(body["error"]["message"], json!("Invalid API key"));
    // Valid key (header and percent-encoded ?key=) passes the gate;
    // the handler then fails on credentials, not auth.
    for (uri, headers) in [
        (
            "/v1/chat/completions",
            vec![("authorization", "Bearer sk-test-valid")],
        ),
        ("/v1/chat/completions?key=sk%2Dtest-valid", vec![]),
    ] {
        let (status, body) = call(
            &app,
            "POST",
            uri,
            &headers,
            Some(r#"{"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}]}"#),
        )
        .await;
        assert_ne!(status, StatusCode::UNAUTHORIZED, "uri {uri} body: {body}");
    }
    // Every requireApiKey inference handler, local caller, no key.
    for (method, uri, payload) in [
        (
            "POST",
            "/v1/embeddings",
            Some(r#"{"model":"openai/text-embedding-3-small","input":"hi"}"#),
        ),
        (
            "POST",
            "/v1/images/generations",
            Some(r#"{"model":"openai/dall-e-3","prompt":"hi"}"#),
        ),
        (
            "POST",
            "/v1/audio/speech",
            Some(r#"{"model":"openai/tts-1","input":"hi"}"#),
        ),
        (
            "POST",
            "/v1/search",
            Some(r#"{"provider":"tavily","query":"hi"}"#),
        ),
        (
            "POST",
            "/v1/web/fetch",
            Some(r#"{"provider":"jina-reader","url":"https://example.com"}"#),
        ),
        (
            "POST",
            "/v1/systemone",
            Some(r#"{"model":"openai/gpt-4o","state":{},"questions":{}}"#),
        ),
        (
            "POST",
            "/v1/responses",
            Some(r#"{"model":"openai/gpt-4o","input":"hi"}"#),
        ),
        (
            "POST",
            "/v1/messages",
            Some(r#"{"model":"anthropic/claude-sonnet-4-20250514","messages":[]}"#),
        ),
        (
            "POST",
            "/v1/videos/generations",
            Some(r#"{"model":"xai/grok-imagine-video","prompt":"hi"}"#),
        ),
        ("GET", "/v1/videos/abc123", None),
        (
            "POST",
            "/v1beta/models/gemini-2.5-flash:generateContent",
            Some(r#"{"contents":[]}"#),
        ),
    ] {
        let (status, body) = call(&app, method, uri, &[], payload).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "uri {uri} body: {body}");
        assert_eq!(
            body["error"]["message"],
            json!("Missing API key"),
            "uri {uri}"
        );
        assert_eq!(
            body["error"]["type"],
            json!("authentication_error"),
            "uri {uri}"
        );
    }
    // Gemini-native TTS keeps its {error:{message}} envelope.
    let (status, body) = call(
        &app,
        "POST",
        "/v1beta/models/gemini-2.5-flash-preview-tts:generateContent",
        &[],
        Some(r#"{"contents":[{"parts":[{"text":"hi"}]}]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    assert_eq!(body, json!({"error": {"message": "Missing API key"}}));
    // Models / count_tokens have no requireApiKey check in the oracle.
    let (status, _) = call(&app, "GET", "/v1/models", &[], None).await;
    assert_ne!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(
        &app,
        "POST",
        "/v1/messages/count_tokens",
        &[],
        Some(r#"{"model":"anthropic/claude-sonnet-4-20250514","messages":[]}"#),
    )
    .await;
    assert_ne!(status, StatusCode::UNAUTHORIZED);
    // Malformed JSON is rejected before the key check (oracle order).
    let (status, body) = call(&app, "POST", "/v1/chat/completions", &[], Some("{not json")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert_eq!(body["error"]["message"], json!("Invalid JSON body"));
}

#[tokio::test]
async fn malformed_chat_oracle_messages() {
    let app = test_app();
    for (payload, message) in [("{not json", "Invalid JSON body"), ("{}", "Missing model")] {
        let (status, body) = call(&app, "POST", "/v1/chat/completions", &[], Some(payload)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "payload {payload}: {body}");
        assert_eq!(
            body["error"]["message"],
            json!(message),
            "payload: {payload}"
        );
        assert_eq!(body["error"]["type"], json!("invalid_request_error"));
        assert_eq!(body["error"]["code"], json!("bad_request"));
    }
}
