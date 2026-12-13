//! Pure helpers ported from `src/mitm/cert/install.js`
//! (`LINUX_CERT_PATHS` table, the `getLinuxCertConfig` selection
//! rule, `getCertFingerprint`'s PEM→DER→SHA1 formatting);
//! cert generation/install IO stays JS.

use serde_json::{Value, json};
use sha1::{Digest, Sha1};

/// `LINUX_CERT_PATHS` (`install.js:11`).
pub const LINUX_CERT_PATHS: &[(&str, &str)] = &[
    ("/usr/local/share/ca-certificates", "update-ca-certificates"),
    (
        "/etc/ca-certificates/trust-source/anchors",
        "update-ca-trust",
    ),
    ("/etc/pki/ca-trust/source/anchors", "update-ca-trust"),
    ("/etc/pki/trust/anchors", "update-ca-certificates"),
];

/// `ROOT_CA_CN` (`install.js:30`).
pub const ROOT_CA_CN: &str = "9Router MITM Root CA";

/// `getLinuxCertConfig` selection (`install.js:21`): first config
/// whose `dir` exists, else the Debian default (`[0]`). Existence
/// is probed by the caller (fs IO stays JS).
pub fn linux_cert_config(existing_dirs: &[&str]) -> Value {
    for (dir, cmd) in LINUX_CERT_PATHS {
        if existing_dirs.contains(dir) {
            return json!({"dir": dir, "cmd": cmd});
        }
    }
    json!({"dir": LINUX_CERT_PATHS[0].0, "cmd": LINUX_CERT_PATHS[0].1})
}

/// `getCertFingerprint` formatting (`install.js:33`): strip PEM
/// armour and whitespace, base64-decode, SHA1, uppercase hex
/// grouped in byte pairs joined by `:`.
pub fn cert_fingerprint_from_pem(pem: &str) -> String {
    let mut body = String::new();
    let mut rest = pem;
    loop {
        match rest.find("-----") {
            Some(start) => match rest[start + 5..].find("-----") {
                Some(off) => {
                    let end = off + 5;
                    body.push_str(&rest[..start]);
                    rest = &rest[start + end + 5..];
                }
                None => {
                    body.push_str(&rest[..start]);
                    break;
                }
            },
            None => {
                body.push_str(rest);
                break;
            }
        }
    }
    let b64: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let der = base64_decode(&b64);
    let digest = Sha1::digest(&der);
    digest
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Minimal standard-base64 decoder (Buffer.from(x, "base64")
/// semantics: invalid chars skipped, padding optional).
fn base64_decode(s: &str) -> Vec<u8> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let vals: Vec<u32> = s.bytes().filter_map(val).collect();
    let mut out = Vec::with_capacity(vals.len() * 3 / 4);
    for chunk in vals.chunks(4) {
        let mut acc: u32 = 0;
        for (i, v) in chunk.iter().enumerate() {
            acc |= v << (18 - 6 * i);
        }
        match chunk.len() {
            4 => out.extend_from_slice(&acc.to_be_bytes()[1..]),
            3 => out.extend_from_slice(&acc.to_be_bytes()[1..3]),
            2 => out.push((acc >> 16) as u8),
            _ => {}
        }
    }
    out
}
