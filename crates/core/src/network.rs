#![forbid(unsafe_code)]

//! Network helpers — Netlify relay bundle/digest functions and hashes.
//!
//! Real-Rust port of `src/lib/network/netlifyRelay.js`
//! (`sha1Hex`:98, `sha256Hex`:102, `crc32`:119,
//! `buildRelayFunctionZip`:176, `buildIndexFile`:182,
//! `buildRelayUrl`:187, `netlifyHeaders`:191), migrated off the
//! `testProxyUrl`, `resolveConnectionProxyConfig`, `pollDeployReady`,
//! `applyOutboundProxyEnv`, `ensureOutboundProxyInitialized` stay
//! JS-side (DB/env/fetch/timer boundaries — see `port.rs` `not-wired`).
//!
//! API boundary: byte inputs are `&[u8]`; string inputs in JS are
//! UTF-8-encoded before hashing (`crypto` `update(string)` default
//! utf8) — callers pass `s.as_bytes()`. `build_relay_url` and
//! `netlify_headers` take the already-`ToString`'d value as `&str`.
//!
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **`crc32` over JS strings.** The JS original iterates
//!   `bytes[i]` and `ToInt32`s each element — for a *string* argument
//!   each char contributes its decimal digit value (non-digits → 0),
//!   NOT its byte value. The typed `crc32(&[u8])` is the byte-wise
//!   CRC-32 (IEEE) and matches the JS result for `Uint8Array`/`Buffer`/
//!   number-array inputs of byte values. String callers must hash
//!   `s.as_bytes()` knowingly.
//! - **Non-byte JS inputs** to the hash functions (numbers, booleans,
//!   plain objects, null/undefined → Node TypeError) are
//!   unrepresentable in `&[u8]`.
//! - **`build_relay_url` truthiness.** JS gates on `siteUrl || ""` —
//!   `0`/`false`/`null`/`undefined`/`""` all yield the bare function
//!   path. `&str` covers only the string cases; `""` maps to the
//!   falsy branch, every non-empty string is truthy (including `"0"`).
//! - **`netlify_headers` token coercion** (`ToString`) is the
//!   caller's job; `&str` is the result.
//! - **Wire markers** (`$bytes`, `$buffer`, `$utf16`, …) are
//!   unrepresentable.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! JS→Rust transition. Slated for deletion — see `Cargo.toml`.

use sha2::{Digest, Sha256};
use std::sync::LazyLock;

const NETLIFY_RELAY_FUNCTION_CODE: &str = "exports.handler = async (event) => {\n  const headers = {};\n  for (const [k, v] of Object.entries(event.headers || {})) {\n    headers[k.toLowerCase()] = v;\n  }\n\n  const target = headers[\"x-relay-target\"];\n  const relayPath = headers[\"x-relay-path\"] || \"/\";\n\n  if (!target) {\n    return {\n      statusCode: 400,\n      headers: { \"content-type\": \"application/json\" },\n      body: JSON.stringify({ error: \"Missing x-relay-target header\" }),\n    };\n  }\n\n  const targetUrl = target.replace(/\\/$/, \"\") + relayPath;\n  const forwardHeaders = { ...event.headers };\n  for (const k of Object.keys(forwardHeaders)) {\n    const lower = k.toLowerCase();\n    if (lower === \"x-relay-target\" || lower === \"x-relay-path\" || lower === \"host\") {\n      delete forwardHeaders[k];\n    }\n  }\n\n  try {\n    const upstream = await fetch(targetUrl, {\n      method: event.httpMethod,\n      headers: forwardHeaders,\n      body: event.httpMethod !== \"GET\" && event.httpMethod !== \"HEAD\" && event.body\n        ? event.isBase64Encoded\n          ? Buffer.from(event.body, \"base64\")\n          : event.body\n        : undefined,\n    });\n    // Lambda response body must be a string: returning the stream object\n    // fails with cannot-unmarshal-object-into-Go-struct-field (live 502).\n    // So buffer here: text for API payloads (JSON/SSE), base64 for binary.\n    // Tradeoff vs the other relays: SSE arrives buffered, stays valid SSE.\n    const responseHeaders = {};\n    upstream.headers.forEach((value, key) => {\n      responseHeaders[key] = value;\n    });\n    const contentType = upstream.headers.get(\"content-type\") || \"\";\n    const isText = new RegExp(\"^(text/|[^;]*json|[^;]*event-stream|[^;]*javascript|[^;]*xml|[^;]*urlencoded)\", \"i\").test(contentType);\n    const rawBody = await upstream.arrayBuffer();\n    const responseBody = isText\n      ? Buffer.from(rawBody).toString(\"utf8\")\n      : Buffer.from(rawBody).toString(\"base64\");\n    return {\n      statusCode: upstream.status,\n      headers: responseHeaders,\n      body: responseBody,\n      isBase64Encoded: !isText,\n    };\n  } catch (error) {\n    return {\n      statusCode: 502,\n      headers: { \"content-type\": \"application/json\" },\n      body: JSON.stringify({ error: error.message || \"Relay fetch failed\" }),\n    };\n  }\n};\n";
const NETLIFY_INDEX_HTML: &str = "<!doctype html>\n<html><head><meta charset=\"utf-8\"><title>9Router Relay</title></head>\n<body><p>9Router relay function lives at <code>/.netlify/functions/relay</code>.</p></body></html>\n";
const NETLIFY_FUNCTION_NAME: &str = "relay";
const NETLIFY_FUNCTION_PATH: &str = "/.netlify/functions/relay";

static CRC32_TABLE: LazyLock<[u32; 256]> = LazyLock::new(|| {
    let mut t = [0u32; 256];
    for (i, slot) in t.iter_mut().enumerate() {
        let mut v = i as u32;
        for _ in 0..8 {
            v = (v >> 1) ^ if v & 1 != 0 { 0xedb8_8320 } else { 0 };
        }
        *slot = v;
    }
    t
});

fn crc32_step(crc: u32, v: u32) -> u32 {
    CRC32_TABLE[((crc ^ v) & 0xff) as usize] ^ (crc >> 8)
}

fn crc32_bytes(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc = crc32_step(crc, b as u32);
    }
    crc ^ 0xffff_ffff
}

fn sha1_bytes(data: &[u8]) -> [u8; 20] {
    // SHA-1 (FIPS 180-4) — `crypto.createHash("sha1")`.
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn sha256_hex_bytes(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex_lower(&h.finalize())
}

fn build_stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    let mut offset: u32 = 0;
    for (name, content) in files {
        let name_bytes = name.as_bytes();
        let crc = crc32_bytes(content);
        let size = content.len() as u32;

        // Local file header (30 bytes) — DataView zero-init, LE writes.
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
        out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(content);

        // Central directory header (46 bytes).
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // version made by
        central.extend_from_slice(&0u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 flag
        central.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);

        offset += 30 + name_bytes.len() as u32 + size;
    }

    let central_start = offset;
    let central_size = central.len() as u32;
    out.extend_from_slice(&central);
    // End of central directory (22 bytes).
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_start.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

// ---- typed API -----------------------------------------------------------------

/// Port of `sha1Hex` (`netlifyRelay.js:98`): lowercase hex SHA-1 of
/// `data`. JS string inputs are UTF-8 encoded first — pass
/// `s.as_bytes()`.
pub fn sha1_hex(data: &[u8]) -> String {
    hex_lower(&sha1_bytes(data))
}

/// Port of `sha256Hex` (`netlifyRelay.js:102`): lowercase hex SHA-256.
pub fn sha256_hex(data: &[u8]) -> String {
    sha256_hex_bytes(data)
}

/// Port of `crc32` (`netlifyRelay.js:119`): CRC-32 (IEEE, reflected)
/// over `data` as byte values. See divergences for the JS string-input
/// semantics this deliberately does not reproduce.
pub fn crc32(data: &[u8]) -> u32 {
    crc32_bytes(data)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayFunctionZip {
    pub zip: Vec<u8>,
    pub sha256: String,
}

/// Port of `buildRelayFunctionZip`: the embedded Netlify relay
/// function (`relay.js`) as a stored ZIP plus its SHA-256.
pub fn build_relay_function_zip() -> RelayFunctionZip {
    let content = NETLIFY_RELAY_FUNCTION_CODE.as_bytes();
    let name = format!("{NETLIFY_FUNCTION_NAME}.js");
    let zip = build_stored_zip(&[(name.as_str(), content)]);
    let sha = sha256_hex_bytes(&zip);
    RelayFunctionZip { zip, sha256: sha }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexFile {
    pub content: Vec<u8>,
    pub sha1: String,
}

/// Port of `buildIndexFile`: the embedded `index.html` bytes plus SHA-1.
pub fn build_index_file() -> IndexFile {
    let content = NETLIFY_INDEX_HTML.as_bytes();
    IndexFile {
        content: content.to_vec(),
        sha1: hex_lower(&sha1_bytes(content)),
    }
}

/// Port of `buildRelayUrl` (`netlifyRelay.js:187`):
/// `${String(siteUrl || "").replace(/\/$/, "")}${NETLIFY_FUNCTION_PATH}`.
/// An empty `site_url` maps to the JS falsy branch; one trailing `/`
/// is stripped.
pub fn build_relay_url(site_url: &str) -> String {
    let base = if site_url.is_empty() {
        ""
    } else {
        site_url.strip_suffix('/').unwrap_or(site_url)
    };
    format!("{base}{NETLIFY_FUNCTION_PATH}")
}

/// Port of `netlifyHeaders` (`netlifyRelay.js:191`):
/// `{ Authorization: "Bearer " + token, "User-Agent": "9Router" }`,
/// returned as ordered header pairs.
pub fn netlify_headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("User-Agent".to_string(), "9Router".to_string()),
    ]
}
