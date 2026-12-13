#![forbid(unsafe_code)]

//! SSRF guard with resolved-IP pinning (oracle
//! `src/shared/utils/ssrfGuard.js`: `assertPublicUrl`,
//! `assertPublicUrlResolved`, `fetchPublic`).
//!
//! Round-3 hardened `crates/server/src/v1_extra_routes.rs` with
//! resolve-validate-pin per redirect hop. This module is the shared
//! core version (server depends on core) closing the residuals that
//! audit found in that copy:
//!
//! 1. **Pin-key mismatch**: the server copy validated a normalized
//!    host (lowercase, trailing dots stripped) but handed reqwest
//!    `resolve_to_addrs(normalized, …)` while the request URL still
//!    carried the original host (`Example.COM.`). If hyper's
//!    resolver lookup key differs by case/trailing dot, the override
//!    silently misses and DNS is re-resolved at connect time — the
//!    exact rebinding TOCTOU the pin exists to close. Here the URL
//!    itself is rewritten to the canonical host, so URL host, pin
//!    key, `Host` header and TLS SNI/cert name are one string.
//! 2. **Incomplete blocked ranges**: multicast 224/4, 192.0.0.0/24
//!    (IETF special registry, incl. 192.0.0.170/171 NAT64 DNS64),
//!    192.31.196/24, 192.52.193/24, 192.88.99/24, 192.175.48/24,
//!    IPv6 multicast ff00::/8, Teredo 2001::/32, benchmarking
//!    2001:2::/48, ORCHID 2001:10::/28 + 2001:20::/28, documentation
//!    3fff::/20, SRv6 SIDs 5f00::/16 were not blocked.
//! 3. **Embedded-IPv4 forms**: IPv4-mapped `::ffff:a.b.c.d` (incl.
//!    hex spelling `::ffff:7f00:1`), NAT64 well-known/local-use,
//!    IPv4-compatible `::a.b.c.d`, 6to4 `2002::/16` embedding a
//!    private IPv4, and Teredo's embedded server IPv4 are all
//!    checked against the IPv4 set. `0.0.0.0/8` and `::`/`::1` are
//!    blocked; WHATWG URL parsing normalizes exotic IPv4 spellings
//!    (`0x7f.1`, `2130706433`, `0177.0.0.1`) before we see them.
//! 4. **Credentials in URL** are rejected for public fetches
//!    (userinfo confusion / credential leak to redirect targets).
//! 5. Redirects: every hop — relative, same-host, cross-host —
//!    re-runs resolve-validate-pin; scheme downgrade to non-http(s)
//!    is rejected; the pinned client is `no_proxy()` so an env proxy
//!    cannot re-resolve DNS and defeat the pin. TLS identity is the
//!    canonical hostname (reqwest/rustls SNI + cert verification),
//!    never the pinned IP.
//!
//! Coordinator seam: replace the `is_blocked_ip` / `url_host` /
//! `is_blocked_host` / `assert_public_url*` / `PinnedTarget` /
//! `resolve_pinned_target*` / `send_pinned_*` copies in
//! `crates/server/src/v1_extra_routes.rs` with
//! `use openproxy_core::ssrf_guard::{…};` (names intentionally
//! match), and apply the same pinned fetch to the remaining
//! layer-1-only probes (`provider_extras_routes` validate,
//! `cli_tools_extra_routes` MCP probe) instead of plain clients.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

/// Blocked (non-global) IP ranges: oracle set (`ssrfGuard.js:31-40`)
/// plus the full IANA special-purpose registries. Anything not
/// globally routable is blocked; only ordinary unicast passes.
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            if v6.is_loopback() || v6.is_unspecified() {
                return true;
            }
            // ff00::/8 multicast, fe80::/10 link-local, fc00::/7
            // unique-local, fec0::/10 site-local (deprecated),
            // 2001:db8::/32 + 3fff::/20 documentation, 100::/64
            // discard-only, 2001:2::/48 benchmarking,
            // 2001:10::/28 + 2001:20::/28 ORCHID, 5f00::/16 SRv6.
            if seg[0] & 0xff00 == 0xff00
                || seg[0] & 0xffc0 == 0xfe80
                || seg[0] & 0xfe00 == 0xfc00
                || seg[0] & 0xffc0 == 0xfec0
                || (seg[0] == 0x2001 && seg[1] == 0x0db8)
                || seg[0] & 0xfff0 == 0x3ff0
                || (seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0)
                || (seg[0] == 0x2001 && seg[1] == 0x0002 && seg[2] == 0)
                || (seg[0] == 0x2001 && seg[1] & 0xfff0 == 0x0010)
                || (seg[0] == 0x2001 && seg[1] & 0xfff0 == 0x0020)
                || seg[0] == 0x5f00
            {
                return true;
            }
            let low = Ipv4Addr::new(
                (seg[6] >> 8) as u8,
                seg[6] as u8,
                (seg[7] >> 8) as u8,
                seg[7] as u8,
            );
            // NAT64 local-use 64:ff9b:1::/48: non-global regardless.
            if seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001 {
                return true;
            }
            let mapped = seg[..5] == [0; 5] && seg[5] == 0xffff;
            let nat64 = seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2..6] == [0; 4];
            let compat = seg[..6] == [0; 6] && !(seg[6] == 0 && seg[7] <= 1);
            if mapped || nat64 || compat {
                return is_blocked_ipv4(low);
            }
            // 6to4 2002::/16 embeds the relay IPv4 in bits 16-48.
            if seg[0] == 0x2002 {
                let embedded = Ipv4Addr::new(
                    (seg[1] >> 8) as u8,
                    seg[1] as u8,
                    (seg[2] >> 8) as u8,
                    seg[2] as u8,
                );
                return is_blocked_ipv4(embedded);
            }
            // Teredo 2001:0000::/32 embeds the server IPv4 in bits
            // 32-64; Teredo itself is a tunnel, never a fetch target.
            seg[0] == 0x2001 && seg[1] == 0
        }
    }
}

fn is_blocked_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 0 // 0.0.0.0/8 "this host" (incl. 0.0.0.0)
        || o[0] == 10
        || (o[0] == 100 && (64..=127).contains(&o[1])) // CGNAT
        || o[0] == 127
        || (o[0] == 169 && o[1] == 254) // link-local / cloud metadata
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24 special
        || (o[0] == 192 && o[1] == 0 && o[2] == 2) // TEST-NET-1
        || (o[0] == 192 && o[1] == 31 && o[2] == 196) // AS112
        || (o[0] == 192 && o[1] == 52 && o[2] == 193) // AMT
        || (o[0] == 192 && o[1] == 88 && o[2] == 99) // 6to4 relay (deprecated)
        || (o[0] == 192 && o[1] == 175 && o[2] == 48) // direct delegation AS112
        || (o[0] == 198 && o[1] == 51 && o[2] == 100) // TEST-NET-2
        || (o[0] == 203 && o[1] == 0 && o[2] == 113) // TEST-NET-3
        || (o[0] == 198 && (18..=19).contains(&o[1])) // benchmarking
        || o[0] >= 224 // multicast 224/4 + reserved 240/4 + broadcast
}

/// Canonical host of an http(s) URL: WHATWG-parsed (exotic IPv4
/// spellings and IDNA already normalized to dotted-quad / punycode
/// by the `url` crate), lowercased, brackets and trailing dots
/// stripped. Rejects non-http(s), hostless, and credentialed URLs.
pub fn canonical_host(target: &str) -> Result<String, String> {
    let parsed = parse_public_url(target)?;
    Ok(host_of(&parsed))
}

fn parse_public_url(target: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(target.trim()).map_err(|_| "Invalid URL format".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("Invalid URL format".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("URL credentials are not allowed".to_string());
    }
    Ok(parsed)
}

fn host_of(parsed: &url::Url) -> String {
    parsed
        .host_str()
        .unwrap_or_default()
        .to_lowercase()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_string()
}

pub fn is_blocked_host(host: &str) -> bool {
    // Normalize here, not only in `canonical_host`: this is a public
    // entry point and other callers hand it raw header/URL hosts.
    // `LOCALHOST.`, `[::1]`, `Metadata.Google.Internal.` must not
    // slip past the string checks by case, brackets, or the
    // semantically-insignificant trailing dot.
    let host = host
        .trim()
        .to_lowercase()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_string();
    let host = host.as_str();
    matches!(
        host,
        "localhost" | "ip6-localhost" | "ip6-loopback" | "metadata.google.internal" | "metadata"
    ) || host.ends_with(".internal")
        || host.ends_with(".local")
        || host.ends_with(".localhost")
        || host.parse::<IpAddr>().is_ok_and(is_blocked_ip)
}

/// `assertPublicUrl` (`ssrfGuard.js:158`): literal host checks only.
pub fn assert_public_url(target: &str) -> Result<(), String> {
    let host = canonical_host(target)?;
    if is_blocked_host(&host) {
        return Err(format!("URL resolves to a non-public address: {host}"));
    }
    Ok(())
}

/// A URL resolved once and validated, ready to connect to exactly
/// the validated IPs. `url` is rewritten to the canonical host so
/// the pin key, `Host` header and TLS SNI/cert name all match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedTarget {
    pub url: String,
    pub host: String,
    pub port: u16,
    pub addrs: Vec<SocketAddr>,
    /// True when the host was an IP literal (URL itself is the pin).
    pub literal_ip: bool,
}

/// Resolve + validate with an injected resolver seam. When
/// `enforce_public`, the literal host and *every* resolved IP must
/// be global — one private address blocks the whole name — and a
/// resolution failure is an error (pinning cannot proceed).
pub async fn resolve_pinned_target_with<F, Fut>(
    target: &str,
    enforce_public: bool,
    resolver: F,
) -> Result<PinnedTarget, String>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<IpAddr>, String>>,
{
    let mut parsed = parse_public_url(target)?;
    let host = host_of(&parsed);
    if enforce_public && is_blocked_host(&host) {
        return Err(format!("URL resolves to a non-public address: {host}"));
    }
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "Invalid URL format".to_string())?;
    // Rewrite the URL host to the canonical form. For IP literals
    // set_host re-brackets IPv6; for names this drops case and the
    // trailing dot so reqwest's resolve override cannot miss.
    if parsed.host_str() != Some(host.as_str()) {
        // IPv6 literals need brackets in set_host.
        let setter = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.clone()
        };
        parsed
            .set_host(Some(&setter))
            .map_err(|_| "Invalid URL format".to_string())?;
    }
    let url = parsed.to_string();
    if let Ok(ip) = host.parse::<IpAddr>() {
        if enforce_public && is_blocked_ip(ip) {
            return Err(format!("URL resolves to a non-public address: {host}"));
        }
        return Ok(PinnedTarget {
            url,
            host,
            port,
            addrs: vec![SocketAddr::new(ip, port)],
            literal_ip: true,
        });
    }
    let ips = resolver(host.clone(), port).await?;
    if ips.is_empty() {
        return Err(format!("DNS resolution returned no addresses for {host}"));
    }
    if enforce_public {
        for ip in &ips {
            if is_blocked_ip(*ip) {
                return Err(format!(
                    "Blocked URL: hostname resolves to an internal host: {host} -> {ip}"
                ));
            }
        }
    }
    let mut addrs: Vec<SocketAddr> = Vec::new();
    for ip in ips {
        let addr = SocketAddr::new(ip, port);
        if !addrs.contains(&addr) {
            addrs.push(addr);
        }
    }
    Ok(PinnedTarget {
        url,
        host,
        port,
        addrs,
        literal_ip: false,
    })
}

/// Default resolver: system DNS (`ToSocketAddrs`, all A/AAAA). The
/// lookup is brief and blocking; async callers with a runtime
/// resolver should inject it via [`resolve_pinned_target_with`]
/// (e.g. `tokio::net::lookup_host` in the server crate).
pub async fn resolve_pinned_target(
    target: &str,
    enforce_public: bool,
) -> Result<PinnedTarget, String> {
    resolve_pinned_target_with(target, enforce_public, |host, port| async move {
        use std::net::ToSocketAddrs as _;
        (host.as_str(), port)
            .to_socket_addrs()
            .map(|it| it.map(|sa| sa.ip()).collect())
            .map_err(|e| format!("DNS resolution failed for {host}: {e}"))
    })
    .await
}

/// One pinned request. `no_proxy`: a proxy would resolve DNS itself
/// and silently defeat the pin. reqwest/hyper use the (canonical)
/// URL host for `Host` and rustls SNI + certificate verification.
pub async fn send_pinned_once(
    target: &PinnedTarget,
    method: &str,
    headers: &[(&str, &str)],
    body: Option<&serde_json::Value>,
    timeout: Duration,
) -> Result<reqwest::Response, String> {
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none());
    if !target.literal_ip {
        builder = builder.resolve_to_addrs(&target.host, &target.addrs);
    }
    let client = builder.build().map_err(|e| e.to_string())?;
    let mut req = if method == "GET" {
        client.get(&target.url)
    } else {
        client.post(&target.url)
    };
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    if let Some(b) = body {
        req = req.json(b);
    }
    req.send().await.map_err(|e| e.to_string())
}

/// Public fetch with per-hop resolve-validate-pin (max 5 redirects,
/// method/body preserved as in oracle `fetchPublic`).
pub async fn send_pinned_public(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&serde_json::Value>,
    timeout: Duration,
) -> Result<reqwest::Response, String> {
    send_pinned_loop(
        method,
        url,
        headers,
        body,
        timeout,
        true,
        true,
        |h, p| async move {
            use std::net::ToSocketAddrs as _;
            (h.as_str(), p)
                .to_socket_addrs()
                .map(|it| it.map(|sa| sa.ip()).collect())
                .map_err(|e| format!("DNS resolution failed for {h}: {e}"))
        },
    )
    .await
}

/// [`send_pinned_public`] with injected resolver + enforcement
/// flags (test seam: local fixture origins cannot be public, so
/// tests relax the first hop while keeping redirect enforcement).
#[allow(clippy::too_many_arguments)]
pub async fn send_pinned_loop<F, Fut>(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&serde_json::Value>,
    timeout: Duration,
    enforce_first: bool,
    enforce_redirects: bool,
    resolver: F,
) -> Result<reqwest::Response, String>
where
    F: Fn(String, u16) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<IpAddr>, String>>,
{
    let mut current = url.to_string();
    // Headers actually sent on this hop. On a cross-host redirect
    // the credential headers are dropped, matching fetch()/undici
    // (which strips Authorization cross-origin): the oracle's
    // fetchPublic inherits that behavior from fetch, while a manual
    // redirect loop re-sending the caller's header list verbatim
    // would leak provider API keys to the redirect target.
    let mut hop_headers: Vec<(&str, &str)> = headers.to_vec();
    let mut prev_host: Option<String> = None;
    for hop in 0..=5 {
        let enforce = if hop == 0 {
            enforce_first
        } else {
            enforce_redirects
        };
        let target = resolve_pinned_target_with(&current, enforce, &resolver).await?;
        if let Some(prev) = &prev_host
            && *prev != target.host
        {
            hop_headers.retain(|(k, _)| {
                !matches!(
                    k.to_ascii_lowercase().as_str(),
                    "authorization" | "cookie" | "x-api-key" | "x-goog-api-key" | "api-key"
                )
            });
        }
        prev_host = Some(target.host.clone());
        let resp = send_pinned_once(&target, method, &hop_headers, body, timeout).await?;
        let location = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        match (resp.status().is_redirection(), location) {
            (true, Some(loc)) => {
                if hop >= 5 {
                    return Err("Blocked URL: too many redirects".to_string());
                }
                current = url::Url::parse(&target.url)
                    .and_then(|base| base.join(&loc))
                    .map_err(|e| e.to_string())?
                    .to_string();
            }
            _ => return Ok(resp),
        }
    }
    Err("Blocked URL: too many redirects".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn blocked_ranges_complete() {
        for s in [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.170",
            "192.0.2.1",
            "192.31.196.1",
            "192.52.193.1",
            "192.88.99.1",
            "192.168.1.1",
            "192.175.48.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fe80::1",
            "fc00::1",
            "fd00::1",
            "fec0::1",
            "ff02::1",
            "2001:db8::1",
            "3fff::1",
            "100::1",
            "2001:2::1",
            "2001:10::1",
            "2001:20::1",
            "5f00::1",
            "2001::1", // Teredo
        ] {
            assert!(is_blocked_ip(ip(s)), "should block {s}");
        }
        for s in [
            "8.8.8.8",
            "1.1.1.1",
            "100.63.255.255",
            "100.128.0.1",
            "172.32.0.1",
            "192.0.1.1",
            "223.255.255.255",
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
        ] {
            assert!(!is_blocked_ip(ip(s)), "should allow {s}");
        }
    }

    #[test]
    fn embedded_ipv4_forms_checked() {
        for s in [
            "::ffff:127.0.0.1",
            "::ffff:7f00:1",
            "::ffff:10.0.0.5",
            "::ffff:0:0",         // mapped 0.0.0.0
            "64:ff9b::a9fe:a9fe", // NAT64 169.254.169.254
            "64:ff9b:1::8.8.8.8", // NAT64 local-use, even public embed
            "::127.0.0.1",        // compatible
            "2002:7f00:1::1",     // 6to4 embedding 127.0.0.1
            "2002:a00:1::1",      // 6to4 embedding 10.0.0.1
        ] {
            assert!(is_blocked_ip(ip(s)), "should block {s}");
        }
        for s in ["::ffff:8.8.8.8", "64:ff9b::808:808", "2002:808:808::1"] {
            assert!(!is_blocked_ip(ip(s)), "should allow {s}");
        }
    }

    #[test]
    fn literal_host_spellings_normalized_and_blocked() {
        for u in [
            "http://127.0.0.1/",
            "http://0x7f.1/",
            "http://2130706433/",
            "http://0177.0.0.1/",
            "http://0.0.0.0/",
            "http://[::]/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[0:0:0:0:0:ffff:7f00:1]/",
            "http://localhost./",
            "http://foo.localhost/",
            "http://metadata.google.internal/",
            "http://printer.local/",
            "https://user:pass@example.com/",
            "file:///etc/passwd",
            "gopher://example.com/",
        ] {
            assert!(assert_public_url(u).is_err(), "should block {u}");
        }
        // Direct callers with un-normalized hosts get the same answer.
        for h in [
            "LOCALHOST.",
            "Metadata.Google.Internal.",
            "[::1]",
            "Printer.LOCAL.",
            "127.0.0.1",
        ] {
            assert!(is_blocked_host(h), "should block host {h}");
        }
        assert!(!is_blocked_host("Example.COM."));
        assert!(assert_public_url("https://Example.COM./path").is_ok());
        assert_eq!(
            canonical_host("https://Example.COM./path").unwrap(),
            "example.com"
        );
    }

    #[tokio::test]
    async fn pinned_target_canonicalizes_url_host() {
        // The pin-key residual: URL host must become the canonical
        // host the resolve override is keyed by.
        let t =
            resolve_pinned_target_with("https://Example.COM./x", true, |host, _port| async move {
                assert_eq!(host, "example.com");
                Ok(vec![ip("93.184.216.34")])
            })
            .await
            .unwrap();
        assert_eq!(t.host, "example.com");
        assert_eq!(t.url, "https://example.com/x");
        assert_eq!(t.addrs.len(), 1);
        // One private address in the answer blocks the whole name.
        let err = resolve_pinned_target_with("https://rebind.example/x", true, |_, _| async {
            Ok(vec![ip("93.184.216.34"), ip("127.0.0.1")])
        })
        .await
        .unwrap_err();
        assert!(err.contains("internal host"), "{err}");
        // Mapped-private DNS answer blocked too.
        assert!(
            resolve_pinned_target_with("https://rebind.example/x", true, |_, _| async {
                Ok(vec![ip("::ffff:169.254.169.254")])
            })
            .await
            .is_err()
        );
        // Empty answer is an error, never a silent unpinned fetch.
        assert!(
            resolve_pinned_target_with("https://empty.example/x", true, |_, _| async {
                Ok(vec![])
            })
            .await
            .is_err()
        );
    }

    /// Local fixture server: replies per path, records Host headers.
    fn fixture() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hosts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = hosts.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let seen = seen.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let host = req
                        .lines()
                        .find(|l| l.to_lowercase().starts_with("host:"))
                        .unwrap_or_default()
                        .to_string();
                    let auth = req
                        .lines()
                        .find(|l| l.to_lowercase().starts_with("authorization:"))
                        .unwrap_or("authorization: <none>")
                        .to_string();
                    seen.lock().unwrap().push(format!("{host} | {auth}"));
                    let resp = if req.contains("/to-private") {
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    } else if req.contains("/to-relative") {
                        "HTTP/1.1 302 Found\r\nLocation: /ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    } else if req.contains("/to-other-host") {
                        format!(
                            "HTTP/1.1 302 Found\r\nLocation: http://other.test:{}/ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            s.local_addr().map(|a| a.port()).unwrap_or(0)
                        )
                    } else if req.contains("/to-mapped") {
                        "HTTP/1.1 302 Found\r\nLocation: http://[::ffff:127.0.0.1]:9/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    } else {
                        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                            .to_string()
                    };
                    let _ = s.write_all(resp.as_bytes());
                });
            }
        });
        (port, hosts)
    }

    #[tokio::test]
    async fn pinned_connect_preserves_host_and_blocks_private_redirects() {
        let (port, hosts) = fixture();
        let resolver = |host: String, _port: u16| async move {
            assert_eq!(host, "example.test");
            Ok(vec![ip("127.0.0.1")])
        };
        // First hop relaxed (fixture is loopback); Host header must
        // be the canonical hostname, proving pin != Host rewrite.
        let resp = send_pinned_loop(
            "GET",
            &format!("http://EXAMPLE.test.:{port}/ok"),
            &[],
            None,
            Duration::from_secs(5),
            false,
            true,
            resolver,
        )
        .await
        .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        assert!(
            hosts.lock().unwrap().iter().any(|h| h
                .to_lowercase()
                .contains(&format!("host: example.test:{port}"))),
            "hosts: {:?}",
            hosts.lock().unwrap()
        );
        // Relative redirect re-pins and succeeds (fixture relaxes
        // redirect enforcement: its origin is loopback, which a
        // public fetch would block on re-resolution — see below).
        let resp = send_pinned_loop(
            "GET",
            &format!("http://example.test:{port}/to-relative"),
            &[],
            None,
            Duration::from_secs(5),
            false,
            false,
            resolver,
        )
        .await
        .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        // Same-host relative redirect under enforcement: DNS
        // re-resolution returning loopback (rebinding) is blocked.
        let err = send_pinned_loop(
            "GET",
            &format!("http://example.test:{port}/to-relative"),
            &[],
            None,
            Duration::from_secs(5),
            false,
            true,
            resolver,
        )
        .await
        .unwrap_err();
        assert!(err.contains("internal host"), "{err}");
        // Cross-host redirect drops credential headers (fetch
        // semantics); same-host hops keep them.
        let resolver2 = |_host: String, _port: u16| async { Ok(vec![ip("127.0.0.1")]) };
        let resp = send_pinned_loop(
            "GET",
            &format!("http://example.test:{port}/to-other-host"),
            &[("authorization", "Bearer fixture-secret")],
            None,
            Duration::from_secs(5),
            false,
            false,
            resolver2,
        )
        .await
        .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let seen = hosts.lock().unwrap().clone();
        assert!(
            seen.iter()
                .any(|h| h.contains("other.test") && h.contains("<none>")),
            "credential header leaked cross-host: {seen:?}"
        );
        assert!(
            seen.iter()
                .any(|h| h.contains("example.test") && h.contains("fixture-secret")),
            "first hop should carry the header: {seen:?}"
        );
        // Redirect to literal private / mapped-private blocked
        // before connecting (enforcement on for hops).
        for path in ["/to-private", "/to-mapped"] {
            let err = send_pinned_loop(
                "GET",
                &format!("http://example.test:{port}{path}"),
                &[],
                None,
                Duration::from_secs(5),
                false,
                true,
                resolver,
            )
            .await
            .unwrap_err();
            assert!(err.contains("non-public"), "{path}: {err}");
        }
    }
}
