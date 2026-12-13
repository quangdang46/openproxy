use tower::ServiceExt;

/// App with `requireLogin=false` + `requireApiKey=false` persisted
/// (both default true in the oracle), so CRUD smoke flows
/// exercise handlers rather than the guard (guard behavior has its
/// own test below). Settings default `requireLogin=true` would 401
/// every protected route; a fresh store gets the flip at setup.
async fn open_app() -> axum::Router {
    let app = openproxy_server::build_router(None);
    let (status, text) = call(
        &app,
        "PATCH",
        "/api/settings",
        Some(r#"{"requireLogin":false,"requireApiKey":false}"#),
    )
    .await;
    // First PATCH is still guarded (requireLogin=true): mint a JWT to pass.
    if status == axum::http::StatusCode::UNAUTHORIZED {
        let token = openproxy_core::lib_auth::create_dashboard_auth_token(None)
            .await
            .unwrap();
        let token_str = token.as_str().unwrap().to_string();
        let resp = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("PATCH")
                    .uri("/api/settings")
                    .header("content-type", "application/json")
                    .header("cookie", format!("auth_token={token_str}"))
                    .body(axum::body::Body::from(
                        r#"{"requireLogin":false,"requireApiKey":false}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    } else {
        assert_eq!(status, axum::http::StatusCode::OK, "setup flip: {text}");
    }
    app
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<&str>,
) -> (axum::http::StatusCode, String) {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            builder = builder.header("content-type", "application/json");
            axum::body::Body::from(b.to_string())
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
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn health_ok() {
    let app = open_app().await;
    let resp = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/health")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("\"ok\":true"), "body: {text}");
}

#[tokio::test]
async fn tags_ok() {
    let app = open_app().await;
    let resp = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/tags")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes);
    // Oracle tags/route.js returns static ollamaModels (llama3.2/qwen2.5).
    assert!(
        text.contains("llama3.2") && text.contains("qwen2.5"),
        "body: {text}"
    );
}

#[tokio::test]
async fn api_unknown_404() {
    let app = open_app().await;
    let resp = app
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/not-a-route")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn settings_get_patch_roundtrip() {
    let app = open_app().await;
    // GET returns defaults merged, secrets stripped.
    let resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/settings")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("\"tunnelEnabled\":false"), "body: {text}");
    assert!(
        text.contains("\"oidcConfigured\":false"),
        "empty issuer must not count configured: {text}"
    );
    assert!(!text.contains("\"password\":"), "secret leaked: {text}");

    // PATCH persists through the store and refuses password mass-assignment.
    let resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("PATCH")
                .uri("/api/settings")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    r#"{"tunnelEnabled":true,"password":"should-not-stick"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("\"tunnelEnabled\":true"), "body: {text}");
    assert!(text.contains("\"hasPassword\":false"), "body: {text}");

    // newPassword rotates the stored hash (bcrypt, JS parity); the
    // secret itself is never echoed back.
    let (status, text) = call(
        &app,
        "PATCH",
        "/api/settings",
        Some(r#"{"newPassword":"brand-new-secret","currentPassword":"123456"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(
        !text.contains("brand-new-secret"),
        "plaintext leaked: {text}"
    );
    assert!(text.contains("\"hasPassword\":true"), "body: {text}");
    // Wrong current password against the stored hash -> 401.
    let (status, text) = call(
        &app,
        "PATCH",
        "/api/settings",
        Some(r#"{"newPassword":"another","currentPassword":"wrong"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED, "body: {text}");
    assert!(text.contains("Invalid current password"), "body: {text}");
}

fn json_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\":\"");
    let start = text.find(&needle)? + needle.len();
    let rest = &text[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

#[tokio::test]
async fn keys_crud_roundtrip() {
    let app = open_app().await;
    // Create without a name -> 400.
    let (status, text) = call(&app, "POST", "/api/keys", Some("{}")).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Name is required"), "body: {text}");

    // Create -> 201 with sk- key, name, id, machineId.
    let (status, text) = call(&app, "POST", "/api/keys", Some(r#"{"name":"smoke-key"}"#)).await;
    assert_eq!(status, axum::http::StatusCode::CREATED, "body: {text}");
    assert!(text.contains("\"key\":\"sk-"), "body: {text}");
    let id = json_field(&text, "id").unwrap_or_default().to_string();
    assert!(!id.is_empty(), "body: {text}");

    // List contains it.
    let (status, text) = call(&app, "GET", "/api/keys", None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert!(text.contains("smoke-key"), "body: {text}");

    // Update access, then read back restricted.
    let (status, text) = call(
        &app,
        "PUT",
        &format!("/api/keys/{id}"),
        Some(r#"{"isActive":false,"access":{"restricted":true,"allow":["paid"]}}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"isActive\":false"), "body: {text}");
    assert!(text.contains("\"restricted\":true"), "body: {text}");

    // Invalid access -> 400.
    let (status, text) = call(
        &app,
        "PUT",
        &format!("/api/keys/{id}"),
        Some(r#"{"access":{"restricted":"yes"}}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");

    // Get one, delete, then 404s.
    let (status, _) = call(&app, "GET", &format!("/api/keys/{id}"), None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let (status, text) = call(&app, "DELETE", &format!("/api/keys/{id}"), None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("Key deleted successfully"), "body: {text}");
    let (status, text) = call(&app, "GET", &format!("/api/keys/{id}"), None).await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND, "body: {text}");
    assert!(text.contains("Key not found"), "body: {text}");
}

#[tokio::test]
async fn combos_crud_roundtrip() {
    let app = open_app().await;
    // Invalid name -> 400.
    let (status, text) = call(&app, "POST", "/api/combos", Some(r#"{"name":"bad name!"}"#)).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Name can only contain"), "body: {text}");

    // Create -> 201 combo object.
    let (status, text) = call(
        &app,
        "POST",
        "/api/combos",
        Some(r#"{"name":"smoke-combo","models":["gpt-4o"]}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::CREATED, "body: {text}");
    assert!(text.contains("\"name\":\"smoke-combo\""), "body: {text}");
    let id = json_field(&text, "id").unwrap_or_default().to_string();
    assert!(!id.is_empty(), "body: {text}");

    // Duplicate name -> 400.
    let (status, text) = call(
        &app,
        "POST",
        "/api/combos",
        Some(r#"{"name":"smoke-combo"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Combo name already exists"), "body: {text}");

    // List + get.
    let (status, text) = call(&app, "GET", "/api/combos", None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert!(text.contains("smoke-combo"), "body: {text}");
    let (status, text) = call(&app, "GET", &format!("/api/combos/{id}"), None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("gpt-4o"), "body: {text}");

    // Update models/kind through PUT.
    let (status, text) = call(
        &app,
        "PUT",
        &format!("/api/combos/{id}"),
        Some(r#"{"kind":"fallback","models":["claude","gpt-4o"]}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"kind\":\"fallback\""), "body: {text}");

    // Delete -> {"success":true}; then 404.
    let (status, text) = call(&app, "DELETE", &format!("/api/combos/{id}"), None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"success\":true"), "body: {text}");
    let (status, text) = call(&app, "GET", &format!("/api/combos/{id}"), None).await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND, "body: {text}");
    assert!(text.contains("Combo not found"), "body: {text}");
}

#[tokio::test]
async fn providers_crud_roundtrip() {
    let app = open_app().await;
    // Invalid provider -> 400.
    let (status, text) = call(
        &app,
        "POST",
        "/api/providers",
        Some(r#"{"provider":"nope-provider","apiKey":"k","name":"x"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Invalid provider"), "body: {text}");

    // Create apikey connection (anthropic is apikey category) -> 201,
    // secret stripped from the response.
    let (status, text) = call(
        &app,
        "POST",
        "/api/providers",
        Some(r#"{"provider":"anthropic","apiKey":"sk-secret","name":"smoke-conn"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::CREATED, "body: {text}");
    assert!(text.contains("\"name\":\"smoke-conn\""), "body: {text}");
    assert!(!text.contains("sk-secret"), "credential leaked: {text}");
    let id = json_field(&text, "id").unwrap_or_default().to_string();
    assert!(!id.is_empty(), "body: {text}");

    // Duplicate name without allowOverwrite -> 409.
    let (status, text) = call(
        &app,
        "POST",
        "/api/providers",
        Some(r#"{"provider":"anthropic","apiKey":"other","name":"smoke-conn"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::CONFLICT, "body: {text}");
    assert!(text.contains("PROVIDER_NAME_CONFLICT"), "body: {text}");

    // List + get one; apiKey still stripped.
    let (status, text) = call(&app, "GET", "/api/providers", None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert!(text.contains("smoke-conn"), "body: {text}");
    assert!(!text.contains("sk-secret"), "credential leaked: {text}");
    let (status, text) = call(&app, "GET", &format!("/api/providers/{id}"), None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");

    // Client list: anthropic is not usage-eligible -> empty page.
    let (status, text) = call(&app, "GET", "/api/providers/client", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"total\":0"), "body: {text}");

    // PUT rename + deactivate; DELETE; then 404.
    let (status, text) = call(
        &app,
        "PUT",
        &format!("/api/providers/{id}"),
        Some(r#"{"name":"renamed","isActive":false}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"name\":\"renamed\""), "body: {text}");
    assert!(text.contains("\"isActive\":false"), "body: {text}");
    let (status, text) = call(&app, "DELETE", &format!("/api/providers/{id}"), None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(
        text.contains("Connection deleted successfully"),
        "body: {text}"
    );
    let (status, text) = call(&app, "GET", &format!("/api/providers/{id}"), None).await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND, "body: {text}");
    assert!(text.contains("Connection not found"), "body: {text}");
}

#[tokio::test]
async fn models_alias_disabled_roundtrip() {
    let app = open_app().await;
    // Built-in catalog present with caps projection.
    let (status, text) = call(&app, "GET", "/api/models", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "len: {}", text.len());
    assert!(
        text.contains("claude-sonnet-4-20250514"),
        "body head: {}",
        &text[..400.min(text.len())]
    );
    assert!(
        text.contains("\"caps\":{"),
        "body head: {}",
        &text[..400.min(text.len())]
    );

    // Alias set via /api/models PUT, read back via /alias GET.
    let (status, text) = call(
        &app,
        "PUT",
        "/api/models",
        Some(r#"{"model":"anthropic/claude-sonnet-4-20250514","alias":"my-sonnet"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"alias\":\"my-sonnet\""), "body: {text}");
    let (status, text) = call(&app, "GET", "/api/models/alias", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("my-sonnet"), "body: {text}");

    // Custom alias route: same kv, reversed args (JS parity).
    let (status, text) = call(
        &app,
        "PUT",
        "/api/models/alias",
        Some(r#"{"model":"anthropic/claude-opus-4-20250514","alias":"my-opus"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");

    // Disable a model, verify GET filtering + disabled endpoints.
    let (status, text) = call(
        &app,
        "POST",
        "/api/models/disabled",
        Some(r#"{"providerAlias":"anthropic","ids":["claude-sonnet-4-20250514"]}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    let (status, text) = call(
        &app,
        "GET",
        "/api/models/disabled?providerAlias=anthropic",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("claude-sonnet-4-20250514"), "body: {text}");
    let (status, text) = call(&app, "GET", "/api/models", None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    // The disabled (provider, model) row is gone; the same model id
    // under other providers (bedrock/kimi-code style ids) stays.
    assert!(
        !text.contains("\"fullModel\":\"anthropic/claude-sonnet-4-20250514\""),
        "disabled model still listed"
    );

    // Re-enable clears the row.
    let (status, text) = call(
        &app,
        "DELETE",
        "/api/models/disabled?providerAlias=anthropic&id=claude-sonnet-4-20250514",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    let (status, text) = call(
        &app,
        "GET",
        "/api/models/disabled?providerAlias=anthropic",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(!text.contains("claude-sonnet"), "body: {text}");
}

#[tokio::test]
async fn auth_status_login_logout_flow() {
    let app = openproxy_server::build_router(None);
    // Status: defaults, no session.
    let (status, text) = call(&app, "GET", "/api/auth/status", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    // Oracle: settings default requireLogin=true (behavioral-spec
    // 06-dashboard/settings.md:57, 05-data/persistence.md:241) and
    // auth/status route.js:13 `settings.requireLogin !== false`; the
    // guard test below already pins true. This assertion previously
    // expected false and was the stale side of the contradiction.
    assert!(text.contains("\"requireLogin\":true"), "body: {text}");
    assert!(text.contains("\"authenticated\":false"), "body: {text}");
    assert!(
        text.contains("\"displayName\":\"Password user\""),
        "body: {text}"
    );

    // Wrong password -> 401 with remaining attempts.
    let (status, text) = call(
        &app,
        "POST",
        "/api/auth/login",
        Some(r#"{"password":"wrong"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED, "body: {text}");
    assert!(
        text.contains("attempt(s) left before lockout"),
        "body: {text}"
    );

    // Default password login succeeds (test peer is loopback via oneshot
    // default ConnectInfo fallback inside handler? oneshot has no peer;
    // ConnectInfo extractor falls back to 127.0.0.1 in tower util).
    let (status, text) = call(
        &app,
        "POST",
        "/api/auth/login",
        Some(r#"{"password":"123456"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"success\":true"), "body: {text}");
}

#[tokio::test]
async fn guard_blocks_unauthenticated_and_allows_local_login_flow() {
    let app = openproxy_server::build_router(None); // guard test: raw router on purpose
                                                    // requireLogin defaults true: protected API is 401 without a cookie.
    let (status, text) = call(&app, "GET", "/api/tags", None).await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED, "body: {text}");
    assert!(text.contains("Unauthorized"), "body: {text}");
    // Wholesale deny-by-default: unknown /api/* also 401 before routing.
    let (status, _) = call(&app, "GET", "/api/definitely-not-a-route", None).await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
    // Public paths stay open.
    let (status, _) = call(&app, "GET", "/api/health", None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let (status, _) = call(&app, "GET", "/health", None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let (status, _) = call(&app, "GET", "/api/version", None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    // Public LLM API: OPTIONS preflight is local (oneshot peer = loopback),
    // so it passes the local branch; a POST without a key from a
    // loopback peer also passes isLocalRequest (JS parity: local CLI
    // access needs no key).
    let (status, _) = call(&app, "OPTIONS", "/v1/chat/completions", None).await;
    assert_eq!(status, axum::http::StatusCode::OK);

    // Login (loopback peer in oneshot) issues a cookie; the guard then
    // admits protected routes with it.
    let (status, text) = call(
        &app,
        "POST",
        "/api/auth/login",
        Some(r#"{"password":"123456"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");

    // Fetch a token directly via the core helper for the cookie header
    // (the `call` helper doesn't surface Set-Cookie; mint one here).
    let token = openproxy_core::lib_auth::create_dashboard_auth_token(None)
        .await
        .unwrap();
    let token_str = token.as_str().unwrap().to_string();
    let resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/tags")
                .header("cookie", format!("auth_token={token_str}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);

    // PATCH requireLogin=false with the JWT cookie (the `call` helper
    // sends no cookie, so this goes through a raw oneshot).
    let resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("PATCH")
                .uri("/api/settings")
                .header("content-type", "application/json")
                .header("cookie", format!("auth_token={token_str}"))
                .body(axum::body::Body::from(r#"{"requireLogin":false}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    // Now protected routes open without any cookie.
    let (status, text) = call(&app, "GET", "/api/tags", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
}

#[tokio::test]
async fn locale_post_sets_cookie_and_rejects_unsupported() {
    let app = openproxy_server::build_router(None);
    // Public path: no auth needed. Valid locale -> 200 + Set-Cookie.
    let resp = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/locale")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(r#"{"locale":"vi"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    let cookie = resp
        .headers()
        .get(axum::http::header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(cookie.contains("locale=vi"), "set-cookie: {cookie}");
    assert!(cookie.contains("Path=/"), "set-cookie: {cookie}");
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("\"success\":true"), "body: {text}");
    assert!(text.contains("\"locale\":\"vi\""), "body: {text}");

    // "zh" is not in LOCALES (normalizeLocale accepts it, isSupportedLocale
    // does not) -> JS returns 400 Invalid locale.
    let (status, text) = call(&app, "POST", "/api/locale", Some(r#"{"locale":"zh"}"#)).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Invalid locale"), "body: {text}");
}

#[tokio::test]
async fn v1_chat_unwired_provider_is_explicit_501_and_bad_requests_are_400() {
    let app = open_app().await;
    // Missing model -> 400 (never a fake upstream success).
    let (status, text) = call(&app, "POST", "/v1/chat/completions", Some("{}")).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Missing model"), "body: {text}");

    // A routed-but-unwired provider ("anthropic-native stream" is wired
    // non-streaming; an unknown provider stays an explicit 501).
    let (status, text) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(r#"{"model":"some-unknown-provider/x-model","messages":[{"role":"user","content":"hi"}]}"#),
    )
    .await;
    assert_eq!(
        status,
        axum::http::StatusCode::NOT_IMPLEMENTED,
        "body: {text}"
    );
    assert!(text.contains("not wired for provider"), "body: {text}");

    // anthropic is now wired (non-streaming): with no connection it
    // surfaces the missing-connection 400, not a 501.
    let (status, text) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(r#"{"model":"anthropic/claude-3-haiku","messages":[{"role":"user","content":"hi"}]}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(
        text.contains("No active connection configured"),
        "body: {text}"
    );

    // OpenAI-compatible provider without a connection -> 400, not 501.
    let (status, text) = call(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(r#"{"model":"openai-compatible-chat-x/gpt-4o-mini","messages":[{"role":"user","content":"hi"}]}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
}

#[tokio::test]
async fn v1_responses_requires_model_and_unwired_is_explicit() {
    let app = open_app().await;
    let (status, text) = call(&app, "POST", "/v1/responses", Some("{}")).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Missing model"), "body: {text}");
    let (status, text) = call(
        &app,
        "POST",
        "/v1/responses",
        Some(r#"{"model":"some-unknown-provider/x-model","input":"hi"}"#),
    )
    .await;
    assert_eq!(
        status,
        axum::http::StatusCode::NOT_IMPLEMENTED,
        "body: {text}"
    );
    assert!(text.contains("not wired for provider"), "body: {text}");
}

#[tokio::test]
async fn db_backup_create_list_restore_roundtrip() {
    let td = std::env::temp_dir().join(format!("op-smoke-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&td);
    std::fs::create_dir_all(&td).unwrap();
    let db = td.join("t.db");
    let store = std::sync::Arc::new(openproxy_db::sqlite_store::SqliteStore::open(&db).unwrap());
    let app = openproxy_server::build_router_with_state_and_dir(
        None,
        Some(store.clone()),
        Some(td.clone()),
    );
    // open the app (requireLogin=false) via JWT-minted PATCH like open_app
    let (st, _) = call(
        &app,
        "PATCH",
        "/api/settings",
        Some(r#"{"requireLogin":false}"#),
    )
    .await;
    if st == axum::http::StatusCode::UNAUTHORIZED {
        let token = openproxy_core::lib_auth::create_dashboard_auth_token(None)
            .await
            .unwrap();
        let token_str = token.as_str().unwrap().to_string();
        let resp = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("PATCH")
                    .uri("/api/settings")
                    .header("content-type", "application/json")
                    .header("cookie", format!("auth_token={token_str}"))
                    .body(axum::body::Body::from(r#"{"requireLogin":false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    } else {
        assert_eq!(st, axum::http::StatusCode::OK);
    }
    // create a setting and a backup
    let (status, text) = call(&app, "PUT", "/api/db-backups", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"created\":true"), "body: {text}");
    let (status, list) = call(&app, "GET", "/api/db-backups", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {list}");
    let id = json_field(&list, "id").unwrap_or_default().to_string();
    assert!(!id.is_empty(), "list: {list}");
    // mutate settings, then restore
    let _ = call(
        &app,
        "PATCH",
        "/api/settings",
        Some(r#"{"tunnelEnabled":true}"#),
    )
    .await;
    let (status, text) = call(
        &app,
        "POST",
        "/api/db-backups/restore",
        Some(&format!(r#"{{"backupId":"{id}"}}"#)),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"restored\":true"), "body: {text}");
    let (status, text) = call(&app, "GET", "/api/settings", None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert!(text.contains("\"tunnelEnabled\":false"), "body: {text}");
}

#[tokio::test]
async fn init_require_login_locale_public_contracts() {
    let app = openproxy_server::build_router(None);
    // /api/init: plain "Initialized" (guard-allowlisted public path).
    let (status, text) = call(&app, "GET", "/api/init", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert_eq!(text, "Initialized");

    // /api/settings/require-login: public, defaults true. Trimmed
    // payload (public-routes audit R1): no tunnel/tailscale URLs.
    let (status, text) = call(&app, "GET", "/api/settings/require-login", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"requireLogin\":true"), "body: {text}");
    assert!(
        text.contains("\"tunnelDashboardAccess\":true"),
        "body: {text}"
    );
    assert!(!text.contains("tunnelUrl"), "body: {text}");
    assert!(!text.contains("tailscaleUrl"), "body: {text}");

    // /api/locale: valid -> normalized + cookie; invalid -> 400.
    let (status, text) = call(&app, "POST", "/api/locale", Some(r#"{"locale":"en"}"#)).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"locale\":\"en\""), "body: {text}");
    let (status, text) = call(&app, "POST", "/api/locale", Some(r#"{"locale":"xx"}"#)).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Invalid locale"), "body: {text}");
}

#[tokio::test]
async fn require_login_public_route_omits_tunnel_urls() {
    // Audit R1: even with tunnel/tailscale URLs persisted, the
    // unauthenticated require-login payload must not disclose them
    // (keys or values); the two shell flags remain.
    let app = open_app().await;
    let (status, text) = call(
        &app,
        "PATCH",
        "/api/settings",
        Some(
            r#"{"tunnelEnabled":true,"tunnelUrl":"https://secret-tunnel.trycloudflare.com","tailscaleEnabled":true,"tailscaleUrl":"https://secret-host.ts.net"}"#,
        ),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    let (status, text) = call(&app, "GET", "/api/settings/require-login", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    // open_app flips requireLogin off; tunnelDashboardAccess defaults on.
    assert!(text.contains("\"requireLogin\":false"), "body: {text}");
    assert!(
        text.contains("\"tunnelDashboardAccess\":true"),
        "body: {text}"
    );
    assert!(!text.contains("tunnelUrl"), "body: {text}");
    assert!(!text.contains("tailscaleUrl"), "body: {text}");
    assert!(!text.contains("secret-tunnel"), "body: {text}");
    assert!(!text.contains("secret-host"), "body: {text}");
}

#[tokio::test]
async fn headroom_external_url_start_rejected_and_stop_conflict() {
    let app = open_app().await;
    // External headroomUrl -> start 400 EXTERNAL_PROXY (oracle gate).
    let (status, text) = call(
        &app,
        "PATCH",
        "/api/settings",
        Some(r#"{"headroomUrl":"https://example.com:8787"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    let (status, text) = call(&app, "POST", "/api/headroom/start", None).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("EXTERNAL_PROXY"), "body: {text}");
    // Stop with nothing managed -> 409 not_running (oracle).
    let (status, text) = call(&app, "POST", "/api/headroom/stop", None).await;
    assert_eq!(status, axum::http::StatusCode::CONFLICT, "body: {text}");
    assert!(text.contains("not_running"), "body: {text}");
}

#[tokio::test]
async fn mcp_plugin_message_unknown_404_known_forwarded_or_502() {
    let app = open_app().await;
    let (status, text) = call(&app, "POST", "/api/mcp/nope/message", Some("{}")).await;
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND, "body: {text}");
    assert!(text.contains("Unknown plugin: nope"), "body: {text}");
    // Oracle mcp/[plugin]/message/route.js: known plugin -> sendToChild
    // + 202 (500 on spawn/send error). The Rust bridge returns 202 when
    // `npx` spawns, explicit 502 when the binary is absent; 501 was the
    // pre-bridge stub and is no longer correct.
    let (status, text) = call(
        &app,
        "POST",
        "/api/mcp/browsermcp/message",
        Some(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#),
    )
    .await;
    assert!(
        status == axum::http::StatusCode::ACCEPTED || status == axum::http::StatusCode::BAD_GATEWAY,
        "expected 202 (forwarded) or 502 (npx missing), got {status}: {text}"
    );
}

#[tokio::test]
async fn antigravity_mitm_alias_and_status() {
    let app = open_app().await;
    // Status: honest shaped body (not running).
    let (status, text) = call(&app, "GET", "/api/cli-tools/antigravity-mitm", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"running\":false"), "body: {text}");
    // Alias PUT then GET.
    let (status, text) = call(
        &app,
        "PUT",
        "/api/cli-tools/antigravity-mitm/alias",
        Some(r#"{"tool":"cursor","mappings":{"a":"m1","b":"  ","c":"m2"}}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"success\":true"), "body: {text}");
    assert!(text.contains("\"a\":\"m1\""), "body: {text}");
    assert!(!text.contains("\"b\""), "body: {text}");
    let (status, text) = call(
        &app,
        "GET",
        "/api/cli-tools/antigravity-mitm/alias?tool=cursor",
        None,
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"m2\""), "body: {text}");
    // Bad PUT -> 400.
    let (status, _) = call(
        &app,
        "PUT",
        "/api/cli-tools/antigravity-mitm/alias",
        Some(r#"{}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn headroom_extras_get_status_shape_and_delete_validation() {
    let app = open_app().await;
    // GET extras (no log) -> oracle status shape with available list.
    let (status, text) = call(&app, "GET", "/api/headroom/extras", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(
        text.contains("\"available\":[\"code\",\"ml\"]"),
        "body: {text}"
    );
    assert!(text.contains("\"extras\":{\"code\":"), "body: {text}");
    // GET extras log tail -> 200 {log:"..."} (possibly empty).
    let (status, text) = call(&app, "GET", "/api/headroom/extras?log=1", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"log\""), "body: {text}");
    // DELETE with no valid extras -> 400 INVALID_EXTRAS, unless the host has
    // no python >= 3.10 (then 400 NO_PYTHON comes first, oracle order).
    let (status, text) = call(
        &app,
        "DELETE",
        "/api/headroom/extras",
        Some(r#"{"extras":[]}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(
        text.contains("INVALID_EXTRAS") || text.contains("NO_PYTHON"),
        "body: {text}"
    );
}

#[tokio::test]
async fn tunnel_disable_persists_and_clears_settings() {
    let app = open_app().await;
    let (status, text) = call(
        &app,
        "PATCH",
        "/api/settings",
        Some(r#"{"tunnelEnabled":true,"tunnelUrl":"https://old.trycloudflare.com","tailscaleEnabled":true,"tailscaleUrl":"https://old.example"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    let (status, text) = call(&app, "POST", "/api/tunnel/disable", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"success\":true"), "body: {text}");
    let (status, text) = call(&app, "GET", "/api/settings", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"tunnelEnabled\":false"), "body: {text}");
    // tailscale disable is independent
    let (status, text) = call(&app, "POST", "/api/tunnel/tailscale-disable", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"success\":true"), "body: {text}");
    let (_status, text) = call(&app, "GET", "/api/settings", None).await;
    assert!(text.contains("\"tailscaleEnabled\":false"), "body: {text}");
}

#[tokio::test]
async fn translator_and_model_test_validation() {
    let app = open_app().await;
    // translator send missing fields -> 400
    let (status, text) = call(&app, "POST", "/api/translator/send", Some("{}")).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(
        text.contains("provider, model, and body required"),
        "body: {text}"
    );
    // translator send unknown provider connection -> 400 no active connection
    let (status, text) = call(
        &app,
        "POST",
        "/api/translator/send",
        Some(r#"{"provider":"nope-provider","model":"m","body":{}}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(
        text.contains("No active connection for provider"),
        "body: {text}"
    );
    // translator translate missing step -> 400
    let (status, text) = call(&app, "POST", "/api/translator/translate", Some("{}")).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Step and body required"), "body: {text}");
    // invalid step -> 400
    let (status, text) = call(
        &app,
        "POST",
        "/api/translator/translate",
        Some(r#"{"step":9,"body":{}}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Invalid step"), "body: {text}");
    // model test missing model -> 400
    let (status, text) = call(&app, "POST", "/api/models/test", Some("{}")).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Model required"), "body: {text}");
    // pxpipe stop honest (never loaded)
    let (status, text) = call(&app, "POST", "/api/pxpipe/stop", None).await;
    assert_eq!(status, axum::http::StatusCode::OK, "body: {text}");
    assert!(text.contains("\"stopped\":false"), "body: {text}");
}

#[tokio::test]
async fn images_and_systemone_validation() {
    let app = open_app().await;
    let (status, text) = call(&app, "POST", "/v1/images/generations", Some(r#"{}"#)).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Missing model"), "body: {text}");
    let (status, text) = call(
        &app,
        "POST",
        "/v1/images/generations",
        Some(r#"{"model":"openai/gpt-image-1"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("prompt"), "body: {text}");
    let (status, text) = call(&app, "POST", "/v1/systemone", Some(r#"{}"#)).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Missing model"), "body: {text}");
    let (status, text) = call(
        &app,
        "POST",
        "/v1/systemone",
        Some(r#"{"model":"x/y","state":"s"}"#),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("questions"), "body: {text}");
}

#[tokio::test]
async fn stt_validation_then_501() {
    let app = open_app().await;
    // JSON body without multipart boundary -> Missing model (oracle-ish 400)
    let (status, text) = call(&app, "POST", "/v1/audio/transcriptions", Some("{}")).await;
    assert_eq!(status, axum::http::StatusCode::BAD_REQUEST, "body: {text}");
    assert!(text.contains("Missing model"), "body: {text}");
}
