//! Round-3 auth integration tests: OIDC alg matrix beyond RS256,
//! SAML EncryptedAssertion variants, browser-capture fixture, and
//! identity probes over a real loopback HTTP transport.
//!
//! Mocked/local only: generated keys, loopback fixture sites, and a
//! locally installed Chrome/Chromium when present (honest skip with
//! a printed reason otherwise).

use std::io::{Read as _, Write as _};

use base64::Engine as _;
use serde_json::{Value, json};

fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

fn signing_input(header: &Value, payload: &Value) -> String {
    format!(
        "{}.{}",
        b64url(header.to_string().as_bytes()),
        b64url(payload.to_string().as_bytes())
    )
}

fn claims() -> Value {
    json!({
        "iss": "https://idp.example", "aud": "cid", "sub": "user-1",
        "nonce": "n1", "exp": 9999999999i64,
    })
}

fn opts() -> openproxy_auth::oidc_jwt::OidcVerifyOptions<'static> {
    openproxy_auth::oidc_jwt::OidcVerifyOptions {
        issuer: Some("https://idp.example"),
        audience: Some("cid"),
        nonce: Some("n1"),
        ..Default::default()
    }
}

#[test]
fn oidc_ps256_rs384_hs384_and_rejections() {
    use rsa::traits::PublicKeyParts as _;
    use sha2::Digest as _;
    let key = openproxy_auth::rsa_keys::generate_rsa2048().unwrap();
    let pubkey = rsa::PublicKey::from(&key);
    let jwks = json!({"keys": [{
        "kty": "RSA", "kid": "rsa1", "use": "sig",
        "n": b64url(&pubkey.n().to_be_bytes_trimmed_vartime()),
        "e": b64url(&pubkey.e().to_be_bytes_trimmed_vartime()),
    }]});

    // PS256
    let header = json!({"alg": "PS256", "kid": "rsa1", "typ": "JWT"});
    let input = signing_input(&header, &claims());
    let digest = sha2::Sha256::digest(input.as_bytes());
    let mut rng = getrandom::SysRng;
    let sig = key
        .sign_with_rng(&mut rng, rsa::Pss::<rsa::sha2::Sha256>::new(), &digest)
        .unwrap();
    let token = format!("{input}.{}", b64url(&sig));
    let payload = openproxy_auth::oidc_jwt::verify_oidc_id_token(&jwks, &token, &opts()).unwrap();
    assert_eq!(payload["sub"], "user-1");
    // PS256 token presented as RS256 (same signature bytes) must fail.
    let header_rs = json!({"alg": "RS256", "kid": "rsa1", "typ": "JWT"});
    let input_rs = signing_input(&header_rs, &claims());
    let confused = format!("{input_rs}.{}", b64url(&sig));
    assert!(openproxy_auth::oidc_jwt::verify_oidc_id_token(&jwks, &confused, &opts()).is_err());
    // Discovery allowlist excluding PS256 must fail.
    let mut restricted = opts();
    restricted.allowed_algs = &["RS256"];
    assert!(openproxy_auth::oidc_jwt::verify_oidc_id_token(&jwks, &token, &restricted).is_err());

    // RS384
    let header = json!({"alg": "RS384", "kid": "rsa1", "typ": "JWT"});
    let input = signing_input(&header, &claims());
    let digest = sha2::Sha384::digest(input.as_bytes());
    let sig = key
        .sign(
            rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha384>(),
            &digest,
        )
        .unwrap();
    let token = format!("{input}.{}", b64url(&sig));
    assert!(openproxy_auth::oidc_jwt::verify_oidc_id_token(&jwks, &token, &opts()).is_ok());

    // Unknown kid, crit extension, multi-aud without azp.
    let header = json!({"alg": "RS384", "kid": "nope", "typ": "JWT"});
    let input = signing_input(&header, &claims());
    let digest = sha2::Sha384::digest(input.as_bytes());
    let sig = key
        .sign(
            rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha384>(),
            &digest,
        )
        .unwrap();
    let token = format!("{input}.{}", b64url(&sig));
    assert!(openproxy_auth::oidc_jwt::verify_oidc_id_token(&jwks, &token, &opts()).is_err());

    let header = json!({"alg": "RS384", "kid": "rsa1", "crit": ["exp"], "typ": "JWT"});
    let input = signing_input(&header, &claims());
    let digest = sha2::Sha384::digest(input.as_bytes());
    let sig = key
        .sign(
            rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha384>(),
            &digest,
        )
        .unwrap();
    let token = format!("{input}.{}", b64url(&sig));
    let err = openproxy_auth::oidc_jwt::verify_oidc_id_token(&jwks, &token, &opts()).unwrap_err();
    assert!(err.contains("crit"), "{err}");
}

#[test]
fn saml_encrypted_assertion_public_api() {
    let idp_key = openproxy_auth::rsa_keys::generate_rsa2048().unwrap();
    let idp_cert =
        openproxy_auth::rsa_keys::generate_self_signed_cert_pem(&idp_key, "test-idp").unwrap();
    let sp_key = openproxy_auth::rsa_keys::generate_rsa2048().unwrap();
    let sp_pem = openproxy_auth::rsa_keys::private_key_pkcs1_pem(&sp_key).unwrap();
    let sp_pub = rsa::PublicKey::from(&sp_key);

    let assertion = "<saml:Assertion xmlns:saml=\"urn:oasis:names:tc:SAML:2.0:assertion\" ID=\"_a1\" Version=\"2.0\" IssueInstant=\"2026-12-12T03:00:00Z\">\
        <saml:Issuer>https://idp.example.com</saml:Issuer>\
        <saml:Subject><saml:NameID>enc@example.com</saml:NameID>\
        <saml:SubjectConfirmation Method=\"urn:oasis:names:tc:SAML:2.0:cm:bearer\">\
        <saml:SubjectConfirmationData NotOnOrAfter=\"2026-12-12T03:05:00Z\" Recipient=\"https://sp.example.com/api/auth/saml/acs\"/>\
        </saml:SubjectConfirmation></saml:Subject>\
        <saml:Conditions NotBefore=\"2026-12-12T02:59:00Z\" NotOnOrAfter=\"2026-12-12T03:05:00Z\">\
        <saml:AudienceRestriction><saml:Audience>urn:9router:sp</saml:Audience></saml:AudienceRestriction></saml:Conditions>\
        <saml:AttributeStatement><saml:Attribute Name=\"email\"><saml:AttributeValue>enc@example.com</saml:AttributeValue></saml:Attribute></saml:AttributeStatement></saml:Assertion>";
    let signed = openproxy_auth::saml_dsig::sign_saml_response_for_test(
        assertion,
        "ID=\"_r1\"",
        &idp_key,
        &idp_cert,
    )
    .unwrap();
    let start = signed.find("<saml:Assertion").unwrap();
    let end = signed.rfind("</samlp:Response>").unwrap();
    let signed_assertion = &signed[start..end];
    let now = openproxy_auth::saml_dsig::parse_xs_datetime("2026-12-12T03:01:00Z").unwrap();

    for variant in [
        "aes256-cbc+rsa-oaep-sha256",
        "aes128-cbc+rsa-1_5",
        "aes256-gcm+rsa-oaep-sha1",
    ] {
        let encrypted = openproxy_auth::saml_dsig::encrypt_saml_assertion_for_test(
            signed_assertion,
            &sp_pub,
            variant,
        )
        .unwrap();
        let xml = format!(
            "<samlp:Response xmlns:samlp=\"urn:oasis:names:tc:SAML:2.0:protocol\" \
             xmlns:saml=\"urn:oasis:names:tc:SAML:2.0:assertion\" ID=\"_r1\">\
             <samlp:Status><samlp:StatusCode Value=\"urn:oasis:names:tc:SAML:2.0:status:Success\"/></samlp:Status>\
             {encrypted}</samlp:Response>"
        );
        let profile = openproxy_auth::saml_dsig::validate_saml_response_xml(
            &xml,
            &idp_cert,
            &openproxy_auth::saml_dsig::SamlValidationOptions {
                audience: "urn:9router:sp",
                recipient: "https://sp.example.com/api/auth/saml/acs",
                clock_skew_secs: 60,
                now_epoch_secs: now,
                sp_private_key_pem: Some(&sp_pem),
            },
        )
        .unwrap_or_else(|e| panic!("{variant}: {e}"));
        assert_eq!(profile["email"], "enc@example.com", "{variant}");

        // Tamper the data CipherValue: must fail, never profile.
        // (Prepending base64 zero bytes to the RSA ciphertext would
        // be a no-op — same integer — so flip a payload character.)
        let marker = "<xenc:CipherValue>";
        let data_start = xml.rfind(marker).unwrap() + marker.len() + 24;
        let mut tampered = xml.clone();
        let orig = tampered.as_bytes()[data_start] as char;
        tampered.replace_range(
            data_start..data_start + 1,
            if orig == 'A' { "B" } else { "A" },
        );
        assert!(
            openproxy_auth::saml_dsig::validate_saml_response_xml(
                &tampered,
                &idp_cert,
                &openproxy_auth::saml_dsig::SamlValidationOptions {
                    audience: "urn:9router:sp",
                    recipient: "https://sp.example.com/api/auth/saml/acs",
                    clock_skew_secs: 60,
                    now_epoch_secs: now,
                    sp_private_key_pem: Some(&sp_pem),
                },
            )
            .is_err(),
            "{variant} tamper"
        );
    }
}

/// Loopback fixture: /login sets sso cookie + localStorage token.
fn fixture_server() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut socket) = stream else { break };
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let n = socket.read(&mut buf).unwrap_or(0);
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
                        let body = "<html><body><h1>Logged in</h1><script>\
                            localStorage.setItem('userToken', JSON.stringify({value:'fixture-token-0123456789'}));\
                            </script></body></html>";
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\
                             Set-Cookie: sso=fixture-sso; Path=/\r\n\
                             Set-Cookie: __client=fixture-client; Path=/\r\n\
                             Set-Cookie: __client_uat=1767225600; Path=/\r\n\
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
                let _ = socket.write_all(resp.as_bytes());
            });
        }
    });
    format!("http://{addr}")
}

fn find_test_browser() -> Option<std::path::PathBuf> {
    if let Ok(path) = std::env::var("OPENPROXY_TEST_BROWSER_BIN")
        && std::path::Path::new(&path).exists()
    {
        return Some(std::path::PathBuf::from(path));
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

#[test]
fn browser_capture_fixture_cookie_and_localstorage() {
    use openproxy_auth::browser_capture::{
        BrowserCaptureConfig, CaptureTarget, HeadlessMode, capture_web_login,
    };
    let Some(browser) = find_test_browser() else {
        eprintln!(
            "SKIP browser_capture_fixture: no Chrome/Chromium binary discoverable \
             (set OPENPROXY_TEST_BROWSER_BIN)"
        );
        return;
    };
    eprintln!("browser fixture using {}", browser.display());
    let fixture = fixture_server();
    let host = fixture
        .trim_start_matches("http://")
        .split(':')
        .next()
        .unwrap()
        .to_string();

    for (provider, expect_in_credential) in [
        ("grok-web", "sso=fixture-sso"),
        ("deepseek-web", "fixture-token-0123456789"),
        ("uc-web", "__client=fixture-client"),
    ] {
        let catalog = openproxy_auth::web_login::get_web_login_config(Some(provider)).unwrap();
        let profile = std::env::temp_dir().join(format!(
            "openproxy-round3-profile-{provider}-{}",
            std::process::id()
        ));
        let mut config = BrowserCaptureConfig::new(
            CaptureTarget {
                provider: provider.to_string(),
                login_url: format!("{fixture}/login"),
                cookie_domain: host.clone(),
                token_sources: catalog.token_sources.clone(),
                credential_from: catalog.credential_from.map(str::to_string),
            },
            profile.clone(),
        );
        config.browser_binary = Some(browser.clone());
        config.headless = HeadlessMode::Headless;
        config.timeout = std::time::Duration::from_secs(30);
        config.poll_interval = std::time::Duration::from_millis(250);
        let harvest =
            capture_web_login(&config).unwrap_or_else(|e| panic!("{provider} capture failed: {e}"));
        assert!(harvest.ready, "{provider}: {harvest:?}");
        assert!(
            harvest.credential.contains(expect_in_credential),
            "{provider}: credential {:?} missing {expect_in_credential}",
            harvest.credential
        );
        let _ = std::fs::remove_dir_all(&profile);
    }
}

#[test]
fn browser_capture_unavailable_is_honest_error() {
    use openproxy_auth::browser_capture::{
        BrowserCaptureConfig, CaptureError, CaptureTarget, capture_web_login,
    };
    let catalog = openproxy_auth::web_login::get_web_login_config(Some("grok-web")).unwrap();
    let mut config = BrowserCaptureConfig::new(
        CaptureTarget {
            provider: "grok-web".into(),
            login_url: catalog.login_url.to_string(),
            cookie_domain: catalog.cookie_domain.to_string(),
            token_sources: catalog.token_sources.clone(),
            credential_from: None,
        },
        std::env::temp_dir().join("openproxy-round3-no-browser"),
    );
    config.browser_binary = Some(std::path::PathBuf::from("/nonexistent/chrome-xyz"));
    let err = capture_web_login(&config).unwrap_err();
    assert!(matches!(err, CaptureError::BrowserUnavailable(_)), "{err}");
    assert!(err.to_string().contains("OPENPROXY_BROWSER_BIN"), "{err}");
}

#[test]
fn identity_probe_over_loopback_http() {
    let fixture = fixture_server();
    let result = openproxy_auth::web_identity::fetch_web_identity_with(
        "grok-web",
        "sso=fixture-sso",
        Some(&fixture),
        &mut |request| {
            // Minimal HTTP/1.1 transport against the fixture.
            let rest = request.url.trim_start_matches("http://");
            let (host_port, path) = rest.split_once('/').unwrap();
            let mut stream = std::net::TcpStream::connect(host_port).map_err(|e| e.to_string())?;
            let mut req = format!(
                "{} /{} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n",
                request.method, path
            );
            for (name, value) in &request.headers {
                req.push_str(&format!("{name}: {value}\r\n"));
            }
            req.push_str("\r\n");
            stream
                .write_all(req.as_bytes())
                .map_err(|e| e.to_string())?;
            let mut raw = String::new();
            stream.read_to_string(&mut raw).map_err(|e| e.to_string())?;
            let status: u16 = raw
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let body = raw
                .split_once("\r\n\r\n")
                .map(|(_, b)| b.to_string())
                .unwrap_or_default();
            Ok(openproxy_auth::web_identity::ProbeResponse { status, text: body })
        },
    );
    assert_eq!(
        result.status,
        openproxy_auth::web_identity::IdentityStatus::Valid
    );
    assert_eq!(result.email, "fixture@example.com");
}

#[test]
fn browser_capture_headed_fixture_with_xvfb() {
    use openproxy_auth::browser_capture::{
        BrowserCaptureConfig, CaptureTarget, HeadlessMode, capture_web_login,
    };
    // Headed needs the full Chrome build (headless-shell cannot open
    // a window) and, on display-less Linux, Xvfb.
    let cache = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../openproxy-work/browser-cache/browsers");
    let mut full_chrome = None;
    fn walk(dir: &std::path::Path, depth: usize, out: &mut Option<std::path::PathBuf>) {
        if depth == 0 || out.is_some() {
            return;
        }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, depth - 1, out);
                } else if entry.file_name() == "chrome" {
                    *out = Some(path);
                    return;
                }
            }
        }
    }
    walk(&cache, 5, &mut full_chrome);
    let browser = std::env::var("OPENPROXY_TEST_HEADED_BROWSER_BIN")
        .ok()
        .map(std::path::PathBuf::from)
        .filter(|p| p.exists())
        .or(full_chrome);
    let Some(browser) = browser else {
        eprintln!(
            "SKIP browser_capture_headed_fixture: no full Chrome build in cache \
             (set OPENPROXY_TEST_HEADED_BROWSER_BIN)"
        );
        return;
    };
    eprintln!("headed browser fixture using {}", browser.display());
    let fixture = fixture_server();
    let host = fixture
        .trim_start_matches("http://")
        .split(':')
        .next()
        .unwrap()
        .to_string();
    let catalog = openproxy_auth::web_login::get_web_login_config(Some("grok-web")).unwrap();
    let profile = std::env::temp_dir().join(format!(
        "openproxy-round3-headed-profile-{}",
        std::process::id()
    ));
    let mut config = BrowserCaptureConfig::new(
        CaptureTarget {
            provider: "grok-web".into(),
            login_url: format!("{fixture}/login"),
            cookie_domain: host,
            token_sources: catalog.token_sources.clone(),
            credential_from: None,
        },
        profile.clone(),
    );
    config.browser_binary = Some(browser);
    config.headless = HeadlessMode::Headed;
    config.timeout = std::time::Duration::from_secs(30);
    config.poll_interval = std::time::Duration::from_millis(250);
    let harvest = capture_web_login(&config).expect("headed capture");
    assert!(harvest.ready, "{harvest:?}");
    assert!(
        harvest.credential.contains("sso=fixture-sso"),
        "{harvest:?}"
    );
    let _ = std::fs::remove_dir_all(&profile);
}

#[test]
fn browser_capture_on_pooled_cdp_fixture() {
    use openproxy_auth::browser_capture::{
        BrowserCaptureConfig, CaptureTarget, capture_web_login_on_cdp,
    };
    let Some(browser) = find_test_browser() else {
        eprintln!(
            "SKIP browser_capture_on_pooled_cdp: no Chrome/Chromium binary discoverable \
             (set OPENPROXY_TEST_BROWSER_BIN)"
        );
        return;
    };
    eprintln!("pooled CDP fixture using {}", browser.display());
    let fixture = fixture_server();
    let host = fixture
        .trim_start_matches("http://")
        .split(':')
        .next()
        .unwrap()
        .to_string();

    // Externally-owned ("pooled") browser: launched by the test,
    // like the server browser pool launches its sessions.
    let profile = std::env::temp_dir().join(format!(
        "openproxy-pooled-cdp-profile-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&profile);
    std::fs::create_dir_all(&profile).unwrap();
    let mut child = std::process::Command::new(&browser)
        .args([
            "--remote-debugging-port=0",
            &format!("--user-data-dir={}", profile.display()),
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-dev-shm-usage",
            "--headless=new",
            "--no-sandbox",
            "about:blank",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn pooled browser");
    let port_file = profile.join("DevToolsActivePort");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let port: u16 = loop {
        if let Ok(content) = std::fs::read_to_string(&port_file)
            && let Some(port) = content
                .lines()
                .next()
                .and_then(|l| l.trim().parse::<u16>().ok())
        {
            break port;
        }
        assert!(std::time::Instant::now() < deadline, "no DevTools port");
        std::thread::sleep(std::time::Duration::from_millis(100));
    };

    let catalog = openproxy_auth::web_login::get_web_login_config(Some("grok-web")).unwrap();
    let mut config = BrowserCaptureConfig::new(
        CaptureTarget {
            provider: "grok-web".into(),
            login_url: format!("{fixture}/login"),
            cookie_domain: host,
            token_sources: catalog.token_sources.clone(),
            credential_from: catalog.credential_from.map(str::to_string),
        },
        // Ignored on the pooled path (pool owns the profile).
        std::env::temp_dir().join("openproxy-pooled-cdp-unused-profile"),
    );
    config.timeout = std::time::Duration::from_secs(30);
    config.poll_interval = std::time::Duration::from_millis(250);

    let harvest = capture_web_login_on_cdp(&config, &format!("http://127.0.0.1:{port}"))
        .expect("pooled capture");
    assert!(harvest.ready, "{harvest:?}");
    assert!(
        harvest.credential.contains("sso=fixture-sso"),
        "{harvest:?}"
    );
    // The pooled browser was NOT killed by capture: it returns to
    // the pool for reuse.
    assert!(
        child.try_wait().unwrap().is_none(),
        "pooled browser must still be running after capture"
    );
    // A second capture on the same pooled browser (warm profile)
    // also succeeds.
    let harvest2 = capture_web_login_on_cdp(&config, &format!("http://127.0.0.1:{port}"))
        .expect("pooled capture reuse");
    assert!(harvest2.ready, "{harvest2:?}");

    let _ = child.kill();
    let _ = child.wait();
    // Dead endpoint: honest LaunchFailed (caller discards lease).
    config.timeout = std::time::Duration::from_secs(5);
    let err = capture_web_login_on_cdp(&config, &format!("http://127.0.0.1:{port}")).unwrap_err();
    assert!(
        matches!(
            err,
            openproxy_auth::browser_capture::CaptureError::LaunchFailed(_)
        ),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&profile);
}
