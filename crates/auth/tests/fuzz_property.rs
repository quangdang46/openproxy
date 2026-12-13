//! Deterministic fuzz/property spot checks (round 20): SAML XML +
//! xs:dateTime, OIDC JWS/JWKS, and the SAML/OIDC config pickers.
//! No proptest/quickcheck in the workspace; a seeded xorshift keeps
//! every run byte-identical so a failure reproduces from the seed.

use openproxy_auth::oidc_jwt::{
    OidcVerifyOptions, verify_ed448, verify_eddsa, verify_es256, verify_es384, verify_es512,
    verify_oidc_id_token,
};
use openproxy_auth::saml_dsig::{MAX_SAML_XML_BYTES, parse_xml, parse_xs_datetime};
use serde_json::{Value, json};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

const SAML_DOC: &str = concat!(
    r#"<?xml version="1.0"?><samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" "#,
    r#"xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_r1" Version="2.0">"#,
    r#"<saml:Assertion ID="_a1"><saml:Subject><saml:NameID>user@example.com</saml:NameID></saml:Subject>"#,
    r#"<saml:Conditions NotBefore="2026-12-12T03:00:00Z" NotOnOrAfter="2026-12-12T04:00:00Z"/>"#,
    r#"<saml:AttributeStatement><saml:Attribute Name="email">"#,
    r#"<saml:AttributeValue>a&amp;b&#x41;</saml:AttributeValue></saml:Attribute>"#,
    r#"</saml:AttributeStatement></saml:Assertion></samlp:Response>"#
);

#[test]
fn saml_xml_mutations_never_panic() {
    assert!(parse_xml(SAML_DOC).is_ok());
    let mut rng = Rng(0x5eed_0001);
    let alphabet: &[u8] = b"<>/=\"'&;#!-[]CDATAxmlsamlp: \t\n\x00\xff";
    let mut ok = 0usize;
    for _ in 0..4000 {
        let mut doc = SAML_DOC.as_bytes().to_vec();
        for _ in 0..=rng.below(8) {
            match rng.below(3) {
                0 if !doc.is_empty() => {
                    let i = rng.below(doc.len());
                    doc[i] = *rng.pick(alphabet);
                }
                1 if !doc.is_empty() => {
                    doc.remove(rng.below(doc.len()));
                }
                _ => {
                    let i = rng.below(doc.len() + 1);
                    doc.insert(i, *rng.pick(alphabet));
                }
            }
        }
        // Mutations may split UTF-8 (all-ASCII base + inserted bytes
        // stay ASCII except \xff, which lossy-replaces) — the parser
        // only ever sees &str in production (base64-decoded body is
        // checked there), so lossy is the right harness shape.
        let text = String::from_utf8_lossy(&doc);
        if let Ok(root) = parse_xml(&text) {
            ok += 1;
            // Walk whatever survived: text_content is recursive and
            // must stay bounded by the parser's depth cap.
            let _ = root.text_content();
        }
    }
    // Some mutations (whitespace/attr-value edits) stay well-formed;
    // zero would mean the harness never reaches the success path.
    assert!(ok > 0, "no mutated doc parsed");
}

#[test]
fn saml_xml_structured_bounds() {
    // Oversized document rejected before parsing.
    let big = format!("<a>{}</a>", "x".repeat(MAX_SAML_XML_BYTES));
    assert!(parse_xml(&big).is_err());
    // Deep nesting: error, not stack overflow.
    let deep = "<a>".repeat(100_000);
    assert!(parse_xml(&deep).is_err());
    // Attribute flood on one element.
    let mut attrs = String::from("<a");
    for i in 0..10_000 {
        attrs.push_str(&format!(" a{i}=\"v\""));
    }
    attrs.push_str("/>");
    assert!(parse_xml(&attrs).is_err());
    // Namespace-declaration flood: unique prefixes per level used to
    // make every leaf clone a ~20k-entry scope Vec (quadratic-plus
    // allocation amplification from a few hundred KB of input).
    // Now bounded by a total-declaration cap.
    let mut doc = String::new();
    for level in 0..100 {
        doc.push_str("<a");
        for i in 0..200 {
            doc.push_str(&format!(" xmlns:p{level}_{i}=\"u\""));
        }
        doc.push('>');
    }
    doc.push_str(&"<b/>".repeat(5_000));
    doc.push_str(&"</a>".repeat(100));
    assert!(parse_xml(&doc).is_err(), "ns-decl flood must be rejected");
    // A merely namespace-rich but plausible document still parses,
    // with many siblings under a deep scope (the clone-amplification
    // shape at legitimate scale).
    let mut doc = String::new();
    for level in 0..50 {
        doc.push_str(&format!("<a xmlns:p{level}=\"urn:x{level}\">"));
    }
    doc.push_str(&"<b/>".repeat(5_000));
    doc.push_str(&"</a>".repeat(50));
    assert!(parse_xml(&doc).is_ok());
    // Entity-expansion shapes: undefined entities and char refs to
    // non-XML chars are errors; predefined refs decode.
    for bad in [
        "<a>&xxe;</a>",
        "<a>&#0;</a>",
        "<a>&#xD800;</a>",
        "<a>&#99999999999999999999;</a>",
        "<!DOCTYPE a [<!ENTITY x \"y\">]><a>&x;</a>",
        "<a><![CDATA[unterminated</a>",
        "<a b=\"<\"/>",
    ] {
        assert!(parse_xml(bad).is_err(), "{bad}");
    }
    assert_eq!(
        parse_xml("<a>&lt;&amp;&#65;&#x42;</a>")
            .unwrap()
            .text_content(),
        "<&AB"
    );
}

#[test]
fn xs_datetime_extremes_saturate_not_overflow() {
    assert_eq!(
        parse_xs_datetime("2026-12-12T03:00:00Z"),
        Some(1_797_044_400)
    );
    // Huge fields used to overflow i64 arithmetic (panic in debug,
    // wrap to a wrong-signed instant in release). Saturating keeps
    // the ordering a Conditions check relies on.
    assert_eq!(
        parse_xs_datetime("999999999999999999-01-01T00:00:00Z"),
        Some(i64::MAX)
    );
    assert_eq!(
        parse_xs_datetime("-999999999999999999-01-01T00:00:00Z"),
        Some(i64::MIN)
    );
    for s in [
        "2026-999999999999-999999999999T999999999999:99:99Z",
        "2026-01-01T00:00:00+999999999999:99",
        "2026-01-01T00:00:00-999999999999:99",
        "0-0-0T0:0:0Z",
        "2026-13-40T25:61:61Z",
    ] {
        let _ = parse_xs_datetime(s); // must not panic
    }
    // Random structured fields: never panic, result ordered by year
    // for in-range months/days.
    let mut rng = Rng(0x5eed_0002);
    let mut prev: Option<(i64, i64)> = None;
    for _ in 0..2000 {
        let year = rng.below(20_000) as i64 - 5_000;
        let month = 1 + rng.below(12) as i64;
        let day = 1 + rng.below(28) as i64;
        let s = format!("{year}-{month:02}-{day:02}T00:00:00Z");
        let t = parse_xs_datetime(&s).expect("in-range date parses");
        if let Some((py, pt)) = prev
            && year > py + 1
        {
            assert!(t > pt, "{s}");
        }
        prev = Some((year, t));
    }
    // Garbage never panics.
    for _ in 0..2000 {
        let n = rng.below(40);
        let s: String = rng.bytes(n).iter().map(|b| (b % 95 + 32) as char).collect();
        let _ = parse_xs_datetime(&s);
    }
}

fn b64url(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

#[test]
fn oidc_random_tokens_and_jwks_never_panic_or_verify() {
    let mut rng = Rng(0x5eed_0003);
    let algs = [
        "RS256", "PS512", "ES256", "ES384", "ES512", "EdDSA", "HS256", "none", "RS999", "",
    ];
    for _ in 0..1500 {
        let header = json!({
            "alg": rng.pick(&algs),
            "kid": format!("k{}", rng.below(4)),
            "crit": if rng.below(4) == 0 { json!(["exp"]) } else { Value::Null },
        });
        let payload = json!({
            "iss": "https://idp.example", "aud": "cid",
            "exp": 9_999_999_999i64, "nonce": "n",
        });
        let sig_len = rng.below(600);
        let token = format!(
            "{}.{}.{}",
            b64url(header.to_string().as_bytes()),
            b64url(payload.to_string().as_bytes()),
            b64url(&rng.bytes(sig_len))
        );
        // Random JWKS: every family, truncated/oversized key material.
        let key = |rng: &mut Rng| {
            let n = rng.below(1100);
            b64url(&rng.bytes(n))
        };
        let jwks = json!({"keys": [
            {"kty": "RSA", "kid": "k0", "n": key(&mut rng), "e": key(&mut rng)},
            {"kty": "EC", "kid": "k1", "crv": rng.pick(&["P-256", "P-384", "P-521"]),
             "x": key(&mut rng), "y": key(&mut rng)},
            {"kty": "OKP", "kid": "k2", "crv": rng.pick(&["Ed25519", "Ed448"]),
             "x": key(&mut rng)},
            {"kty": "oct", "kid": "k3", "k": key(&mut rng)},
        ]});
        let opts = OidcVerifyOptions {
            issuer: Some("https://idp.example"),
            audience: Some("cid"),
            nonce: Some("n"),
            client_secret: Some("test-secret-value"),
            allowed_algs: &[],
            now_epoch_secs: Some(1_700_000_000),
        };
        // A random signature verifying would be a critical finding.
        assert!(
            verify_oidc_id_token(&jwks, &token, &opts).is_err(),
            "random token verified: {token}"
        );
    }
    // Oversized token and segment garbage.
    let big = format!("{}.{}.{}", "a".repeat(200_000), "b", "c");
    assert!(verify_oidc_id_token(&json!({"keys": []}), &big, &Default::default()).is_err());
    for token in ["", ".", "..", "a.b.c.d", "é.é.é", "===.===.==="] {
        assert!(verify_oidc_id_token(&json!({"keys": []}), token, &Default::default()).is_err());
    }
    // JWKS with a huge key count: only the first MAX_JWKS_KEYS are
    // considered, and the call stays cheap.
    let many = json!({"keys": (0..5000).map(|i| json!({
        "kty": "oct", "kid": format!("k{i}"), "k": b64url(&[7u8; 32])
    })).collect::<Vec<_>>()});
    let header = b64url(br#"{"alg":"HS256"}"#);
    let payload = b64url(br#"{"exp":9999999999}"#);
    let token = format!("{header}.{payload}.{}", b64url(&[0u8; 32]));
    assert!(verify_oidc_id_token(&many, &token, &Default::default()).is_err());
}

#[test]
fn oidc_ec_verify_random_bytes_never_panic() {
    let mut rng = Rng(0x5eed_0004);
    for _ in 0..800 {
        let (xn, yn, sn) = (rng.below(80), rng.below(80), rng.below(160));
        let (x, y, sig) = (rng.bytes(xn), rng.bytes(yn), rng.bytes(sn));
        let _ = verify_es256(&x, &y, b"input", &sig);
        let _ = verify_es384(&x, &y, b"input", &sig);
        let _ = verify_es512(&x, &y, b"input", &sig);
        let _ = verify_eddsa(&x, b"input", &sig);
        let _ = verify_ed448(&x, b"input", &sig);
    }
}

fn random_json(rng: &mut Rng, depth: usize) -> Value {
    match rng.below(if depth == 0 { 6 } else { 9 }) {
        0 => Value::Null,
        1 => json!(rng.below(2) == 0),
        2 => json!(rng.next() as i64),
        3 => json!((rng.next() % 1_000_000) as f64 / 7.0),
        4 => json!(rng.pick(&[
            "",
            "https://idp.example/",
            "user@example.com",
            "é🎉",
            "-----BEGIN CERTIFICATE-----AAAA-----END CERTIFICATE-----",
            "a/b/c///",
        ])),
        5 => json!({"$undefined": true}),
        6 => Value::Array(
            (0..rng.below(4))
                .map(|_| random_json(rng, depth - 1))
                .collect(),
        ),
        _ => {
            let keys = [
                "oidcIssuerUrl",
                "oidcClientId",
                "oidcClientSecret",
                "samlEntryPoint",
                "samlCert",
                "email",
                "name",
                "authorizationEndpoint",
                "scopes",
            ];
            let mut map = serde_json::Map::new();
            for _ in 0..rng.below(5) {
                map.insert(rng.pick(&keys).to_string(), random_json(rng, depth - 1));
            }
            Value::Object(map)
        }
    }
}

#[test]
fn saml_oidc_config_pickers_random_json_never_panic() {
    let mut rng = Rng(0x5eed_0005);
    for _ in 0..3000 {
        let v = random_json(&mut rng, 3);
        let _ = openproxy_auth::oidc::is_oidc_configured(v.clone());
        let _ = openproxy_auth::oidc::build_oidc_authorization_url(v.clone());
        let _ = openproxy_auth::oidc::pick_oidc_email(v.clone());
        let _ = openproxy_auth::oidc::pick_oidc_display_name(v.clone());
        let _ = openproxy_auth::saml::is_saml_configured(v.clone());
        let _ = openproxy_auth::saml::pick_saml_email(v.clone(), v.clone());
        let _ = openproxy_auth::saml::get_saml_runtime_config_from_settings(v);
    }
    // Oversized cert string formats in linear time, 64-char lines.
    let out = openproxy_auth::saml::format_x509_certificate("A".repeat(1_000_000)).unwrap();
    assert!(out.starts_with("-----BEGIN CERTIFICATE-----\n"));
    assert!(
        out.lines()
            .all(|l| l.len() <= 64 || l.contains("CERTIFICATE"))
    );
}
