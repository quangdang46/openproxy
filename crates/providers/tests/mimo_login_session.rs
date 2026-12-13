//! Mocked/unit tests for the Xiaomi MiMo cookie-session login core.
//! Oracle: js/9router/src/lib/mimoLoginSession.js,
//! src/app/api/oauth/xiaomi-mimo/login/{start,status}/route.js,
//! tests/unit/xiaomi-mimo-login-session-security.test.js.

use openproxy_providers::mimo_login_status::*;
use serde_json::json;

const NOW: i64 = 1_700_000_000_000;

fn session(state: &str) -> MimoLoginSession {
    MimoLoginSession::new(
        state.into(),
        "sgp",
        resolve_region_base(Some("sgp")).into(),
        ACCOUNT_BASE.into(),
        NOW,
    )
}

#[test]
fn start_region_validation_defaults_cn() {
    // login/start/route.js:73-79
    for r in ["cn", "sgp", "ams", "ru", "in"] {
        assert_eq!(start_region(Some(r)), r);
        assert_eq!(start_region(Some(&r.to_uppercase())), r);
    }
    assert_eq!(start_region(None), "cn");
    assert_eq!(start_region(Some("")), "cn");
    assert_eq!(start_region(Some("xx")), "cn");
    assert_eq!(start_region(Some("https://evil.example")), "cn");
}

#[test]
fn resolve_region_base_falls_back_sgp() {
    // mimoLoginSession.js:30-45
    assert_eq!(
        resolve_region_base(Some("cn")),
        "https://mimo-server-cn.xiaomimimo.com"
    );
    assert_eq!(
        resolve_region_base(Some("AMS")),
        "https://mimo-server-ams.xiaomimimo.com"
    );
    assert_eq!(
        resolve_region_base(Some("nope")),
        "https://mimo-server-sgp.xiaomimimo.com"
    );
    assert_eq!(
        resolve_region_base(None),
        "https://mimo-server-sgp.xiaomimimo.com"
    );
    assert!(is_mimo_server_host("mimo-server-ru.xiaomimimo.com"));
    assert!(!is_mimo_server_host(
        "mimo-server-ru.xiaomimimo.com.evil.example"
    ));
    assert!(!is_mimo_server_host("account.xiaomi.com"));
}

#[test]
fn jar_absorb_expire_and_cookie_header() {
    let mut jar = Vec::new();
    absorb_set_cookies(
        &mut jar,
        &[
            "deviceId=d1; Domain=.xiaomi.com; Path=/".into(),
            "passToken=pt-1; Domain=account.xiaomi.com; Path=/; HttpOnly".into(),
            "scoped=s1; Path=/pass".into(),
        ],
        "https://account.xiaomi.com/pass/serviceLogin",
        NOW,
    );
    assert_eq!(jar.len(), 3);
    let header = cookie_header_for(&jar, "https://account.xiaomi.com/pass/x");
    assert!(header.contains("deviceId=d1"), "{header}");
    assert!(header.contains("passToken=pt-1"), "{header}");
    assert!(header.contains("scoped=s1"), "{header}");
    // Path scoping: /fe does not get the /pass cookie.
    let header = cookie_header_for(&jar, "https://account.xiaomi.com/fe/service/login");
    assert!(!header.contains("scoped="), "{header}");
    // Domain scoping: other hosts get nothing.
    assert_eq!(cookie_header_for(&jar, "https://evil.example/pass/x"), "");

    // Expired / EXPIRED / empty values delete the entry (:219).
    absorb_set_cookies(
        &mut jar,
        &["passToken=EXPIRED; Domain=account.xiaomi.com; Path=/".into()],
        "https://account.xiaomi.com/",
        NOW,
    );
    assert!(read_session_identity(&jar, ACCOUNT_HOST).is_none());
    absorb_set_cookies(
        &mut jar,
        &["deviceId=; Domain=.xiaomi.com; Path=/; Max-Age=0".into()],
        "https://account.xiaomi.com/",
        NOW,
    );
    assert!(!jar.iter().any(|c| c.name == "deviceId"));
    // Past Expires date deletes too.
    absorb_set_cookies(
        &mut jar,
        &["scoped=s2; Path=/pass; Expires=Thu, 01 Jan 1970 00:00:00 GMT".into()],
        "https://account.xiaomi.com/pass/serviceLogin",
        NOW,
    );
    assert!(!jar.iter().any(|c| c.name == "scoped"));
}

#[test]
fn identity_extraction_and_persistence_shape() {
    let mut sess = session("st1");
    absorb_set_cookies(
        &mut sess.jar,
        &[
            // Wrong-domain passToken must not win.
            "passToken=evil; Domain=evil.example; Path=/".into(),
            "passToken=pt-abc; Domain=.xiaomi.com; Path=/".into(),
            "userId=u1; Domain=account.xiaomi.com; Path=/".into(),
            "cUserId=c1; Domain=account.xiaomi.com; Path=/".into(),
        ],
        "https://account.xiaomi.com/pass/serviceLogin",
        NOW,
    );
    let id = sess.identity().expect("identity");
    assert_eq!(id.pass_token, "pt-abc");
    assert_eq!(
        id.status_payload("sgp"),
        json!({"status":"done","region":"sgp","passToken":"pt-abc","userId":"u1","cUserId":"c1"})
    );
    // Modal -> api-key session-only persistence shape
    // (XiaomiMimoAuthModal.js:163-174, api-key/route.js:16).
    assert_eq!(
        id.api_key_payload("sgp"),
        json!({"apiKey":"","uid":"u1","mimoPassToken":"pt-abc","mimoUserId":"u1","mimoCUserId":"c1","region":"sgp"})
    );
}

#[test]
fn store_lifecycle_expiry_and_merge() {
    let store = MimoLoginStore::new();
    store.insert(session("a"), NOW);
    assert_eq!(store.len(), 1);
    assert!(store.get_clone("a", NOW + SESSION_TTL_MS).is_some());
    // Past TTL -> expired and pruned (mimoLoginSession.js:111).
    assert!(store.get_clone("a", NOW + SESSION_TTL_MS + 1).is_none());
    assert!(store.is_empty());

    // Concurrent clones merge jar union instead of clobbering.
    store.insert(session("b"), NOW);
    let mut c1 = store.get_clone("b", NOW).unwrap();
    let mut c2 = store.get_clone("b", NOW).unwrap();
    absorb_set_cookies(
        &mut c1.jar,
        &["passToken=pt; Domain=account.xiaomi.com; Path=/".into()],
        "https://account.xiaomi.com/",
        NOW,
    );
    absorb_set_cookies(
        &mut c2.jar,
        &["userId=u9; Domain=account.xiaomi.com; Path=/".into()],
        "https://account.xiaomi.com/",
        NOW,
    );
    c2.status = SessionStatus::Done;
    store.merge_back(c1, NOW);
    store.merge_back(c2, NOW);
    let merged = store.get_clone("b", NOW).unwrap();
    assert_eq!(merged.status, SessionStatus::Done);
    assert_eq!(merged.identity().unwrap().user_id.as_deref(), Some("u9"));
    // One-shot consumption.
    assert!(store.remove("b").is_some());
    assert!(store.get_clone("b", NOW).is_none());
    // Merge-back after consumption does not resurrect.
    store.merge_back(session("b"), NOW);
    assert!(store.is_empty());
}

#[test]
fn rewrite_round_trip_and_encoded_variants() {
    let origin = "http://localhost:20131";
    let upstream = "https://mimo-server-sgp.xiaomimimo.com";
    let text = format!("cb={upstream}/api/sts?x=1 acct=https://account.xiaomi.com/fe");
    let proxied = rewrite_mimo_bases(
        &text,
        RewriteDirection::ToProxy,
        origin,
        None,
        ACCOUNT_BASE,
        &[],
    );
    assert!(
        proxied.contains(&format!("{origin}/__mimo_login/mimo/api/sts")),
        "{proxied}"
    );
    assert!(proxied.contains(&format!("acct={origin}/fe")), "{proxied}");
    let back = de_rewrite_url(&proxied, origin, Some(upstream), ACCOUNT_BASE, &[]);
    assert_eq!(back, text);

    // Percent-encoded callback variant is rewritten too.
    let encoded = "callback=https%3A%2F%2Fmimo-server-cn.xiaomimimo.com%2Fapi%2Fsts";
    let proxied = rewrite_mimo_bases(
        encoded,
        RewriteDirection::ToProxy,
        origin,
        None,
        ACCOUNT_BASE,
        &[],
    );
    assert!(!proxied.contains("mimo-server-cn"), "{proxied}");
    assert!(proxied.contains("__mimo_login"), "{proxied}");
}

#[test]
fn proxy_path_classification() {
    // mimoLoginSession.js:329-344, src/proxy.js:43-49
    assert!(is_account_proxy_path("/fe/service/login"));
    assert!(is_account_proxy_path("/pass/serviceLogin"));
    assert!(is_account_proxy_path("/sts"));
    assert!(!is_account_proxy_path(
        "/api/oauth/xiaomi-mimo/login/status"
    ));
    assert!(!is_account_proxy_path("/dashboard/providers"));
    assert!(!is_account_proxy_path("/v1/chat/completions"));
    assert!(!is_account_proxy_path("/__mimo_login/mimo/api/sts"));
    assert!(is_mimo_takeover_path("/__mimo_login/mimo/api/sts"));
    assert_eq!(
        takeover_upstream_path("/__mimo_login/mimo/api/sts"),
        "/api/sts"
    );
    assert_eq!(takeover_upstream_path("/__mimo_login/mimo"), "/");
}

#[test]
fn strip_headers_security_invariant() {
    // tests/unit/xiaomi-mimo-login-session-security.test.js:17-21
    for h in ["authorization", "proxy-authorization", "cookie", "host"] {
        assert!(is_stripped_upstream_header(h), "{h}");
        assert!(is_stripped_upstream_header(&h.to_uppercase()), "{h}");
    }
    assert!(!is_stripped_upstream_header("content-type"));
    assert!(!is_stripped_upstream_header("x-custom-sdk"));
}

#[test]
fn poll_verdict_shapes() {
    // login/status/route.js:14-44
    assert_eq!(
        poll_verdict(Some("x"), None, None),
        (404, json!({"status":"expired"}))
    );
    let sess = json!({"state":"s1","status":"pending","region":"cn"});
    assert_eq!(poll_verdict(Some("other"), Some(&sess), None).0, 404);
    assert_eq!(
        poll_verdict(Some("s1"), Some(&sess), None),
        (200, json!({"status":"pending","region":"cn"}))
    );
    let id = json!({"passToken":"pt","userId":"u","cUserId":null});
    let (code, body) = poll_verdict(Some("s1"), Some(&sess), Some(&id));
    assert_eq!(code, 200);
    assert_eq!(body["status"], "done");
    assert_eq!(body["passToken"], "pt");
}
