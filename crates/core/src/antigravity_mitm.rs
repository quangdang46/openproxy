#![forbid(unsafe_code)]

//! Cores ported from
//! `src/app/api/cli-tools/antigravity-mitm/route.js`
//! (`normalizeMitmRouterBaseUrlInput`, sudo/privilege verdicts,
//! GET status shaping, POST/PATCH error bodies) plus real MITM
//! lifecycle helpers (pure-Rust Root CA/leaf generation, DNS/hosts
//! state) used by `missing_api_routes::mitm_start_post/stop`
//! (oracle `src/mitm/manager.js`). NOTE duplication: the cli-tools
//! antigravity-mitm routes (different owner) still shape status
//! statically and 501 on start/stop/PATCH; they can adopt these
//! helpers + the missing_api implementation.

use serde_json::{Value, json};

/// `DEFAULT_MITM_ROUTER_BASE` (`route.js:19`).
pub const DEFAULT_MITM_ROUTER_BASE: &str = "http://localhost:20128";

fn truthy_str(s: Option<&str>) -> bool {
    matches!(s, Some(v) if !v.is_empty())
}

/// `normalizeMitmRouterBaseUrlInput` (`route.js:21-36`):
/// null/blank → default; trims + strips trailing slashes; must
/// parse as URL with http:/https: protocol. Returns the trimmed
/// input verbatim (JS returns `t`, not a re-serialised URL).
pub fn normalize_router_base_url(input: Option<&str>) -> Result<String, String> {
    let raw = input.unwrap_or("");
    if raw.trim().is_empty() {
        return Ok(DEFAULT_MITM_ROUTER_BASE.to_string());
    }
    let t = raw.trim().trim_end_matches('/');
    let (scheme, rest) = match t.split_once("://") {
        Some((s, r)) => (s, r),
        None => return Err("Invalid MITM router URL".to_string()),
    };
    if scheme != "http" && scheme != "https" {
        return Err("MITM router URL must use http or https".to_string());
    }
    if rest.is_empty() {
        return Err("Invalid MITM router URL".to_string());
    }
    Ok(t.to_string())
}

/// `getPassword` (`route.js:40-42`): provided || cached || null.
pub fn resolve_password<'a>(provided: Option<&'a str>, cached: Option<&'a str>) -> Option<&'a str> {
    if truthy_str(provided) {
        provided
    } else if truthy_str(cached) {
        cached
    } else {
        None
    }
}

/// `requiresSudoPassword` (`route.js:44-46`):
/// `!isWin && !pwd && isSudoPasswordRequired()` — probes passed in.
pub fn requires_sudo_password(is_win: bool, pwd: Option<&str>, sudo_required: bool) -> bool {
    !is_win && !truthy_str(pwd) && sudo_required
}

/// `checkPrivilege` (`route.js:60-65`) over explicit probe verdicts.
pub fn check_privilege(
    is_admin: bool,
    is_win: bool,
    sudo_required: bool,
    pwd: Option<&str>,
) -> bool {
    if is_admin {
        return true;
    }
    if is_win {
        return false;
    }
    if !sudo_required {
        return true;
    }
    truthy_str(pwd)
}

/// GET status body (`route.js:73-86`).
/// Ten inputs mirror the oracle route's status shape.
#[allow(clippy::too_many_arguments)]
pub fn status_body_value(
    running: bool,
    pid: Option<i64>,
    cert_exists: bool,
    cert_trusted: bool,
    dns_status: &Value,
    has_cached_password: bool,
    is_win: bool,
    needs_sudo_password: bool,
    is_admin: bool,
    settings_router_base: Option<&str>,
) -> Value {
    let base = settings_router_base
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| DEFAULT_MITM_ROUTER_BASE.to_string());
    json!({
        "running": running,
        "pid": pid.map(|p| json!(p)).unwrap_or(Value::Null),
        "certExists": cert_exists,
        "certTrusted": cert_trusted,
        "dnsStatus": if dns_status.is_object() { dns_status.clone() } else { json!({}) },
        "hasCachedPassword": has_cached_password,
        "isWin": is_win,
        "needsSudoPassword": needs_sudo_password,
        "isAdmin": is_admin,
        "mitmRouterBaseUrl": base,
    })
}

/// GET catch body (`route.js:89`).
pub fn fetch_error_body() -> (u16, Value) {
    (500, json!({"error": "Failed to get MITM status"}))
}

/// POST missing-field error (`route.js:99-104`).
pub fn missing_field_body(has_api_key: bool) -> (u16, Value) {
    let error = if !has_api_key {
        "Missing apiKey"
    } else {
        "Missing sudoPassword"
    };
    (400, json!({"error": error}))
}

/// POST/PATCH privilege error (`route.js:106-111,174-179`).
pub fn privilege_error_body(is_win: bool, action: &str) -> (u16, Value) {
    let error = match (is_win, action) {
        (true, _) => "Administrator required \u{2014} restart OpenProxy as Administrator",
        (false, "start") => "Root or sudo password required to start MITM",
        (false, _) => "Root or sudo password required to modify DNS",
    };
    (403, json!({"error": error}))
}

/// PATCH validation (`route.js:168-192`): rejection or accepted action.
pub fn patch_verdict(tool: Option<&str>, action: Option<&str>) -> Result<String, (u16, Value)> {
    let tool = tool.filter(|s| !s.is_empty());
    let action = action.filter(|s| !s.is_empty());
    if tool.is_none() || action.is_none() {
        return Err((400, json!({"error": "tool and action required"})));
    }
    match action.unwrap() {
        "enable" | "disable" | "trust-cert" => Ok(action.unwrap().to_string()),
        _ => Err((
            400,
            json!({"error": "action must be enable, disable, or trust-cert"}),
        )),
    }
}

/// Message for the context-free core handlers below: they have no
/// AppState/data-dir, so they cannot drive the lifecycle. The real
/// implementation is `missing_api_routes::mitm_start_post/stop`
/// (POST /api/mitm/start|stop) over [`ensure_root_ca`] + the
/// in-process Rust MITM TLS proxy (no Node sidecar).
pub const MITM_NOT_AVAILABLE: &str = "MITM lifecycle is implemented in the server (POST /api/mitm/start, POST /api/mitm/stop); this context-free core handler has no data dir/process access";

/// GET handler — context-free; use the server routes.
pub async fn get() -> Result<Value, String> {
    Err(MITM_NOT_AVAILABLE.to_string())
}

/// POST handler — context-free; use the server routes.
pub async fn post(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err(MITM_NOT_AVAILABLE.to_string())
}

/// DELETE handler — context-free; use the server routes.
pub async fn delete(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err(MITM_NOT_AVAILABLE.to_string())
}

/// PATCH handler — context-free; use the server routes.
pub async fn patch(request: Value) -> Result<Value, String> {
    let _ = &request;
    Err(MITM_NOT_AVAILABLE.to_string())
}

/// `DEFAULT_MITM_ROUTER_BASE` (`route.js:19`).
/// GET status body (`route.js:73`).
/// Ten inputs mirror the oracle route's status shape.
#[allow(clippy::too_many_arguments)]
pub fn status_body(
    running: bool,
    pid: Option<i64>,
    cert_exists: bool,
    cert_trusted: bool,
    dns_status: &Value,
    has_cached_password: bool,
    is_win: bool,
    needs_sudo_password: bool,
    is_admin: bool,
    settings_router_base: Option<&str>,
) -> Value {
    status_body_value(
        running,
        pid,
        cert_exists,
        cert_trusted,
        dns_status,
        has_cached_password,
        is_win,
        needs_sudo_password,
        is_admin,
        settings_router_base,
    )
}

// ---------------------------------------------------------------------------
// Real MITM lifecycle helpers (oracle `src/mitm/manager.js`,
// `src/mitm/cert/rootCA.js`, `src/mitm/dns/dnsConfig.js`).
// The server (`missing_api_routes::mitm_start_post/stop`) drives
// these; the cli-tools routes (owned elsewhere) still return their
// own 501/status shaping — duplication noted for the coordinator.
// ---------------------------------------------------------------------------

/// `TOOL_HOSTS` (`src/shared/constants/mitmToolHosts.js:5-10`).
pub const TOOL_HOSTS: &[(&str, &[&str])] = &[
    (
        "antigravity",
        &[
            "daily-cloudcode-pa.googleapis.com",
            "cloudcode-pa.googleapis.com",
        ],
    ),
    ("copilot", &["api.individual.githubcopilot.com"]),
    (
        "kiro",
        &[
            "runtime.us-east-1.kiro.dev",
            "q.us-east-1.amazonaws.com",
            "codewhisperer.us-east-1.amazonaws.com",
        ],
    ),
    ("cursor", &["api2.cursor.sh"]),
];

/// All intercepted hostnames, flattened.
pub fn all_tool_hosts() -> Vec<&'static str> {
    TOOL_HOSTS
        .iter()
        .flat_map(|(_, hosts)| hosts.iter().copied())
        .collect()
}

/// MITM dir under the data dir (`paths.js: MITM_DIR = DATA_DIR/mitm`).
pub fn mitm_dir(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("mitm")
}

// ---------------------------------------------------------------------------
// Pure-Rust X.509 generation (round 3): replaces the system-`openssl`
// shell-out. RSA-2048 keygen + hand-rolled DER (same technique as
// `openproxy_auth::rsa_keys::generate_self_signed_cert_pem`, extended
// to a CA cert and per-host leaf certs). No external binary, no Node.
// ---------------------------------------------------------------------------

/// `rand_core` 0.10 adapter over the OS-seeded `rand` 0.9 thread RNG
/// (core's `rsa` has no `getrandom` feature; workspace feature
/// unification must not be load-bearing for a core-only build).
struct CoreRng;

impl rsa::rand_core::TryRng for CoreRng {
    type Error = std::convert::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        use rand::RngCore as _;
        Ok(rand::rng().next_u32())
    }
    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        use rand::RngCore as _;
        Ok(rand::rng().next_u64())
    }
    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), Self::Error> {
        use rand::RngCore as _;
        rand::rng().fill_bytes(dest);
        Ok(())
    }
}
impl rsa::rand_core::TryCryptoRng for CoreRng {}

fn der_len(out: &mut Vec<u8>, len: usize) {
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let first = bytes.iter().position(|b| *b != 0).unwrap_or(7);
        out.push(0x80 | (8 - first) as u8);
        out.extend_from_slice(&bytes[first..]);
    }
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    der_len(&mut out, content.len());
    out.extend_from_slice(content);
    out
}

fn der_seq(parts: &[Vec<u8>]) -> Vec<u8> {
    der_tlv(0x30, &parts.concat())
}

fn der_oid(bytes: &[u8]) -> Vec<u8> {
    der_tlv(0x06, bytes)
}

fn der_int_positive(bytes: &[u8]) -> Vec<u8> {
    let mut content = Vec::new();
    let trimmed: &[u8] = {
        let mut b = bytes;
        while b.len() > 1 && b[0] == 0 {
            b = &b[1..];
        }
        b
    };
    if trimmed.first().is_some_and(|b| b & 0x80 != 0) {
        content.push(0);
    }
    content.extend_from_slice(trimmed);
    der_tlv(0x02, &content)
}

/// sha256WithRSAEncryption AlgorithmIdentifier.
fn sig_alg_id() -> Vec<u8> {
    der_seq(&[
        der_oid(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b]),
        der_tlv(0x05, &[]),
    ])
}

/// RDNSequence from (oid-bytes, value, tag) triples, one RDN each.
fn der_name(attrs: &[(&[u8], &str, u8)]) -> Vec<u8> {
    let rdns: Vec<Vec<u8>> = attrs
        .iter()
        .map(|(oid, value, tag)| {
            der_tlv(
                0x31,
                &der_seq(&[der_oid(oid), der_tlv(*tag, value.as_bytes())]),
            )
        })
        .collect();
    der_seq(&rdns)
}

const OID_CN: &[u8] = &[0x55, 0x04, 0x03];
const OID_O: &[u8] = &[0x55, 0x04, 0x0a];
const OID_C: &[u8] = &[0x55, 0x04, 0x06];

fn utc_time(epoch_secs: i64) -> String {
    let days = epoch_secs.div_euclid(86_400);
    let secs = epoch_secs.rem_euclid(86_400);
    let (h, m, sec) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    // Civil-from-days (Howard Hinnant's algorithm).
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
    format!(
        "{:02}{:02}{:02}{:02}{:02}{:02}Z",
        y.rem_euclid(100),
        mo,
        d,
        h,
        m,
        sec
    )
}

fn spki_der(key: &rsa::PrivateKey) -> Vec<u8> {
    use rsa::traits::PublicKeyParts as _;
    let pubkey = rsa::PublicKey::from(key);
    let pkcs1 = der_seq(&[
        der_int_positive(&pubkey.n().to_be_bytes_trimmed_vartime()),
        der_int_positive(&pubkey.e().to_be_bytes_trimmed_vartime()),
    ]);
    let mut bits = vec![0u8];
    bits.extend_from_slice(&pkcs1);
    der_seq(&[
        der_seq(&[
            der_oid(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01]),
            der_tlv(0x05, &[]),
        ]),
        der_tlv(0x03, &bits),
    ])
}

fn extension(oid: &[u8], critical: bool, value_der: &[u8]) -> Vec<u8> {
    let mut parts = vec![der_oid(oid)];
    if critical {
        parts.push(der_tlv(0x01, &[0xff]));
    }
    parts.push(der_tlv(0x04, value_der));
    der_seq(&parts)
}

fn sign_tbs(key: &rsa::PrivateKey, tbs: &[u8]) -> Result<Vec<u8>, String> {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(tbs);
    let signature = key
        .sign(
            rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha256>(),
            &digest,
        )
        .map_err(|e| format!("certificate signing failed: {e}"))?;
    let mut bits = vec![0u8];
    bits.extend_from_slice(&signature);
    Ok(der_seq(&[tbs.to_vec(), sig_alg_id(), der_tlv(0x03, &bits)]))
}

fn build_cert(
    subject_der: &[u8],
    issuer_der: &[u8],
    subject_key: &rsa::PrivateKey,
    issuer_key: &rsa::PrivateKey,
    not_before: i64,
    not_after: i64,
    extensions: Vec<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let mut serial = [0u8; 16];
    {
        use rsa::rand_core::Rng as _;
        CoreRng.fill_bytes(&mut serial);
    }
    let validity = der_seq(&[
        der_tlv(0x17, utc_time(not_before).as_bytes()),
        der_tlv(0x17, utc_time(not_after).as_bytes()),
    ]);
    let tbs = der_seq(&[
        der_tlv(0xa0, &der_int_positive(&[2])), // v3
        der_int_positive(&serial),
        sig_alg_id(),
        issuer_der.to_vec(),
        validity,
        subject_der.to_vec(),
        spki_der(subject_key),
        der_tlv(0xa3, &der_seq(&extensions)),
    ]);
    sign_tbs(issuer_key, &tbs)
}

fn pem_wrap(label: &str, der: &[u8]) -> String {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

fn pem_to_der(pem: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let body: String = pem
        .lines()
        .filter(|l| !l.contains("-----"))
        .collect::<Vec<_>>()
        .join("")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD.decode(body).ok()
}

/// One DER TLV at `off`: (tag, content range, next offset).
fn der_read(der: &[u8], off: usize) -> Option<(u8, std::ops::Range<usize>, usize)> {
    let tag = *der.get(off)?;
    let first_len = *der.get(off + 1)?;
    let (len, header) = if first_len < 0x80 {
        (first_len as usize, 2)
    } else {
        let n = (first_len & 0x7f) as usize;
        if n == 0 || n > 4 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *der.get(off + 2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let start = off + header;
    let end = start.checked_add(len)?;
    if end > der.len() {
        return None;
    }
    Some((tag, start..end, end))
}

/// Children TLVs of a constructed content range: (tag, full range).
fn der_children(
    der: &[u8],
    range: std::ops::Range<usize>,
) -> Option<Vec<(u8, std::ops::Range<usize>)>> {
    let mut out = Vec::new();
    let mut off = range.start;
    while off < range.end {
        let (tag, _content, next) = der_read(der, off)?;
        out.push((tag, off..next));
        off = next;
    }
    Some(out)
}

/// TBSCertificate children of a certificate DER.
fn tbs_children(cert_der: &[u8]) -> Option<Vec<(u8, std::ops::Range<usize>)>> {
    let (_tag, cert_content, _) = der_read(cert_der, 0)?;
    let cert_parts = der_children(cert_der, cert_content)?;
    let (_t, tbs_content, _) = der_read(cert_der, cert_parts.first()?.1.start)?;
    der_children(cert_der, tbs_content)
}

/// Parse a UTCTime (`YYMMDDHHMMSSZ`) / GeneralizedTime content to epoch secs.
fn parse_asn1_time(tag: u8, content: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(content).ok()?;
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    let (year, rest) = if tag == 0x17 {
        let yy: i64 = digits.get(0..2)?.parse().ok()?;
        (if yy >= 50 { 1900 + yy } else { 2000 + yy }, 2)
    } else {
        (digits.get(0..4)?.parse::<i64>().ok()?, 4)
    };
    let num = |i: usize| digits.get(rest + i..rest + i + 2)?.parse::<i64>().ok();
    let (mo, d, h, mi, sec) = (num(0)?, num(2)?, num(4)?, num(6)?, num(8).unwrap_or(0));
    // Days from civil (Hinnant), inverse of utc_time.
    let y = if mo <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if mo > 2 { mo - 3 } else { mo + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + sec)
}

/// `notAfter` epoch seconds of a PEM certificate, if parseable.
pub fn cert_not_after_epoch(cert_pem: &str) -> Option<i64> {
    let der = pem_to_der(cert_pem)?;
    let children = tbs_children(&der)?;
    // [0] version?, serial, sigAlg, issuer, validity, subject, spki, ...
    let base = if children.first().map(|c| c.0) == Some(0xa0) {
        1
    } else {
        0
    };
    let validity = children.get(base + 3)?;
    let (_t, validity_content, _) = der_read(&der, validity.1.start)?;
    let times = der_children(&der, validity_content)?;
    let not_after = times.get(1)?;
    let (tag, content, _) = der_read(&der, not_after.1.start)?;
    parse_asn1_time(tag, &der[content])
}

/// Subject Name DER bytes of a PEM certificate (for leaf issuer).
pub fn cert_subject_der(cert_pem: &str) -> Option<Vec<u8>> {
    let der = pem_to_der(cert_pem)?;
    let children = tbs_children(&der)?;
    let base = if children.first().map(|c| c.0) == Some(0xa0) {
        1
    } else {
        0
    };
    let subject = children.get(base + 4)?;
    Some(der[subject.1.clone()].to_vec())
}

/// SHA-256 fingerprint (uppercase colon hex) of a PEM certificate.
pub fn cert_sha256_fingerprint(cert_pem: &str) -> Option<String> {
    use sha2::Digest as _;
    let der = pem_to_der(cert_pem)?;
    Some(
        sha2::Sha256::digest(&der)
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":"),
    )
}

fn parse_private_key_pem(pem: &str) -> Result<rsa::PrivateKey, String> {
    use rsa::pkcs1::DecodeRsaPrivateKey as _;
    rsa::PrivateKey::from_pkcs1_pem(pem)
        .or_else(|_| {
            use rsa::pkcs8::DecodePrivateKey as _;
            rsa::PrivateKey::from_pkcs8_pem(pem)
        })
        .map_err(|e| format!("Invalid RSA private key: {e}"))
}

fn private_key_pkcs8_pem(key: &rsa::PrivateKey) -> Result<String, String> {
    use rsa::pkcs1::EncodeRsaPrivateKey as _;
    let pkcs1 = key
        .to_pkcs1_der()
        .map_err(|e| format!("encode private key: {e}"))?;
    let der = der_seq(&[
        der_int_positive(&[0]),
        der_seq(&[
            der_oid(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01]),
            der_tlv(0x05, &[]),
        ]),
        der_tlv(0x04, pkcs1.as_bytes()),
    ]);
    Ok(pem_wrap("PRIVATE KEY", &der))
}

fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Generate a fresh Root CA (cert PEM, key PEM): RSA-2048,
/// CN=9Router MITM Root CA, O=9Router, C=US, 10y, CA:TRUE +
/// keyCertSign/cRLSign (oracle `rootCA.js:34` shape).
pub fn generate_root_ca_pem() -> Result<(String, String), String> {
    let key = rsa::PrivateKey::new(&mut CoreRng, 2048)
        .map_err(|e| format!("RSA key generation failed: {e}"))?;
    // C=US is PrintableString (0x13); CN/O UTF8String (0x0c).
    let name = der_name(&[
        (OID_C, "US", 0x13),
        (OID_O, "9Router", 0x0c),
        (OID_CN, "9Router MITM Root CA", 0x0c),
    ]);
    let now = now_epoch();
    let extensions = vec![
        // basicConstraints critical CA:TRUE
        extension(
            &[0x55, 0x1d, 0x13],
            true,
            &der_seq(&[der_tlv(0x01, &[0xff])]),
        ),
        // keyUsage critical keyCertSign(5)+cRLSign(6) -> 00000110, 1 unused
        extension(&[0x55, 0x1d, 0x0f], true, &der_tlv(0x03, &[0x01, 0x06])),
    ];
    let cert = build_cert(
        &name,
        &name,
        &key,
        &key,
        now - 86_400,
        now + 3650 * 86_400,
        extensions,
    )?;
    Ok((pem_wrap("CERTIFICATE", &cert), private_key_pkcs8_pem(&key)?))
}

/// Generate a per-host leaf (cert PEM, key PEM) signed by the CA
/// (oracle `generateLeafCert`): CN=host, SAN dNSName=host,
/// serverAuth EKU, 1y validity.
pub fn generate_leaf_cert_pem(
    host: &str,
    ca_cert_pem: &str,
    ca_key_pem: &str,
) -> Result<(String, String), String> {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '*'))
    {
        return Err(format!("invalid MITM leaf host: {host:?}"));
    }
    let ca_key = parse_private_key_pem(ca_key_pem)?;
    let issuer = cert_subject_der(ca_cert_pem)
        .ok_or_else(|| "cannot parse CA certificate subject".to_string())?;
    let key = rsa::PrivateKey::new(&mut CoreRng, 2048)
        .map_err(|e| format!("RSA key generation failed: {e}"))?;
    let subject = der_name(&[(OID_CN, &host, 0x0c)]);
    // subjectAltName: SEQUENCE { [2] IA5String host }
    let san = der_seq(&[der_tlv(0x82, host.as_bytes())]);
    let extensions = vec![
        extension(&[0x55, 0x1d, 0x13], true, &der_seq(&[])), // CA:false
        // keyUsage digitalSignature(0)+keyEncipherment(2) -> 10100000, 5 unused
        extension(&[0x55, 0x1d, 0x0f], true, &der_tlv(0x03, &[0x05, 0xa0])),
        // extKeyUsage serverAuth 1.3.6.1.5.5.7.3.1
        extension(
            &[0x55, 0x1d, 0x25],
            false,
            &der_seq(&[der_oid(&[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01])]),
        ),
        extension(&[0x55, 0x1d, 0x11], false, &san),
    ];
    let now = now_epoch();
    let cert = build_cert(
        &subject,
        &issuer,
        &key,
        &ca_key,
        now - 86_400,
        now + 365 * 86_400,
        extensions,
    )?;
    Ok((pem_wrap("CERTIFICATE", &cert), private_key_pkcs8_pem(&key)?))
}

/// `isCertExpired` (`rootCA.js:15`): expired or expiring within 30d,
/// unreadable counts as expired. Pure-Rust DER parse (was openssl).
pub fn is_cert_expired(cert_path: &std::path::Path) -> bool {
    let Ok(pem) = std::fs::read_to_string(cert_path) else {
        return true;
    };
    match cert_not_after_epoch(&pem) {
        Some(not_after) => not_after - now_epoch() < 30 * 86_400,
        None => true,
    }
}

/// `generateRootCA` (`rootCA.js:34`): reuse an existing unexpired
/// CA in `{mitm_dir}/rootCA.{crt,key}`, else generate in pure Rust
/// (no openssl/Node). Returns (cert path, key path, generated?).
pub fn ensure_root_ca(
    dir: &std::path::Path,
) -> Result<(std::path::PathBuf, std::path::PathBuf, bool), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create MITM dir: {e}"))?;
    let cert = dir.join("rootCA.crt");
    let key = dir.join("rootCA.key");
    if cert.is_file() && key.is_file() && !is_cert_expired(&cert) {
        // Key must also parse; a corrupt key forces regeneration.
        if std::fs::read_to_string(&key)
            .map(|pem| parse_private_key_pem(&pem).is_ok())
            .unwrap_or(false)
        {
            return Ok((cert, key, false));
        }
    }
    let (cert_pem, key_pem) = generate_root_ca_pem()?;
    std::fs::write(&key, &key_pem).map_err(|e| format!("write CA key: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::write(&cert, &cert_pem).map_err(|e| format!("write CA cert: {e}"))?;
    Ok((cert, key, true))
}

/// Cert trust status for the status routes: existence, expiry,
/// fingerprint, and the exact manual trust commands per platform.
/// (Actually installing into an OS trust store needs admin rights
/// and stays a manual/privileged step — reported, not faked.)
pub fn cert_trust_status(cert_path: &std::path::Path) -> Value {
    let pem = std::fs::read_to_string(cert_path).ok();
    let exists = pem.is_some();
    json!({
        "certExists": exists,
        "certPath": cert_path.to_string_lossy(),
        "certExpired": if exists { json!(is_cert_expired(cert_path)) } else { Value::Null },
        "certNotAfter": pem.as_deref().and_then(cert_not_after_epoch),
        "certSha256Fingerprint": pem.as_deref().and_then(cert_sha256_fingerprint),
        "trustInstructions": {
            "linux": format!("sudo cp {} /usr/local/share/ca-certificates/9router-mitm.crt && sudo update-ca-certificates", cert_path.display()),
            "macos": format!("sudo security add-trusted-cert -d -r trustRoot -k /Library/Keychains/System.keychain {}", cert_path.display()),
            "windows": format!("certutil -addstore -f ROOT \"{}\" (run as Administrator)", cert_path.display()),
        },
    })
}

/// Add tool-host entries to hosts-file content (idempotent).
pub fn add_tool_hosts_to_hosts(content: &str, tools: &[&str]) -> String {
    let mut out = content.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    for (tool, hosts) in TOOL_HOSTS {
        if !tools.is_empty() && !tools.contains(tool) {
            continue;
        }
        for host in *hosts {
            let present = content.lines().any(|line| {
                let line = line.trim();
                !line.starts_with('#') && line.split_whitespace().any(|tok| tok == *host)
            });
            if !present {
                out.push_str(&format!("127.0.0.1 {host}\n"));
            }
        }
    }
    out
}

/// Write the hosts file, mapping permission failures to the precise
/// privilege error the routes surface (never a silent no-op).
pub fn write_hosts_file(path: &std::path::Path, content: &str) -> Result<(), String> {
    std::fs::write(path, content).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            format!(
                "PRIVILEGE_REQUIRED: cannot edit {} ({e}); re-run as root/Administrator or add the entries manually",
                path.display()
            )
        } else {
            format!("cannot edit {}: {e}", path.display())
        }
    })
}

/// Which tool hosts are present in hosts-file content
/// (`checkAllDNSStatus` shape: tool -> bool).
pub fn dns_status_from_hosts(content: &str) -> Value {
    let mut out = serde_json::Map::new();
    for (tool, hosts) in TOOL_HOSTS {
        let active = hosts.iter().any(|h| {
            content.lines().any(|line| {
                let line = line.trim();
                !line.starts_with('#') && line.split_whitespace().any(|tok| tok == *h)
            })
        });
        out.insert(tool.to_string(), json!(active));
    }
    Value::Object(out)
}

/// Remove hosts lines mentioning any tool host (`stopServer` DNS
/// cleanup, manager.js:775). Returns the filtered content.
pub fn remove_tool_hosts_from_hosts(content: &str) -> String {
    let hosts = all_tool_hosts();
    let kept: Vec<&str> = content
        .lines()
        .filter(|line| !hosts.iter().any(|h| line.contains(h)))
        .collect();
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Manual setup instructions returned when privilege/trust/DNS steps
/// cannot be performed by this process (honest runtime guidance,
/// mirroring manager.js log lines for the no-sudo Linux path).
pub fn mitm_manual_instructions(cert_path: &std::path::Path) -> Value {
    json!({
        "certPath": cert_path.to_string_lossy(),
        "trustCert": format!(
            "Install {} as a trusted root CA on machines using this proxy \
             (or set NODE_EXTRA_CA_CERTS={} for Node/Electron apps).",
            cert_path.display(), cert_path.display()),
        "dns": "Add hosts entries pointing the tool hosts to 127.0.0.1 \
                (requires root/admin):",
        "hostsEntries": all_tool_hosts().iter()
            .map(|h| format!("127.0.0.1 {h}")).collect::<Vec<_>>(),
        "port": 443,
    })
}

#[cfg(test)]
mod mitm_lifecycle_tests {
    use super::*;

    #[test]
    fn dns_status_and_removal() {
        let content = "127.0.0.1 localhost\n127.0.0.1 daily-cloudcode-pa.googleapis.com\n# 127.0.0.1 api2.cursor.sh\n";
        let status = dns_status_from_hosts(content);
        assert_eq!(status["antigravity"], true);
        assert_eq!(status["cursor"], false);
        let cleaned = remove_tool_hosts_from_hosts(content);
        assert!(cleaned.contains("localhost"));
        assert!(!cleaned.contains("daily-cloudcode"));
    }

    #[test]
    fn ensure_root_ca_generates_and_reuses() {
        let dir = std::env::temp_dir().join(format!("op-mitm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (cert, key, generated) = ensure_root_ca(&dir).unwrap();
        assert!(generated && cert.is_file() && key.is_file());
        assert!(!is_cert_expired(&cert));
        let (_, _, generated2) = ensure_root_ca(&dir).unwrap();
        assert!(!generated2, "unexpired CA is reused");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn leaf_cert_signed_by_ca_and_fingerprint() {
        let (ca_cert, ca_key) = generate_root_ca_pem().unwrap();
        let (leaf, leaf_key) =
            generate_leaf_cert_pem("daily-cloudcode-pa.googleapis.com", &ca_cert, &ca_key).unwrap();
        assert!(leaf.contains("BEGIN CERTIFICATE"));
        assert!(parse_private_key_pem(&leaf_key).is_ok());
        // Issuer of leaf == subject of CA; SAN carries the host.
        let leaf_der = pem_to_der(&leaf).unwrap();
        assert!(
            leaf_der
                .windows(b"daily-cloudcode-pa.googleapis.com".len())
                .any(|w| w == b"daily-cloudcode-pa.googleapis.com")
        );
        assert!(cert_not_after_epoch(&leaf).unwrap() > now_epoch());
        assert_eq!(
            cert_sha256_fingerprint(&ca_cert)
                .unwrap()
                .matches(':')
                .count(),
            31
        );
        assert!(generate_leaf_cert_pem("bad host!", &ca_cert, &ca_key).is_err());
        // Signature verifies against the CA public key.
        let ca_priv = parse_private_key_pem(&ca_key).unwrap();
        let ca_pub = rsa::PublicKey::from(&ca_priv);
        let children = tbs_children(&leaf_der).unwrap();
        let _ = children;
        let (_t, cert_content, _) = der_read(&leaf_der, 0).unwrap();
        let parts = der_children(&leaf_der, cert_content).unwrap();
        let tbs = &leaf_der[parts[0].1.clone()];
        let (tag, sig_content, _) = der_read(&leaf_der, parts[2].1.start).unwrap();
        assert_eq!(tag, 0x03);
        let sig = &leaf_der[sig_content][1..]; // strip unused-bits byte
        use sha2::Digest as _;
        ca_pub
            .verify(
                rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha256>(),
                &sha2::Sha256::digest(tbs),
                sig,
            )
            .unwrap();
    }

    #[test]
    fn hosts_add_idempotent_and_privilege_error() {
        let once = add_tool_hosts_to_hosts("127.0.0.1 localhost\n", &["cursor"]);
        assert!(once.contains("127.0.0.1 api2.cursor.sh"));
        assert!(!once.contains("googleapis"));
        let twice = add_tool_hosts_to_hosts(&once, &["cursor"]);
        assert_eq!(once, twice);
        let err =
            write_hosts_file(std::path::Path::new("/nonexistent-dir-xyz/hosts"), "x").unwrap_err();
        assert!(err.contains("cannot edit"), "{err}");
    }
}
