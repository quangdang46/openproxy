//! Integration tests: OIDC JWKS callback, SAML DSig ACS +
//! metadata/start signing, loopback OAuth proxies (codex/xai/zed),
//! Zed RSA authorize/exchange, web-login supplied-material capture.
//!
//! Everything runs against loopback mocks and generated test keys —
//! no real provider, IdP, or credential is contacted. Tests share
//! process-global proxy/session state and env seams, so they take a
//! serial lock.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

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
        "openproxy-round2-{tag}-{}-{}",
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

fn set_cookies(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect()
}

/// Loopback mock HTTP server: path → JSON body. Captures request
/// bodies. Returns base URL.
async fn mock_server(routes: HashMap<String, String>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured2 = captured.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let routes = routes.clone();
            let captured = captured2.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            let text = String::from_utf8_lossy(&buf).into_owned();
                            if let Some(idx) = text.find("\r\n\r\n") {
                                let head = &text[..idx];
                                let len: usize = head
                                    .lines()
                                    .find_map(|l| {
                                        l.to_lowercase()
                                            .strip_prefix("content-length:")
                                            .and_then(|v| v.trim().parse().ok())
                                    })
                                    .unwrap_or(0);
                                if text.len() >= idx + 4 + len {
                                    break;
                                }
                            }
                            if buf.len() > 65_536 {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let text = String::from_utf8_lossy(&buf).into_owned();
                let path = text
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .split('?')
                    .next()
                    .unwrap_or("/")
                    .to_string();
                if let Some((_, body)) = text.split_once("\r\n\r\n") {
                    captured.lock().unwrap().push(body.to_string());
                }
                let body = routes
                    .get(&path)
                    .cloned()
                    .unwrap_or_else(|| "{\"error\":\"not found\"}".to_string());
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{addr}"), captured)
}

async fn raw_http_get(url: &str) -> (u16, String, String) {
    // url is http://127.0.0.1:port/path?query
    let rest = url.strip_prefix("http://").unwrap();
    let (hostport, path) = rest.split_once('/').unwrap();
    let path = format!("/{path}");
    let mut socket = tokio::net::TcpStream::connect(hostport).await.unwrap();
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    socket
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: {hostport}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut buf = String::new();
    socket.read_to_string(&mut buf).await.unwrap();
    let status: u16 = buf
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let (head, body) = buf.split_once("\r\n\r\n").unwrap_or((&buf, ""));
    (status, head.to_string(), body.to_string())
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn sign_jwt(key: &rsa::PrivateKey, claims: Value, kid: &str) -> String {
    use sha2::Digest as _;
    let header = b64url(
        json!({"alg": "RS256", "kid": kid, "typ": "JWT"})
            .to_string()
            .as_bytes(),
    );
    let payload = b64url(claims.to_string().as_bytes());
    let input = format!("{header}.{payload}");
    let digest = sha2::Sha256::digest(input.as_bytes());
    let sig = key
        .sign(
            rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha256>(),
            &digest,
        )
        .unwrap();
    format!("{input}.{}", b64url(&sig))
}

#[tokio::test]
async fn oidc_callback_verifies_jwks_and_mints_session() {
    let _guard = serial().lock().await;
    let key = openproxy_auth::rsa_keys::generate_rsa2048().unwrap();
    let pubkey = rsa::PublicKey::from(&key);
    use rsa::traits::PublicKeyParts as _;
    let jwks = json!({"keys": [{
        "kty": "RSA", "kid": "test-key-1", "use": "sig", "alg": "RS256",
        "n": b64url(&pubkey.n().to_be_bytes_trimmed_vartime()),
        "e": b64url(&pubkey.e().to_be_bytes_trimmed_vartime()),
    }]});
    // Discovery/token/JWKS need the mock base URL first; bind via a
    // two-step: start with placeholder, then rebuild routes is not
    // possible, so reserve a port and serve manually.
    let port = free_port();
    let issuer = format!("http://127.0.0.1:{port}");
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let id_token = sign_jwt(
        &key,
        json!({
            "iss": issuer, "aud": "test-client", "sub": "user-42",
            "email": "oidc@example.com", "name": "OIDC User",
            "nonce": "nonce-1", "exp": exp,
        }),
        "test-key-1",
    );
    let mut routes = HashMap::new();
    routes.insert(
        "/.well-known/openid-configuration".to_string(),
        json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "jwks_uri": format!("{issuer}/jwks"),
        })
        .to_string(),
    );
    routes.insert(
        "/token".to_string(),
        json!({"access_token": "at", "token_type": "Bearer", "id_token": id_token}).to_string(),
    );
    routes.insert("/jwks".to_string(), jwks.to_string());
    // Serve on the reserved port.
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

    let t = test_app("oidc");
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
    assert!(location.ends_with("/dashboard"), "{location}");
    let cookies = set_cookies(&headers);
    let auth_cookie = cookies
        .iter()
        .find(|c| c.starts_with("auth_token="))
        .expect("session cookie minted")
        .clone();
    let token = auth_cookie
        .strip_prefix("auth_token=")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let session = openproxy_core::lib_auth::get_dashboard_auth_session(Value::String(token))
        .await
        .unwrap();
    assert_eq!(session["oidc"], true);
    assert_eq!(session["oidcEmail"], "oidc@example.com");
    assert_eq!(session["oidcSub"], "user-42");

    // Wrong nonce cookie → verification fails, no session.
    let (status, headers, _) = call(
        &t.app,
        "GET",
        "/api/auth/oidc/callback?code=authcode&state=state-1",
        &[
            ("host", "localhost:20128"),
            (
                "cookie",
                "oidc_state=state-1; oidc_nonce=WRONG; oidc_code_verifier=verifier-1",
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
    assert!(location.contains("/login?error="), "{location}");
    assert!(!location.contains("not_wired"), "{location}");
    assert!(
        !set_cookies(&headers)
            .iter()
            .any(|c| c.starts_with("auth_token=") && !c.starts_with("auth_token=;")),
        "no session on verification failure"
    );
}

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
async fn saml_acs_validates_dsig_metadata_and_start_signing() {
    let _guard = serial().lock().await;
    let idp_key = openproxy_auth::rsa_keys::generate_rsa2048().unwrap();
    let idp_cert =
        openproxy_auth::rsa_keys::generate_self_signed_cert_pem(&idp_key, "test-idp").unwrap();
    let t = test_app("saml");
    t.store
        .update_settings(&json!({
            "baseUrl": "http://sp.example.com",
            "samlEntryPoint": "https://idp.example.com/sso",
            "samlIssuer": "urn:9router:sp",
            "samlCert": idp_cert,
        }))
        .unwrap();

    // Metadata: real SP cert, never the dummy; openssl parses it.
    let (status, _, xml) = call(
        &t.app,
        "GET",
        "/api/auth/saml/metadata",
        &[("host", "sp.example.com")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{xml}");
    assert!(!xml.contains("DUMMY"), "{xml}");
    assert!(xml.contains("AuthnRequestsSigned=\"true\""), "{xml}");
    let cert_body = xml
        .split("<ds:X509Certificate>")
        .nth(1)
        .and_then(|rest| rest.split("</ds:X509Certificate>").next())
        .unwrap()
        .to_string();
    assert!(cert_body.len() > 200, "real cert body");
    let sp_cert_pem =
        format!("-----BEGIN CERTIFICATE-----\n{cert_body}\n-----END CERTIFICATE-----\n");
    // SP key persisted 0600 under the data dir.
    let key_path = t.dir.join("saml-sp-key.pem");
    assert!(key_path.exists(), "SP key persisted");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&key_path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    if let Ok(out) = std::process::Command::new("openssl")
        .args(["x509", "-noout", "-subject", "-checkend", "0"])
        .arg("-in")
        .arg(t.dir.join("saml-sp-cert.pem"))
        .output()
    {
        assert!(
            out.status.success(),
            "openssl parses SP cert: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Start: signed redirect; verify signature against metadata cert.
    let (status, headers, _) = call(
        &t.app,
        "GET",
        "/api/auth/saml/start",
        &[("host", "sp.example.com")],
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
    assert!(
        location.starts_with("https://idp.example.com/sso?SAMLRequest="),
        "{location}"
    );
    let query = location.split('?').nth(1).unwrap();
    let (signed_query, sig_part) = query.rsplit_once("&Signature=").unwrap();
    let sig_b64 = sig_part
        .replace("%2B", "+")
        .replace("%2F", "/")
        .replace("%3D", "=");
    let signature = base64::engine::general_purpose::STANDARD
        .decode(&sig_b64)
        .unwrap();
    let sp_key = openproxy_auth::rsa_keys::rsa_pubkey_from_cert_or_key(&sp_cert_pem).unwrap();
    openproxy_auth::rsa_keys::verify_sha256(&sp_key, signed_query.as_bytes(), &signature)
        .expect("AuthnRequest redirect signature verifies");

    // ACS: signed assertion mints a session. Wide ±1h validity
    // window: expiry enforcement is covered deterministically in
    // the auth unit tests, and a tight window here only flakes
    // when parallel test load starves this thread.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let assertion = format!(
        "<saml:Assertion xmlns:saml=\"urn:oasis:names:tc:SAML:2.0:assertion\" ID=\"_a1\" Version=\"2.0\" IssueInstant=\"{}\">\
         <saml:Issuer>https://idp.example.com</saml:Issuer>\
         <saml:Subject><saml:NameID>saml@example.com</saml:NameID>\
         <saml:SubjectConfirmation Method=\"urn:oasis:names:tc:SAML:2.0:cm:bearer\">\
         <saml:SubjectConfirmationData NotOnOrAfter=\"{}\" Recipient=\"http://sp.example.com/api/auth/saml/acs\" InResponseTo=\"_req1\"/>\
         </saml:SubjectConfirmation></saml:Subject>\
         <saml:Conditions NotBefore=\"{}\" NotOnOrAfter=\"{}\">\
         <saml:AudienceRestriction><saml:Audience>urn:9router:sp</saml:Audience></saml:AudienceRestriction></saml:Conditions>\
         <saml:AttributeStatement>\
         <saml:Attribute Name=\"email\"><saml:AttributeValue>saml@example.com</saml:AttributeValue></saml:Attribute>\
         <saml:Attribute Name=\"displayName\"><saml:AttributeValue>SAML User</saml:AttributeValue></saml:Attribute>\
         </saml:AttributeStatement></saml:Assertion>",
        format_epoch_utc(now),
        format_epoch_utc(now + 3600),
        format_epoch_utc(now - 3600),
        format_epoch_utc(now + 3600),
    );
    let response_xml = openproxy_auth::saml_dsig::sign_saml_response_for_test(
        &assertion,
        "ID=\"_r1\" Version=\"2.0\" InResponseTo=\"_req1\"",
        &idp_key,
        &idp_cert,
    )
    .unwrap();
    let form = format!(
        "SAMLResponse={}",
        base64::engine::general_purpose::STANDARD
            .encode(response_xml.as_bytes())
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
        Some(form.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::FOUND);
    let location = headers
        .get(axum::http::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(location.ends_with("/dashboard"), "{location}");
    let auth_cookie = set_cookies(&headers)
        .into_iter()
        .find(|c| c.starts_with("auth_token="))
        .expect("session minted");
    let token = auth_cookie
        .strip_prefix("auth_token=")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let session = openproxy_core::lib_auth::get_dashboard_auth_session(Value::String(token))
        .await
        .unwrap();
    assert_eq!(session["saml"], true);
    assert_eq!(session["samlEmail"], "saml@example.com");
    assert_eq!(session["samlName"], "SAML User");

    // Tampered assertion → digest failure, no session.
    let tampered = response_xml.replace("saml@example.com", "attacker@example.com");
    let form = format!(
        "SAMLResponse={}",
        base64::engine::general_purpose::STANDARD
            .encode(tampered.as_bytes())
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
    assert_eq!(status, StatusCode::FOUND);
    let location = headers
        .get(axum::http::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(location.contains("/login?error="), "{location}");
    assert!(!location.contains("not_wired"), "{location}");
    assert!(!set_cookies(&headers)
        .iter()
        .any(|c| c.starts_with("auth_token=") && !c.starts_with("auth_token=;")));
}

#[tokio::test]
async fn codex_and_xai_loopback_proxies_exchange_and_poll() {
    let _guard = serial().lock().await;
    let t = test_app("proxy");

    // --- codex Mode A ---
    let codex_port = free_port();
    let mut routes = HashMap::new();
    routes.insert(
        "/token".to_string(),
        json!({
            "access_token": "codex-at", "refresh_token": "codex-rt",
            "expires_in": 3600,
            "id_token": sign_jwt(
                &openproxy_auth::rsa_keys::generate_rsa2048().unwrap(),
                json!({"email": "codex@example.com"}),
                "x",
            ),
        })
        .to_string(),
    );
    let (mock, captured) = mock_server(routes).await;
    std::env::set_var("CODEX_PROXY_PORT", codex_port.to_string());
    std::env::set_var("CODEX_TOKEN_URL", format!("{mock}/token"));
    let (status, _, body) = call(
        &t.app,
        "GET",
        "/api/oauth/codex/start-proxy?app_port=20128&state=st-codex&code_verifier=verifier&redirect_uri=http://localhost:1455/auth/callback",
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["success"], true);
    assert_eq!(body["serverSide"], true);

    let (status, _, page) = raw_http_get(&format!(
        "http://127.0.0.1:{codex_port}/auth/callback?code=abc&state=st-codex"
    ))
    .await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("Authentication Successful"), "{page}");
    assert!(
        captured
            .lock()
            .unwrap()
            .iter()
            .any(|b| b.contains("code=abc")),
        "token exchange received the code"
    );
    let (status, _, body) = call(
        &t.app,
        "GET",
        "/api/oauth/codex/poll-status?state=st-codex",
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["status"], "done", "{body}");
    assert_eq!(body["email"], "codex@example.com");
    let conns = t
        .store
        .get_provider_connections(Some("codex"), None)
        .unwrap();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0]["accessToken"], "codex-at");

    // --- port conflict is an honest port_busy, not fake success ---
    let blocker = std::net::TcpListener::bind(("127.0.0.1", codex_port)).unwrap();
    let (status, _, body) = call(
        &t.app,
        "GET",
        "/api/oauth/codex/start-proxy?app_port=20128",
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["success"], false);
    assert_eq!(body["reason"], "port_busy");
    drop(blocker);

    // --- Mode B redirect (no session) + stop ---
    let (status, _, body) = call(
        &t.app,
        "GET",
        "/api/oauth/codex/start-proxy?app_port=20128",
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, head, _) = raw_http_get(&format!(
        "http://127.0.0.1:{codex_port}/auth/callback?code=xyz&state=unknown"
    ))
    .await;
    assert_eq!(status, 302);
    assert!(
        head.to_lowercase()
            .contains("location: http://localhost:20128/callback?code=xyz&state=unknown"),
        "{head}"
    );
    let (status, _, body) = call(
        &t.app,
        "POST",
        "/api/oauth/codex/stop-proxy",
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["success"],
        true
    );
    std::env::remove_var("CODEX_PROXY_PORT");
    std::env::remove_var("CODEX_TOKEN_URL");

    // --- xai Mode A ---
    let xai_port = free_port();
    let mut routes = HashMap::new();
    routes.insert(
        "/token".to_string(),
        json!({"access_token": "xai-at", "refresh_token": "xai-rt", "expires_in": 3600})
            .to_string(),
    );
    let (mock, _) = mock_server(routes).await;
    std::env::set_var("XAI_PROXY_PORT", xai_port.to_string());
    std::env::set_var("XAI_TOKEN_URL", format!("{mock}/token"));
    let (status, _, body) = call(
        &t.app,
        "GET",
        "/api/oauth/xai/start-proxy?app_port=20128&state=st-xai&code_verifier=verifier&redirect_uri=http://127.0.0.1:56121/callback",
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["serverSide"],
        true
    );
    let (status, _, page) = raw_http_get(&format!(
        "http://127.0.0.1:{xai_port}/callback?code=abc&state=st-xai"
    ))
    .await;
    assert_eq!(status, 200, "{page}");
    let (_, _, body) = call(
        &t.app,
        "GET",
        "/api/oauth/xai/poll-status?state=st-xai",
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["status"],
        "done"
    );
    let conns = t.store.get_provider_connections(Some("xai"), None).unwrap();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0]["accessToken"], "xai-at");
    let (status, _, _) = call(
        &t.app,
        "POST",
        "/api/oauth/xai/stop-proxy",
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    std::env::remove_var("XAI_PROXY_PORT");
    std::env::remove_var("XAI_TOKEN_URL");
}

#[tokio::test]
async fn zed_authorize_proxy_callback_decrypts_and_persists() {
    let _guard = serial().lock().await;
    let t = test_app("zed");
    let mut routes = HashMap::new();
    routes.insert(
        "/me".to_string(),
        json!({"email": "zed@example.com", "name": "Zed User"}).to_string(),
    );
    let (mock, _) = mock_server(routes).await;
    std::env::set_var("ZED_USER_URL", format!("{mock}/me"));

    let (status, _, body) = call(
        &t.app,
        "GET",
        "/api/oauth/zed/start-proxy?native_app_port=0",
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["success"], true);
    let callback_url = body["callbackUrl"].as_str().unwrap().to_string();
    let port = body["port"].as_u64().unwrap();

    let (status, _, body) = call(
        &t.app,
        "GET",
        &format!(
            "/api/oauth/zed/authorize?redirect_uri={}",
            callback_url.replace(':', "%3A").replace('/', "%2F")
        ),
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let auth: Value = serde_json::from_str(&body).unwrap();
    let auth_url = auth["authUrl"].as_str().unwrap().to_string();
    assert!(
        auth_url.starts_with(&format!(
            "https://zed.dev/native_app_signin?native_app_port={port}&native_app_public_key="
        )),
        "{auth_url}"
    );
    assert!(auth["codeVerifier"]
        .as_str()
        .unwrap()
        .starts_with("zed-rsa-pkcs1:"));
    assert!(auth["systemId"].as_str().is_some_and(|s| !s.is_empty()));

    let (status, _, body) = call(
        &t.app,
        "POST",
        "/api/oauth/zed/register-session",
        &[
            ("host", "localhost:20128"),
            ("content-type", "application/json"),
        ],
        Some(
            json!({
                "state": auth["state"],
                "codeVerifier": auth["codeVerifier"],
                "systemId": auth["systemId"],
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["success"],
        true
    );

    // Encrypt a token to the authorize public key, like Zed does.
    let public_b64 = auth_url
        .split("native_app_public_key=")
        .nth(1)
        .and_then(|rest| rest.split('&').next())
        .unwrap()
        .replace("%3D", "=");
    let public_der = base64::engine::general_purpose::URL_SAFE
        .decode(&public_b64)
        .unwrap();
    use rsa::pkcs1::DecodeRsaPublicKey as _;
    let pubkey = rsa::PublicKey::from_pkcs1_der(&public_der).unwrap();
    let mut rng = getrandom::SysRng;
    let ciphertext = pubkey
        .encrypt(
            &mut rng,
            rsa::Oaep::<rsa::sha2::Sha256>::new(),
            b"zed-access-token",
        )
        .unwrap();
    let (status, _, page) = raw_http_get(&format!(
        "http://127.0.0.1:{port}/?user_id=user-7&access_token={}",
        b64url(&ciphertext)
    ))
    .await;
    assert_eq!(status, 200, "{page}");
    assert!(page.contains("Authentication Successful"), "{page}");

    let (_, _, body) = call(
        &t.app,
        "GET",
        &format!(
            "/api/oauth/zed/poll-status?state={}",
            auth["state"].as_str().unwrap()
        ),
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["status"], "done", "{body}");
    assert_eq!(body["email"], "zed@example.com");
    let conns = t.store.get_provider_connections(Some("zed"), None).unwrap();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0]["accessToken"], "zed-access-token");

    let (status, _, _) = call(
        &t.app,
        "POST",
        "/api/oauth/zed/stop-proxy",
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    std::env::remove_var("ZED_USER_URL");
}

#[tokio::test]
async fn web_login_supplied_capture_and_honest_501() {
    let _guard = serial().lock().await;
    // Determinism (A3): a discoverable Chrome would start real CDP
    // capture (202 running) instead of the honest 501 asserted below.
    std::env::set_var("OPENPROXY_WEB_LOGIN_BROWSER", "off");
    let t = test_app("web-login");

    // No material → precise 501 (headed capture unavailable here).
    let (status, _, body) = call(
        &t.app,
        "POST",
        "/api/providers/web-login",
        &[
            ("host", "localhost:20128"),
            ("content-type", "application/json"),
        ],
        Some(json!({"provider": "muse-web"}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["code"], "web_login_browser_unavailable");

    // Supplied cookie header → 202 success, GET persists once.
    let (status, _, body) = call(
        &t.app,
        "POST",
        "/api/providers/web-login",
        &[
            ("host", "localhost:20128"),
            ("content-type", "application/json"),
        ],
        Some(
            json!({
                "provider": "grok-web",
                "profile": "round2",
                "cookieHeader": "sso=round2-sso; cf_clearance=cf",
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let (status, _, body) = call(
        &t.app,
        "GET",
        "/api/providers/web-login?provider=grok-web",
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["status"], "success");
    assert!(body["connectionId"].as_str().is_some_and(|s| !s.is_empty()));
    let conns = t
        .store
        .get_provider_connections(Some("grok-web"), None)
        .unwrap();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0]["providerSpecificData"]["authMethod"], "web-login");
    // Profile dir created under the data dir.
    assert!(t.dir.join("browser-profiles/round2").is_dir());

    // DeepSeek localStorage material.
    let (status, _, body) = call(
        &t.app,
        "POST",
        "/api/providers/web-login",
        &[
            ("host", "localhost:20128"),
            ("content-type", "application/json"),
        ],
        Some(
            json!({
                "provider": "deepseek-web",
                "localStorage": {"userToken": "{\"value\":\"0123456789abcdefghij\"}"},
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let (_, _, body) = call(
        &t.app,
        "GET",
        "/api/providers/web-login?provider=deepseek-web",
        &[("host", "localhost:20128")],
        None,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["status"],
        "success"
    );
    let conns = t
        .store
        .get_provider_connections(Some("deepseek-web"), None)
        .unwrap();
    assert_eq!(conns.len(), 1);
    assert_eq!(conns[0]["apiKey"], "0123456789abcdefghij");
    std::env::remove_var("OPENPROXY_WEB_LOGIN_BROWSER");
}
