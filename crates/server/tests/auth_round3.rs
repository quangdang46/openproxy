//! Integration tests: auth/web-login.
//!
//! - Browser web-login capture against a local fixture login site
//!   (real Chrome/Chromium over CDP when a binary is discoverable;
//!   honest skip with a printed reason when none exists on the host).
//! - Identity probe on save (fixture `/api/auth/session`).
//! - OIDC callback with ES256 / PS256 / HS256 ID tokens from a
//!   loopback mock IdP, plus alg-confusion / `none` rejection.
//! - SAML ACS with an EncryptedAssertion (AES-256-CBC + RSA-OAEP).
//!
//! Everything is loopback + generated test keys; no real provider,
//! IdP, or credential is contacted. Env seams are process-global, so
//! tests take a serial lock and restore env afterwards.

use std::collections::HashMap;
use std::sync::Arc;

use axum::http::{HeaderMap, StatusCode};
use base64::Engine as _;
use serde_json::{json, Value};
use tower::ServiceExt as _;

fn serial() -> &'static tokio::sync::Mutex<()> {
    static S: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    S.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "openproxy-round3-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct TestApp {
    app: axum::Router,
    store: Arc<openproxy_db::sqlite_store::SqliteStore>,
    dir: std::path::PathBuf,
}

fn test_app(tag: &str) -> TestApp {
    let store = Arc::new(openproxy_db::sqlite_store::SqliteStore::open_in_memory().unwrap());
    store
        .update_settings(&json!({"requireLogin": false}))
        .unwrap();
    let dir = temp_dir(tag);
    let app = openproxy_server::build_router_with_state_and_dir(
        None,
        Some(store.clone()),
        Some(dir.clone()),
    );
    TestApp { app, store, dir }
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<String>,
) -> (StatusCode, HeaderMap, String) {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let resp = app
        .clone()
        .oneshot(
            builder
                .body(body.map(axum::body::Body::from).unwrap_or_default())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// Env guard: set vars for the test, restore on drop.
struct EnvGuard {
    saved: Vec<(String, Option<String>)>,
}

impl EnvGuard {
    fn set(pairs: &[(&str, &str)]) -> Self {
        let mut saved = Vec::new();
        for (key, value) in pairs {
            saved.push((key.to_string(), std::env::var(key).ok()));
            unsafe { std::env::set_var(key, value) };
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.saved.drain(..) {
            match value {
                Some(v) => unsafe { std::env::set_var(&key, v) },
                None => unsafe { std::env::remove_var(&key) },
            }
        }
    }
}

/// Find a browser binary for the fixture test: explicit test env,
/// product discovery, or the cache outside the repo
/// (`~/workspace/openproxy-work/browser-cache`, populated with
/// `npx @puppeteer/browsers install chrome-headless-shell`).
fn find_test_browser() -> Option<std::path::PathBuf> {
    if let Ok(path) = std::env::var("OPENPROXY_TEST_BROWSER_BIN") {
        if std::path::Path::new(&path).exists() {
            return Some(std::path::PathBuf::from(path));
        }
    }
    if let Some(found) = openproxy_auth::browser_capture::discover_browser_binary(None) {
        return Some(found);
    }
    let cache = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../openproxy-work/browser-cache/browsers");
    let mut candidates = Vec::new();
    fn walk(dir: &std::path::Path, depth: usize, out: &mut Vec<std::path::PathBuf>) {
        if depth == 0 {
            return;
        }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, depth - 1, out);
                } else if matches!(
                    entry.file_name().to_string_lossy().as_ref(),
                    "chrome" | "chrome-headless-shell"
                ) {
                    out.push(path);
                }
            }
        }
    }
    walk(&cache, 5, &mut candidates);
    candidates.sort();
    candidates.into_iter().next()
}

/// Fixture login site + identity endpoint on one loopback server.
/// `/login` sets the grok `sso` cookie (and a localStorage token);
/// `/api/auth/session` answers the grok identity probe shape.
async fn fixture_site() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = text
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .split('?')
                    .next()
                    .unwrap_or("/")
                    .to_string();
                let resp = match path.as_str() {
                    "/login" => {
                        let body = "<html><head><title>Fixture Login</title></head><body>\
                            <h1>Logged in</h1><script>\
                            localStorage.setItem('userToken', JSON.stringify({value:'fixture-token-0123456789'}));\
                            </script></body></html>";
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\
                             Set-Cookie: sso=fixture-sso-value; Path=/\r\n\
                             Set-Cookie: cf_clearance=fixture-cf; Path=/\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                    "/api/auth/session" => {
                        let body = r#"{"status":"authenticated","session":{"email":"fixture@example.com"}}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                    _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string(),
                };
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn browser_web_login_capture_fixture_and_identity_save() {
    let _guard = serial().lock().await;
    let Some(browser) = find_test_browser() else {
        eprintln!(
            "SKIP browser_web_login_capture_fixture: no Chrome/Chromium binary \
             discoverable on this host (set OPENPROXY_TEST_BROWSER_BIN)"
        );
        return;
    };
    eprintln!("browser fixture using {}", browser.display());
    let fixture = fixture_site().await;
    let _env = EnvGuard::set(&[
        ("OPENPROXY_BROWSER_BIN", browser.to_str().unwrap()),
        ("OPENPROXY_WEB_LOGIN_LOGIN_URL", &format!("{fixture}/login")),
        ("OPENPROXY_WEB_IDENTITY_ORIGIN_OVERRIDE", &fixture),
        ("OPENPROXY_WEB_LOGIN_HEADLESS", "1"),
        ("OPENPROXY_WEB_LOGIN_TIMEOUT_MS", "30000"),
        ("OPENPROXY_WEB_LOGIN_POLL_MS", "250"),
    ]);
    // A stale disable from another test in this process must not leak.
    unsafe { std::env::remove_var("OPENPROXY_WEB_LOGIN_BROWSER") };

    let t = test_app("browser-login");
    let (status, _, body) = call(
        &t.app,
        "POST",
        "/api/providers/web-login",
        &[
            ("host", "localhost:20128"),
            ("content-type", "application/json"),
        ],
        Some(json!({"provider": "grok-web", "profile": "round3"}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["status"], "running", "{body}");

    // Poll GET until the capture lands and the connection persists.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    let mut final_body: Value;
    loop {
        let (status, _, body) = call(
            &t.app,
            "GET",
            "/api/providers/web-login?provider=grok-web",
            &[("host", "localhost:20128")],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        final_body = serde_json::from_str(&body).unwrap();
        if final_body["status"] == "success" && final_body["connectionId"].is_string() {
            break;
        }
        assert!(
            !matches!(
                final_body["status"].as_str(),
                Some("error" | "timeout" | "cancelled")
            ),
            "capture failed: {final_body}"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "capture did not finish: {final_body}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    assert_eq!(final_body["email"], "fixture@example.com", "{final_body}");
    // Credential never returned after persist.
    assert_eq!(final_body["credentialPreview"], Value::Null);

    let conns = t
        .store
        .get_provider_connections(Some("grok-web"), None)
        .unwrap();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0]["email"], "fixture@example.com");
    assert_eq!(conns[0]["name"], "fixture@example.com");
    assert_eq!(conns[0]["testStatus"], "active");
    assert_eq!(conns[0]["authType"], "cookie");
    assert_eq!(conns[0]["providerSpecificData"]["authMethod"], "web-login");
    let api_key = conns[0]["apiKey"].as_str().unwrap_or_default();
    assert!(api_key.contains("sso=fixture-sso-value"), "{api_key}");
    assert!(api_key.contains("cf_clearance=fixture-cf"), "{api_key}");
    // Persistent profile created under the data dir.
    assert!(t.dir.join("browser-profiles/round3").is_dir());
}

#[tokio::test]
async fn browser_web_login_cancel_and_unavailable_501() {
    let _guard = serial().lock().await;
    // Disabled → precise 501 (deterministic on any host).
    let _env = EnvGuard::set(&[("OPENPROXY_WEB_LOGIN_BROWSER", "off")]);
    let t = test_app("browser-off");
    let (status, _, body) = call(
        &t.app,
        "POST",
        "/api/providers/web-login",
        &[
            ("host", "localhost:20128"),
            ("content-type", "application/json"),
        ],
        Some(json!({"provider": "chatgpt-web"}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["code"], "web_login_browser_unavailable");
}

// ---------------------------------------------------------------------------
// OIDC mock IdP (ES256 / PS256 / HS256 / confusion)
// ---------------------------------------------------------------------------

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn serve_routes(port: u16, routes: HashMap<String, String>) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let routes = routes.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = text
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .split('?')
                    .next()
                    .unwrap_or("/")
                    .to_string();
                let body = routes.get(&path).cloned().unwrap_or_default();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });
}

fn claims(issuer: &str) -> Value {
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    json!({
        "iss": issuer, "aud": "test-client", "sub": "user-42",
        "email": "oidc@example.com", "name": "OIDC User",
        "nonce": "nonce-1", "exp": exp,
    })
}

fn jws(header: Value, payload: Value, signature: &[u8]) -> String {
    format!(
        "{}.{}.{}",
        b64url(header.to_string().as_bytes()),
        b64url(payload.to_string().as_bytes()),
        b64url(signature)
    )
}

fn signing_input(header: &Value, payload: &Value) -> String {
    format!(
        "{}.{}",
        b64url(header.to_string().as_bytes()),
        b64url(payload.to_string().as_bytes())
    )
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    use sha2::Digest as _;
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha2::Sha256::digest(key);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let ipad: Vec<u8> = key_block.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = key_block.iter().map(|b| b ^ 0x5c).collect();
    let mut inner = ipad;
    inner.extend_from_slice(data);
    let inner_hash = sha2::Sha256::digest(&inner);
    let mut outer = opad;
    outer.extend_from_slice(&inner_hash);
    sha2::Sha256::digest(&outer).to_vec()
}

/// Run one OIDC callback against a mock IdP serving `id_token`.
/// Returns (location, set-cookies).
async fn oidc_callback_case(
    tag: &str,
    alg: &str,
    make_token: impl FnOnce(&str) -> (String, Value),
) -> (String, Vec<String>) {
    let port = free_port();
    let issuer = format!("http://127.0.0.1:{port}");
    let (id_token, jwks) = make_token(&issuer);
    let mut routes = HashMap::new();
    routes.insert(
        "/.well-known/openid-configuration".to_string(),
        json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "jwks_uri": format!("{issuer}/jwks"),
            "id_token_signing_alg_values_supported": [alg],
        })
        .to_string(),
    );
    routes.insert(
        "/token".to_string(),
        json!({"access_token": "at", "token_type": "Bearer", "id_token": id_token}).to_string(),
    );
    routes.insert("/jwks".to_string(), jwks.to_string());
    serve_routes(port, routes).await;

    let t = test_app(tag);
    t.store
        .update_settings(&json!({
            "authMode": "oidc",
            "oidcIssuerUrl": issuer,
            "oidcClientId": "test-client",
            "oidcClientSecret": "test-secret",
        }))
        .unwrap();
    let (status, headers, _) = call(
        &t.app,
        "GET",
        "/api/auth/oidc/callback?code=authcode&state=state-1",
        &[
            ("host", "localhost:20128"),
            (
                "cookie",
                "oidc_state=state-1; oidc_nonce=nonce-1; oidc_code_verifier=verifier-1",
            ),
        ],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FOUND);
    let location = headers
        .get(axum::http::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let cookies = headers
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect();
    (location, cookies)
}

#[tokio::test]
async fn oidc_callback_es256_ps256_hs256_and_confusion() {
    let _guard = serial().lock().await;

    // ES256 via JWKS EC key.
    let (location, cookies) = oidc_callback_case("oidc-es256", "ES256", |issuer| {
        let (x, y, d) = openproxy_auth::oidc_jwt::es256_test_keypair();
        let header = json!({"alg": "ES256", "kid": "ec1", "typ": "JWT"});
        let payload = claims(issuer);
        let input = signing_input(&header, &payload);
        let sig = openproxy_auth::oidc_jwt::sign_es256_for_test(&d, input.as_bytes());
        (
            format!("{input}.{}", b64url(&sig)),
            json!({"keys": [{"kty": "EC", "crv": "P-256", "kid": "ec1", "use": "sig",
                             "x": b64url(&x), "y": b64url(&y)}]}),
        )
    })
    .await;
    assert!(location.ends_with("/dashboard"), "{location}");
    assert!(cookies.iter().any(|c| c.starts_with("auth_token=")));

    // PS256 via JWKS RSA key.
    let rsa_key = openproxy_auth::rsa_keys::generate_rsa2048().unwrap();
    let (location, cookies) = oidc_callback_case("oidc-ps256", "PS256", |issuer| {
        use rsa::traits::PublicKeyParts as _;
        use sha2::Digest as _;
        let header = json!({"alg": "PS256", "kid": "rsa1", "typ": "JWT"});
        let payload = claims(issuer);
        let input = signing_input(&header, &payload);
        let digest = sha2::Sha256::digest(input.as_bytes());
        let mut rng = getrandom::SysRng;
        let sig = rsa_key
            .sign_with_rng(&mut rng, rsa::Pss::<rsa::sha2::Sha256>::new(), &digest)
            .unwrap();
        let pubkey = rsa::PublicKey::from(&rsa_key);
        (
            format!("{input}.{}", b64url(&sig)),
            json!({"keys": [{"kty": "RSA", "kid": "rsa1", "use": "sig",
                             "n": b64url(&pubkey.n().to_be_bytes_trimmed_vartime()),
                             "e": b64url(&pubkey.e().to_be_bytes_trimmed_vartime())}]}),
        )
    })
    .await;
    assert!(location.ends_with("/dashboard"), "{location}");
    assert!(cookies.iter().any(|c| c.starts_with("auth_token=")));

    // HS256 via client secret, empty JWKS.
    let (location, cookies) = oidc_callback_case("oidc-hs256", "HS256", |issuer| {
        let header = json!({"alg": "HS256", "typ": "JWT"});
        let payload = claims(issuer);
        let input = signing_input(&header, &payload);
        let sig = hmac_sha256(b"test-secret", input.as_bytes());
        (format!("{input}.{}", b64url(&sig)), json!({"keys": []}))
    })
    .await;
    assert!(location.ends_with("/dashboard"), "{location}");
    assert!(cookies.iter().any(|c| c.starts_with("auth_token=")));

    // Alg confusion: HS256 token whose kid names the RSA JWK, signed
    // with the client secret — must be rejected, no session minted.
    let (location, cookies) = oidc_callback_case("oidc-confusion", "HS256", |issuer| {
        use rsa::traits::PublicKeyParts as _;
        let header = json!({"alg": "HS256", "kid": "rsa1", "typ": "JWT"});
        let payload = claims(issuer);
        let input = signing_input(&header, &payload);
        let sig = hmac_sha256(b"test-secret", input.as_bytes());
        let pubkey = rsa::PublicKey::from(&rsa_key);
        (
            format!("{input}.{}", b64url(&sig)),
            json!({"keys": [{"kty": "RSA", "kid": "rsa1", "use": "sig",
                             "n": b64url(&pubkey.n().to_be_bytes_trimmed_vartime()),
                             "e": b64url(&pubkey.e().to_be_bytes_trimmed_vartime())}]}),
        )
    })
    .await;
    assert!(location.contains("/login?error="), "{location}");
    assert!(!cookies.iter().any(|c| c.starts_with("auth_token=")));

    // alg=none rejected.
    let (location, cookies) = oidc_callback_case("oidc-none", "none", |issuer| {
        (
            jws(json!({"alg": "none", "typ": "JWT"}), claims(issuer), b""),
            json!({"keys": []}),
        )
    })
    .await;
    assert!(location.contains("/login?error="), "{location}");
    assert!(!cookies.iter().any(|c| c.starts_with("auth_token=")));
}

// ---------------------------------------------------------------------------
// SAML EncryptedAssertion ACS
// ---------------------------------------------------------------------------

fn format_epoch_utc(epoch: i64) -> String {
    let days = epoch.div_euclid(86_400);
    let secs = epoch.rem_euclid(86_400);
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    if mo <= 2 {
        y += 1;
    }
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

#[tokio::test]
async fn saml_acs_encrypted_assertion() {
    let _guard = serial().lock().await;
    let idp_key = openproxy_auth::rsa_keys::generate_rsa2048().unwrap();
    let idp_cert =
        openproxy_auth::rsa_keys::generate_self_signed_cert_pem(&idp_key, "test-idp").unwrap();
    let sp_key = openproxy_auth::rsa_keys::generate_rsa2048().unwrap();
    let sp_pem = openproxy_auth::rsa_keys::private_key_pkcs1_pem(&sp_key).unwrap();
    let sp_cert =
        openproxy_auth::rsa_keys::generate_self_signed_cert_pem(&sp_key, "openproxy-saml-sp")
            .unwrap();
    let sp_pub = rsa::PublicKey::from(&sp_key);

    let t = test_app("saml-encrypted");
    t.store
        .update_settings(&json!({
            "baseUrl": "http://sp.example.com",
            "samlEntryPoint": "https://idp.example.com/sso",
            "samlIssuer": "urn:9router:sp",
            "samlCert": idp_cert,
            "samlSpPrivateKey": sp_pem,
            "samlSpCert": sp_cert,
        }))
        .unwrap();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    // Wide ±1h validity window (see auth_oauth_round2): expiry is
    // covered deterministically in auth unit tests; a tight
    // window only flakes under parallel test load.
    let not_before = format_epoch_utc(now - 3600);
    let not_on_or_after = format_epoch_utc(now + 3600);
    let assertion = format!(
        "<saml:Assertion xmlns:saml=\"urn:oasis:names:tc:SAML:2.0:assertion\" ID=\"_a1\" Version=\"2.0\" IssueInstant=\"{not_before}\">\
         <saml:Issuer>https://idp.example.com</saml:Issuer>\
         <saml:Subject><saml:NameID Format=\"urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress\">enc@example.com</saml:NameID>\
         <saml:SubjectConfirmation Method=\"urn:oasis:names:tc:SAML:2.0:cm:bearer\">\
         <saml:SubjectConfirmationData NotOnOrAfter=\"{not_on_or_after}\" Recipient=\"http://sp.example.com/api/auth/saml/acs\" InResponseTo=\"_req1\"/>\
         </saml:SubjectConfirmation></saml:Subject>\
         <saml:Conditions NotBefore=\"{not_before}\" NotOnOrAfter=\"{not_on_or_after}\">\
         <saml:AudienceRestriction><saml:Audience>urn:9router:sp</saml:Audience></saml:AudienceRestriction></saml:Conditions>\
         <saml:AttributeStatement>\
         <saml:Attribute Name=\"email\"><saml:AttributeValue>enc@example.com</saml:AttributeValue></saml:Attribute>\
         <saml:Attribute Name=\"displayName\"><saml:AttributeValue>Encrypted User</saml:AttributeValue></saml:Attribute>\
         </saml:AttributeStatement></saml:Assertion>"
    );
    // Sign, extract assertion, encrypt to the SP key.
    let signed = openproxy_auth::saml_dsig::sign_saml_response_for_test(
        &assertion,
        "ID=\"_r1\" InResponseTo=\"_req1\"",
        &idp_key,
        &idp_cert,
    )
    .unwrap();
    let start = signed.find("<saml:Assertion").unwrap();
    let end = signed.rfind("</samlp:Response>").unwrap();
    let signed_assertion = &signed[start..end];

    for variant in [
        "aes256-cbc+rsa-oaep-sha256",
        "aes256-gcm+rsa-oaep-sha1",
        "aes128-cbc+rsa-1_5",
    ] {
        let encrypted = openproxy_auth::saml_dsig::encrypt_saml_assertion_for_test(
            signed_assertion,
            &sp_pub,
            variant,
        )
        .unwrap();
        let response_xml = format!(
            "<samlp:Response xmlns:samlp=\"urn:oasis:names:tc:SAML:2.0:protocol\" \
             xmlns:saml=\"urn:oasis:names:tc:SAML:2.0:assertion\" ID=\"_r1\" InResponseTo=\"_req1\">\
             <samlp:Status><samlp:StatusCode Value=\"urn:oasis:names:tc:SAML:2.0:status:Success\"/></samlp:Status>\
             {encrypted}</samlp:Response>"
        );
        let encoded = base64::engine::general_purpose::STANDARD.encode(&response_xml);
        let form = format!(
            "SAMLResponse={}",
            encoded
                .replace('+', "%2B")
                .replace('/', "%2F")
                .replace('=', "%3D")
        );
        let (status, headers, _) = call(
            &t.app,
            "POST",
            "/api/auth/saml/acs",
            &[
                ("host", "sp.example.com"),
                ("content-type", "application/x-www-form-urlencoded"),
                ("cookie", "saml_state=_req1"),
            ],
            Some(form),
        )
        .await;
        assert_eq!(status, StatusCode::FOUND, "{variant}");
        let location = headers
            .get(axum::http::header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(location.ends_with("/dashboard"), "{variant}: {location}");
        assert!(
            headers
                .get_all(axum::http::header::SET_COOKIE)
                .iter()
                .any(|c| c.to_str().unwrap_or_default().starts_with("auth_token=")),
            "{variant}: session cookie minted"
        );
    }
}
