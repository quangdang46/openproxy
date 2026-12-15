#![forbid(unsafe_code)]

//! Grok TLS client — port of oracle
//! `js/9router/open-sse/services/grokTlsClient.js` with real
//! BoringSSL Chrome impersonation (a Chrome-ordered rustls
//! profile's JA3/JA4 did not match Chrome).
//!
//! Oracle behavior (evidence): grok.com sits behind Cloudflare
//! Enterprise, which rejects Node's native TLS fingerprint even with
//! valid `sso`+`sso-rw`+`cf_clearance` cookies, so `grokTlsFetch`
//! sends requests through an optional `wreq-js` session created with
//! `{ browser: "chrome_146", os: "macos" }` (`grokTlsClient.js:13-14,29`)
//! — i.e. a BoringSSL ClientHello + HTTP/2 stack impersonating
//! Chrome 146 on macOS (JA3/JA4 + Akamai HTTP/2 fingerprint of that
//! profile), with `GROK_TLS_USER_AGENT` matching the browser that
//! earned the `cf_clearance` cookie. Callers
//! (`executors/grok-web.js:402-435,517-558,578,604`,
//! `services/webIdentity.js:129-132`) add the Chrome header set
//! (Sec-Ch-Ua 146/macOS, Sec-Fetch-*, Origin/Referer) and the pasted
//! Cookie header. When wreq-js is absent the oracle fails fast with
//! `GrokTlsUnavailableError`, surfaced by the executor as HTTP 503
//! `TLS_CLIENT_UNAVAILABLE`. `grokTlsFetch` follows redirects, defaults
//! to a 120 s timeout, and buffers the body as bytes (asset downloads
//! are binary JPEGs).
//!
//! This port uses the Rust `wreq` 0.16.5 client (btls = BoringSSL
//! bindings, `http2` fork for Chrome HTTP/2 framing) with the
//! `wreq-util` 0.2.1 emulation profile `Profile::Chrome146` +
//! `Platform::MacOS` — the same profile family/name as the oracle's
//! wreq-js session. The profile's own default headers are disabled
//! (`headers(false)`): the oracle header set (UA Chrome/155,
//! Sec-Ch-Ua 146) is supplied explicitly by
//! [`grok_browser_headers`] merged under caller headers, so no
//! profile UA can override the cookie-matching UA. Decompression
//! (gzip/deflate/br/zstd) is enabled, mirroring wreq-js `Response`
//! decoding. Redirects follow up to 10 hops (wreq defaults to none;
//! set explicitly to match oracle `redirect: "follow"`). No proxy:
//! the oracle session is direct, and a proxy would change the egress
//! identity Cloudflare sees.
//!
//! Measured locally 2026-12-12 (scratch client + raw TCP capture of
//! the ClientHello, local TLS/HTTP2 server; no live grok/Cloudflare
//! calls; the in-crate test `client_hello_matches_chrome146_ja4`
//! re-measures this on every run):
//! - JA4 `t13d1516h2_8daaf6152771_d8a2da3f94cd` (stable across
//!   connections), ALPN `h2, http/1.1`, GREASE cipher/group/version/
//!   extension values, permuted extension order (so JA3 varies per
//!   connection, exactly as real Chrome), `X25519MLKEM768` key share,
//!   ALPS `application_settings` (0x44cd, new codepoint), ECH GREASE
//!   (0xfe0d), brotli certificate compression (0x1b), OCSP stapling
//!   (0x5), SCT (0x12), full Chrome cipher list incl. legacy
//!   CBC/RSA-kx suites.
//! - HTTP/2 Akamai fingerprint
//!   `1:65536;2:0;4:6291456;6:262144|15663105|0|m,a,s,p`: SETTINGS
//!   in that order, connection WINDOW_UPDATE 15663105, HEADERS
//!   priority exclusive dep-0 weight 220, pseudo-header order
//!   `:method,:authority,:scheme,:path`, request headers in caller
//!   order.
//!
//! No silent fallback: there is no rustls downgrade path. If the
//! impersonating client cannot be built or the fetch fails, the
//! error surfaces as [`GrokTlsUnavailableError`] (oracle 503
//! semantics). The dependency is unconditional (not feature-gated):
//! shipping a build without impersonation would silently lose grok
//! parity, and an erroring stub would be worse than a
//! non-impersonating client. Build machines need cmake, perl, and a C/C++ compiler
//! (btls-sys compiles BoringSSL; measured ~13 min cold on this
//! 1.5-CPU VM under parallel load, seconds incremental).
//!
//! Remaining gap: fingerprint equality with a real Chrome 146 is
//! established against the wreq-util profile + local capture, not
//! against live Cloudflare (no live calls / credentials in scope);
//! session resumption/PSK tickets and 0-RTT behavior over repeated
//! grok.com connections are unmeasured.

use futures_util::StreamExt as _;
use openproxy_core::upstream_body::{CappedBody, MAX_UPSTREAM_MEDIA_BYTES};
use std::time::Duration;

pub const GROK_TLS_BROWSER: &str = "chrome_146";
pub const GROK_TLS_OS: &str = "macos";
/// Oracle `GROK_TLS_USER_AGENT`. Must match
/// the UA of the browser the pasted `cf_clearance` was issued to.
pub const GROK_TLS_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/155.0.0.0 Safari/537.36";
/// Chrome 146 ALPN offer, actually offered by this client.
pub const GROK_CHROME_ALPN: &[&str] = &["h2", "http/1.1"];
/// ALPN actually offered (same as Chrome's).
pub const GROK_OFFERED_ALPN: &[&[u8]] = &[b"h2", b"http/1.1"];
/// Oracle default `timeoutMs`.
pub const GROK_TLS_DEFAULT_TIMEOUT: Duration = Duration::from_millis(120_000);
/// Measured JA4 of the chrome_146/macOS profile (local ClientHello
/// capture, 2026-12-12; re-measured by unit test).
pub const GROK_JA4: &str = "t13d1516h2_8daaf6152771_d8a2da3f94cd";
/// Measured Akamai HTTP/2 fingerprint (local h2 capture, 2026-12-12):
/// SETTINGS|WINDOW_UPDATE|PRIORITY|pseudo-header order.
pub const GROK_AKAMAI_H2: &str = "1:65536;2:0;4:6291456;6:262144|15663105|0|m,a,s,p";

/// Static Chrome header set sent by the oracle grok-web executor
/// in oracle insertion order. Dynamic
/// per-request headers (Cookie, Content-Type, Baggage, x-statsig-id,
/// Browser-Id, x-xai-request-id, traceparent) stay caller-supplied.
/// `Accept-Encoding` is `gzip, deflate, br` (oracle
/// `utils/zstdCompat.js` adds `zstd` only when the runtime can decode
/// it); this client can decode all of gzip/deflate/br/zstd, but the
/// advertised set stays the oracle's documented value.
pub fn grok_browser_headers() -> Vec<(&'static str, &'static str)> {
    vec![
        ("Accept", "*/*"),
        ("Accept-Encoding", "gzip, deflate, br"),
        ("Accept-Language", "en-US,en;q=0.9"),
        ("Cache-Control", "no-cache"),
        ("Origin", "https://grok.com"),
        ("Pragma", "no-cache"),
        ("Referer", "https://grok.com/"),
        (
            "Sec-Ch-Ua",
            "\"Chromium\";v=\"146\", \"Not(A:Brand\";v=\"24\"",
        ),
        ("Sec-Ch-Ua-Mobile", "?0"),
        ("Sec-Ch-Ua-Platform", "\"macOS\""),
        ("Sec-Fetch-Dest", "empty"),
        ("Sec-Fetch-Mode", "cors"),
        ("Sec-Fetch-Site", "same-origin"),
        ("User-Agent", GROK_TLS_USER_AGENT),
    ]
}

/// Merge caller headers over the oracle browser header set: a caller
/// header replaces the same-named (case-insensitive) default in
/// place, new caller headers append in caller order. Deterministic
/// wire order, no duplicates — the oracle builds one JS headers
/// object the same way.
pub fn grok_merged_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    let mut merged: Vec<(String, String)> = grok_browser_headers()
        .into_iter()
        .map(|(n, v)| (n.to_string(), v.to_string()))
        .collect();
    for (name, value) in headers {
        if let Some(slot) = merged
            .iter_mut()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
        {
            slot.1 = value.clone();
        } else {
            merged.push((name.clone(), value.clone()));
        }
    }
    merged
}

///
/// `typeof text === "string" && /just a moment|attention required|cf-mitigated/i.test(text)`.
/// The `/i` flag uses Unicode simple case folding; the patterns are ASCII so a
/// full `to_lowercase` on the haystack matches on all recorded inputs.
pub fn is_cloudflare_challenge(text: serde_json::Value) -> Result<serde_json::Value, String> {
    let matched = match &text {
        serde_json::Value::String(s) => {
            let lower = s.to_lowercase();
            lower.contains("just a moment")
                || lower.contains("attention required")
                || lower.contains("cf-mitigated")
        }
        _ => false,
    };
    Ok(serde_json::Value::Bool(matched))
}

/// Typed convenience wrapper over [`is_cloudflare_challenge`].
pub fn is_cloudflare_challenge_str(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("just a moment")
        || lower.contains("attention required")
        || lower.contains("cf-mitigated")
}

/// Oracle `GrokTlsUnavailableError`: the
/// TLS-impersonating transport is unavailable; executor maps it to
/// HTTP 503 `TLS_CLIENT_UNAVAILABLE`. Produced when client
/// construction or the fetch itself fails — never a silent downgrade
/// to a non-impersonating transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokTlsUnavailableError(pub String);

impl std::fmt::Display for GrokTlsUnavailableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for GrokTlsUnavailableError {}

/// ClientHello-shaped summary of the configured profile, for tests
/// and diagnostics: (cipher suite names in offer order, kx group
/// names in offer order, ALPN offered). Values are the measured
/// chrome_146 wire lists (GREASE omitted), re-verified against a
/// captured ClientHello by unit test.
pub fn grok_tls_profile() -> (Vec<String>, Vec<String>, Vec<String>) {
    let suites = [
        "TLS13_AES_128_GCM_SHA256",
        "TLS13_AES_256_GCM_SHA384",
        "TLS13_CHACHA20_POLY1305_SHA256",
        "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
        "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
        "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384",
        "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
        "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256",
        "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256",
        "TLS_ECDHE_RSA_WITH_AES_128_CBC_SHA",
        "TLS_ECDHE_RSA_WITH_AES_256_CBC_SHA",
        "TLS_RSA_WITH_AES_128_GCM_SHA256",
        "TLS_RSA_WITH_AES_256_GCM_SHA384",
        "TLS_RSA_WITH_AES_128_CBC_SHA",
        "TLS_RSA_WITH_AES_256_CBC_SHA",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let groups = ["X25519MLKEM768", "X25519", "secp256r1", "secp384r1"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let alpn = GROK_OFFERED_ALPN
        .iter()
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    (suites, groups, alpn)
}

/// BoringSSL client impersonating Chrome 146 on macOS (oracle
/// `createSession({browser: "chrome_146", os: "macos"})`), profile
/// default headers disabled (oracle header set is applied per
/// request by [`grok_tls_fetch`]), redirects followed (oracle
/// `redirect: "follow"`), direct connection (no proxy).
pub fn grok_http_client(timeout: Duration) -> Result<wreq::Client, GrokTlsUnavailableError> {
    let names: Vec<String> = grok_browser_headers()
        .into_iter()
        .map(|(n, _)| n.to_string())
        .collect();
    grok_client_with_header_names(timeout, &names)
}

/// As [`grok_http_client`], with the exact header names (casing +
/// order) the request will carry: wreq serializes HTTP/1.1 header
/// names lowercase unless an `OrigHeaderMap` preserves the Chrome
/// title-case spelling and oracle order.
fn grok_client_with_header_names(
    timeout: Duration,
    header_names: &[String],
) -> Result<wreq::Client, GrokTlsUnavailableError> {
    let mut orig_headers = wreq::header::OrigHeaderMap::new();
    for name in header_names {
        orig_headers.insert(name.clone());
    }
    wreq::Client::builder()
        .emulation(
            wreq_util::Emulation::builder()
                .profile(wreq_util::Profile::Chrome146)
                .platform(wreq_util::Platform::MacOS)
                .headers(false)
                .build(),
        )
        .orig_headers(orig_headers)
        .redirect(wreq::redirect::Policy::limited(10))
        .no_proxy()
        .timeout(timeout)
        .build()
        .map_err(|e| GrokTlsUnavailableError(format!("grok TLS client unavailable ({e})")))
}

/// Buffered response mirroring the oracle's native-`Response` return:
/// status + headers + raw body bytes (never UTF-8 decoded; content
/// encodings are decoded by the transport, as wreq-js does).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokTlsResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Bounded wreq body read: wreq's `Response` has no `chunk()`, so
/// drive `bytes_stream()` into the shared [`CappedBody`]
/// accumulator (same cap logic as the reqwest helpers).
pub(crate) async fn read_wreq_body_capped(
    response: wreq::Response,
    cap: usize,
) -> Result<Vec<u8>, String> {
    let mut body = CappedBody::new(response.content_length(), cap).map_err(|e| e.to_string())?;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        if body.push(&chunk).map_err(|e| e.to_string())? {
            break;
        }
    }
    Ok(body.finish())
}

/// `grokTlsFetch(url, {method, headers, body, timeoutMs})`
///  over the impersonating client above.
pub async fn grok_tls_fetch(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body: Option<Vec<u8>>,
    timeout: Duration,
) -> Result<GrokTlsResponse, GrokTlsUnavailableError> {
    let merged = grok_merged_headers(headers);
    let names: Vec<String> = merged.iter().map(|(n, _)| n.clone()).collect();
    let client = grok_client_with_header_names(timeout, &names)?;
    let method = wreq::Method::from_bytes(method.to_uppercase().as_bytes())
        .map_err(|e| GrokTlsUnavailableError(format!("grok TLS client unavailable ({e})")))?;
    let mut request = client.request(method, url);
    for (name, value) in merged {
        request = request.header(name.as_str(), value.as_str());
    }
    if let Some(bytes) = body {
        request = request.body(bytes);
    }
    let response = request
        .send()
        .await
        .map_err(|e| GrokTlsUnavailableError(format!("grok TLS fetch failed ({e})")))?;
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    // Generic transport (chat replies and media downloads), so
    // the media cap; oversize surfaces as the fetch error.
    let body = read_wreq_body_capped(response, MAX_UPSTREAM_MEDIA_BYTES)
        .await
        .map_err(|e| GrokTlsUnavailableError(format!("grok TLS fetch failed ({e})")))?;
    Ok(GrokTlsResponse {
        status,
        headers,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn oracle_constants_and_headers() {
        assert_eq!(GROK_TLS_BROWSER, "chrome_146");
        assert_eq!(GROK_TLS_OS, "macos");
        assert!(GROK_TLS_USER_AGENT.contains("Chrome/155.0.0.0"));
        assert!(GROK_TLS_USER_AGENT.contains("Macintosh; Intel Mac OS X 10_15_7"));
        let headers = grok_browser_headers();
        let names: Vec<&str> = headers.iter().map(|(n, _)| *n).collect();
        assert_eq!(
            names,
            [
                "Accept",
                "Accept-Encoding",
                "Accept-Language",
                "Cache-Control",
                "Origin",
                "Pragma",
                "Referer",
                "Sec-Ch-Ua",
                "Sec-Ch-Ua-Mobile",
                "Sec-Ch-Ua-Platform",
                "Sec-Fetch-Dest",
                "Sec-Fetch-Mode",
                "Sec-Fetch-Site",
                "User-Agent",
            ]
        );
        let get = |n: &str| headers.iter().find(|(k, _)| *k == n).map(|(_, v)| *v);
        assert_eq!(
            get("Sec-Ch-Ua"),
            Some("\"Chromium\";v=\"146\", \"Not(A:Brand\";v=\"24\"")
        );
        assert_eq!(get("Sec-Ch-Ua-Platform"), Some("\"macOS\""));
        assert_eq!(get("User-Agent"), Some(GROK_TLS_USER_AGENT));
        // No zstd advertised: oracle documented value stays.
        assert!(!get("Accept-Encoding").unwrap().contains("zstd"));
    }

    #[test]
    fn merged_headers_caller_overrides_in_place() {
        let merged = grok_merged_headers(&[
            ("user-agent".into(), "Caller/1.0".into()),
            ("Cookie".into(), "sso=test".into()),
        ]);
        let names: Vec<&str> = merged.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names.len(), 15);
        assert_eq!(names[13], "User-Agent");
        assert_eq!(merged[13].1, "Caller/1.0");
        assert_eq!(names[14], "Cookie");
        assert_eq!(
            names
                .iter()
                .filter(|n| n.eq_ignore_ascii_case("user-agent"))
                .count(),
            1
        );
    }

    #[test]
    fn tls_profile_chrome146_measured() {
        let (suites, groups, alpn) = grok_tls_profile();
        assert_eq!(suites.len(), 15);
        assert_eq!(suites[0], "TLS13_AES_128_GCM_SHA256");
        assert_eq!(suites[14], "TLS_RSA_WITH_AES_256_CBC_SHA");
        assert_eq!(
            groups,
            ["X25519MLKEM768", "X25519", "secp256r1", "secp384r1"]
        );
        assert_eq!(GROK_CHROME_ALPN, ["h2", "http/1.1"]);
        assert_eq!(alpn, ["h2", "http/1.1"]);
        assert_eq!(GROK_JA4, "t13d1516h2_8daaf6152771_d8a2da3f94cd");
        assert!(grok_http_client(GROK_TLS_DEFAULT_TIMEOUT).is_ok());
    }

    #[test]
    fn cloudflare_challenge_detection() {
        assert!(is_cloudflare_challenge_str("Just a Moment..."));
        assert!(is_cloudflare_challenge_str("cf-mitigated: challenge"));
        assert!(!is_cloudflare_challenge_str("{\"ok\":true}"));
        assert_eq!(
            is_cloudflare_challenge(serde_json::json!("ATTENTION REQUIRED")).unwrap(),
            serde_json::json!(true)
        );
        assert_eq!(
            is_cloudflare_challenge(serde_json::json!(42)).unwrap(),
            serde_json::json!(false)
        );
    }

    /// Local mock HTTP/1.1 server: captures the raw request head and
    /// replies with binary body bytes (JPEG-like, non-UTF8).
    fn mock_server() -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf).into_owned();
                    let len = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    let head_len = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                    if buf.len() >= head_len + len {
                        break;
                    }
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
            let body: &[u8] = b"\xff\xd8\xff\xe0binary\x80\x81";
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        });
        (format!("http://{addr}/rest/app-chat/conversations/new"), rx)
    }

    #[tokio::test]
    async fn fetch_sends_chrome_headers_and_buffers_binary() {
        let (url, rx) = mock_server();
        let response = grok_tls_fetch(
            &url,
            "post",
            &[
                ("Content-Type".into(), "application/json".into()),
                ("Cookie".into(), "sso=test".into()),
            ],
            Some(b"{}".to_vec()),
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"\xff\xd8\xff\xe0binary\x80\x81");
        let raw = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            raw.starts_with("POST /rest/app-chat/conversations/new HTTP/1.1"),
            "{raw}"
        );
        // Oracle header set on the wire (h1 case preserved by wreq),
        // Accept-Encoding now really decodable so advertised as-is.
        for needle in [
            "User-Agent: Mozilla/5.0 (Macintosh;",
            "Sec-Ch-Ua: \"Chromium\";v=\"146\"",
            "Sec-Ch-Ua-Platform: \"macOS\"",
            "Sec-Fetch-Site: same-origin",
            "Accept-Encoding: gzip, deflate, br",
            "Origin: https://grok.com",
            "Cookie: sso=test",
        ] {
            assert!(raw.contains(needle), "missing {needle:?} in:\n{raw}");
        }
        // Exactly one User-Agent (profile headers disabled).
        assert_eq!(raw.matches("User-Agent:").count(), 1, "{raw}");
        // Oracle order: Accept before Sec-Ch-Ua before User-Agent
        // before caller-appended Cookie.
        let pos = |n: &str| raw.find(n).unwrap();
        assert!(pos("Accept:") < pos("Sec-Ch-Ua:"));
        assert!(pos("Sec-Ch-Ua:") < pos("User-Agent:"));
        assert!(pos("User-Agent:") < pos("Cookie:"));
    }

    #[tokio::test]
    async fn fetch_follows_redirects_and_decodes_gzip() {
        // Two sequential connections: 302 -> /final, then gzip body.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for i in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf).unwrap();
                if i == 0 {
                    stream
                        .write_all(
                            b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .unwrap();
                } else {
                    // gzip({"ok":true}) fixture.
                    let body: &[u8] = &[
                        31, 139, 8, 0, 0, 0, 0, 0, 2, 3, 171, 86, 202, 207, 86, 178, 42, 41, 42,
                        77, 173, 5, 0, 144, 95, 212, 167, 11, 0, 0, 0,
                    ];
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    stream.write_all(head.as_bytes()).unwrap();
                    stream.write_all(body).unwrap();
                }
            }
        });
        let response = grok_tls_fetch(
            &format!("http://{addr}/redir"),
            "GET",
            &[],
            None,
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"{\"ok\":true}");
    }

    fn is_grease(v: u16) -> bool {
        (v & 0x0f0f) == 0x0a0a && (v >> 8) == (v & 0xff)
    }

    /// Capture the real ClientHello on a raw local TCP listener and
    /// verify the JA4 + Chrome extension set. The fetch itself fails
    /// (listener closes) — that error must surface, not downgrade.
    #[tokio::test]
    async fn client_hello_matches_chrome146_ja4() {
        use sha2::Digest;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 65536];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.len() >= 5 {
                            let len = u16::from_be_bytes([buf[3], buf[4]]) as usize;
                            if buf.len() >= 5 + len {
                                break;
                            }
                        }
                    }
                }
            }
            let _ = tx.send(buf);
        });
        let result = grok_tls_fetch(
            &format!("https://localhost:{port}/"),
            "GET",
            &[],
            None,
            Duration::from_secs(10),
        )
        .await;
        assert!(result.is_err(), "closed listener must surface an error");
        let data = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(data[0], 22, "TLS handshake record");
        let hs = &data[5..];
        assert_eq!(hs[0], 1, "ClientHello");
        let body = &hs[4..];
        let mut p = 2 + 32;
        p += 1 + body[p] as usize; // session id
        let clen = u16::from_be_bytes([body[p], body[p + 1]]) as usize;
        p += 2;
        let ciphers: Vec<u16> = body[p..p + clen]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        p += clen;
        p += 1 + body[p] as usize; // compression methods
        let elen = u16::from_be_bytes([body[p], body[p + 1]]) as usize;
        p += 2;
        let end = p + elen;
        let (mut exts, mut alpn, mut sigalgs, mut groups, mut keyshare) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut sni = false;
        while p < end {
            let et = u16::from_be_bytes([body[p], body[p + 1]]);
            let el = u16::from_be_bytes([body[p + 2], body[p + 3]]) as usize;
            let ev = &body[p + 4..p + 4 + el];
            exts.push(et);
            match et {
                0 => sni = true,
                10 => {
                    let n = u16::from_be_bytes([ev[0], ev[1]]) as usize;
                    groups = ev[2..2 + n]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_be_bytes(*c))
                        .collect();
                }
                13 => {
                    let n = u16::from_be_bytes([ev[0], ev[1]]) as usize;
                    sigalgs = ev[2..2 + n]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_be_bytes(*c))
                        .collect();
                }
                16 => {
                    let n = u16::from_be_bytes([ev[0], ev[1]]) as usize;
                    let mut q = 2;
                    while q < 2 + n {
                        let l = ev[q] as usize;
                        alpn.push(String::from_utf8_lossy(&ev[q + 1..q + 1 + l]).into_owned());
                        q += 1 + l;
                    }
                }
                51 => {
                    let n = u16::from_be_bytes([ev[0], ev[1]]) as usize;
                    let mut q = 2;
                    while q < 2 + n {
                        let g = u16::from_be_bytes([ev[q], ev[q + 1]]);
                        let l = u16::from_be_bytes([ev[q + 2], ev[q + 3]]) as usize;
                        keyshare.push(g);
                        q += 4 + l;
                    }
                }
                _ => {}
            }
            p += 4 + el;
        }
        assert!(sni);
        assert_eq!(alpn, ["h2", "http/1.1"]);
        // Chrome-only extensions rustls could not emit.
        for ext in [0x44cdu16, 0xfe0d, 0x001b, 0x0012, 0x0005] {
            assert!(exts.contains(&ext), "missing extension {ext:#06x}");
        }
        assert!(exts.iter().any(|e| is_grease(*e)), "GREASE extension");
        assert!(ciphers.iter().any(|c| is_grease(*c)), "GREASE cipher");
        let real_ciphers: Vec<u16> = ciphers.iter().copied().filter(|c| !is_grease(*c)).collect();
        assert_eq!(real_ciphers.len(), 15);
        assert_eq!(real_ciphers[0], 0x1301);
        assert_eq!(real_ciphers[14], 0x0035);
        let real_groups: Vec<u16> = groups.iter().copied().filter(|g| !is_grease(*g)).collect();
        assert_eq!(real_groups, [0x11ec, 0x001d, 0x0017, 0x0018]); // MLKEM768, X25519, P-256, P-384
        assert!(keyshare.contains(&0x11ec), "MLKEM768 key share");
        // JA4 (extension order is permuted, so JA3 varies like Chrome).
        let nc = real_ciphers.len();
        let ne = exts.iter().filter(|e| !is_grease(**e)).count();
        let a = format!("t13d{nc:02}{ne:02}h2");
        let mut sorted_ciphers = real_ciphers.clone();
        sorted_ciphers.sort_unstable();
        let b_in = sorted_ciphers
            .iter()
            .map(|c| format!("{c:04x}"))
            .collect::<Vec<_>>()
            .join(",");
        let b = &format!("{:x}", sha2::Sha256::digest(b_in.as_bytes()))[..12];
        let mut ext_wo: Vec<u16> = exts
            .iter()
            .copied()
            .filter(|e| !is_grease(*e) && *e != 0 && *e != 16)
            .collect();
        ext_wo.sort_unstable();
        let c_in = format!(
            "{}_{}",
            ext_wo
                .iter()
                .map(|e| format!("{e:04x}"))
                .collect::<Vec<_>>()
                .join(","),
            sigalgs
                .iter()
                .map(|s| format!("{s:04x}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        let c = &format!("{:x}", sha2::Sha256::digest(c_in.as_bytes()))[..12];
        assert_eq!(format!("{a}_{b}_{c}"), GROK_JA4);
    }
}
