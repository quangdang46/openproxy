#![forbid(unsafe_code)]

//! AWS Signature Version 4 request signing — real Rust port of the two
//! exports of 9router `open-sse/utils/awsSigv4.js` (which delegates wholly
//!
//! API:
//! - [`escape_uri`] — RFC 3986 percent-encoding with the AWS unreserved
//!   set `[A-Za-z0-9-._~]` (the JS original is `encodeURIComponent` plus
//!   escaping `!'()*`).
//! - [`sign_aws_request`] — typed [`SignRequest`]/[`Credentials`] input,
//!   ordered [`SignedHeaders`] output; [`SignError`] carries the bare
//!   messages recorded by the JS oracle.
//!
//! ## Semantics (source: `src/port.rs`, recorded against the JS original)
//!
//! - Credentials are checked first: blank `access_key_id`/`secret_access_key`
//!   → `AWS SigV4 requires both accessKeyId and secretAccessKey`.
//! - The URL is a minimal WHATWG subset: scheme, userinfo (dropped from
//!   `host`), lowercase host and elided default port for special schemes,
//!   dot-segment resolution, path percent-encoding, query/fragment.
//!   Any non-empty query is refused before signing.
//! - [`SigningTime::Utc`] is the injectable `date` used by the corpus and
//!   the JS unit tests; [`SigningTime::Now`] uses wall-clock `SystemTime`,
//!   matching the `new Date()` default. Invalid/non-Date JS values produce
//!   the recorded bare messages.
//! - [`Body::Bytes`] / [`Body::RawBytes`] carry UTF-8 strings / raw bytes;
//!   absent or null `body` maps to SHA-256 of the empty string.
//! - [`HeaderValue`] preserves JS `null`/`undefined` values in the returned
//!   object while excluding them from SignedHeaders. String values are
//!   normalized like the JS original: `String(value).trim()` with
//!   JS-whitespace runs collapsed to one space, names lowercased and
//!   sorted by UTF-16 code units; `host`/`x-amz-date` (and
//!   `x-amz-security-token` when present) overwrite in place. Canonical
//!   request → string-to-sign → HMAC chain (`AWS4` + secret → date →
//!   region → service → `aws4_request`) → `Authorization`, appended last
//!   or overwriting a caller-supplied `Authorization` in place.
//! - With `double_encode_path` (default `true`) each path segment is
//!   escaped again, so an already-escaped `%3A` becomes `%253A` — Bedrock's
//!   requirement. S3-style callers pass `false`.
//!
//! ## Documented divergences (`INTENTIONAL_CHANGE` candidates)
//!
//! - Wire-marker objects (`{"$undefined":…}`, `{"$utf16":…}`,
//!   The typed API uses [`HeaderValue`]/[`Body`]/[`SigningTime`] instead;
//!   [`escape_uri_arg`] and [`request_from_json`] decode exactly those
//!   markers the recorded corpus uses for `tests/recorded.rs`. Other
//!   marker-bearing arguments are skipped and counted, not failed.
//! - JS `ToString` coercions of non-string arguments (numbers, booleans,
//!   arrays, objects → `"[object Object]"`) are not reproduced: the typed
//!   JS-semantics port for callers that still need them.
//! - Lone UTF-16 surrogates are unrepresentable as `&str`;
//!   [`escape_uri_arg`] maps the recorded `$utf16` lone-surrogate case to
//!   the bare `URI malformed` error.
//! - Non-string header values (beyond null/undefined) and arbitrary JS
//!   `Date` objects are not modeled; those recorded cases are skipped.
//! - The JS test `tests/unit/aws-sigv4.test.js:52` pins an IAM signature of
//!   `afcae41d…` for `Content-Length: 46` with a 35-byte body. The recorded
//!   `414789d9…` for that same request. The recorded oracle is the
//!   behavioral reference (AGENTS.md rule 2); the JS pin is treated as
//!   stale. The Bedrock pin matches byte-for-byte.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! transition. The scaffold is slated for deletion — see `Cargo.toml`.

// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use std::fmt::Write as _;

use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::{Digest, Sha256};

const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const AWS4_REQUEST: &str = "aws4_request";
const AWS4_PREFIX: &str = "AWS4";
const AMZ_DATE: &str = "x-amz-date";
const AMZ_SECURITY_TOKEN: &str = "x-amz-security-token";

/// `escapeUri(value)` — every non-unreserved character becomes `%XX` of
/// its UTF-8 bytes, uppercase hex. Valid UTF-8 input has no lone
/// surrogates, so the JS `URIError` path cannot occur here.
pub fn escape_uri(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).as_bytes() {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignError {
    /// Missing/falsy key parts — checked before URL parsing.
    MissingCredentials,
    /// `new URL` rejection.
    InvalidUrl,
    /// Query strings are deliberately not canonicalized.
    QueryString(String),
    /// Invalid `Date#toISOString()` result.
    InvalidDate,
    /// `date` was present but not a `Date` instance.
    NotADate,
    /// `date` was `null`.
    NullDate,
    /// `method.toUpperCase()` on a non-string.
    NotAMethod,
    /// `method` was missing/`undefined`.
    MissingMethod,
    /// `method` was `null`.
    NullMethod,
    /// `crypto.createHash(...).update(body)` rejected the body type.
    InvalidBody(String),
    /// Any other bare recorded message.
    Bare(String),
}

impl SignError {
    /// The bare message, exactly as stored in the recorded corpus.
    pub fn message(&self) -> &str {
        match self {
            Self::MissingCredentials => "AWS SigV4 requires both accessKeyId and secretAccessKey",
            Self::InvalidUrl => "Invalid URL",
            Self::QueryString(s) => s,
            Self::InvalidDate => "Invalid time value",
            Self::NotADate => "date.toISOString is not a function",
            Self::NullDate => "Cannot read properties of null (reading 'toISOString')",
            Self::NotAMethod => "method.toUpperCase is not a function",
            Self::MissingMethod => "Cannot read properties of undefined (reading 'toUpperCase')",
            Self::NullMethod => "Cannot read properties of null (reading 'toUpperCase')",
            Self::InvalidBody(s) | Self::Bare(s) => s,
        }
    }
}

impl std::fmt::Display for SignError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for SignError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderValue {
    Text(String),
    Null,
    Undefined,
}

impl HeaderValue {
    /// `Some(s)` only for values canonicalization signs.
    fn signed(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s),
            Self::Null | Self::Undefined => None,
        }
    }

    /// Value serialized into the JS-shaped result object.
    fn json(&self) -> Value {
        match self {
            Self::Text(s) => Value::String(s.clone()),
            Self::Null => Value::Null,
            Self::Undefined => serde_json::json!({"$undefined": true}),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigningTime {
    Utc(chrono::DateTime<chrono::Utc>),
    Now,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Bytes(Vec<u8>),
    /// The JS corpus encodes raw bytes as `{"$bytes":[...]}`.
    RawBytes(Vec<u8>),
}

impl Body {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Bytes(b) | Self::RawBytes(b) => b,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SignRequest {
    pub method: String,
    /// Absolute URL; may not carry a query string.
    pub url: String,
    pub headers: Vec<(String, HeaderValue)>,
    pub body: Body,
    pub region: String,
    pub service: String,
    pub credentials: Credentials,
    /// Default `true` (Bedrock double-encodes an already-escaped path).
    pub double_encode_path: bool,
    /// Default `SigningTime::Now` (JS `new Date()`).
    pub date: SigningTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedHeaders {
    pub pairs: Vec<(String, HeaderValue)>,
}

impl SignedHeaders {
    /// The JS-shaped result object (`JSON.stringify`-compatible key order).
    pub fn to_value(&self) -> Value {
        let mut map = serde_json::Map::new();
        for (k, v) in &self.pairs {
            map.insert(k.clone(), v.json());
        }
        Value::Object(map)
    }

    /// Look up a header by exact (case-sensitive) name.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| v.signed())
    }
}

// ---------- JS primitives needed for faithful canonicalization ----------

fn js_lower(s: &str) -> String {
    s.to_lowercase()
}

fn js_trim(c: char) -> bool {
    matches!(
        c,
        '\u{0009}' | '\u{000B}' | '\u{000C}' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    ) || (c.is_whitespace() && c != '\u{0085}')
}

/// `String(value).trim().replace(/\s+/g, " ")` for a string header value.
fn header_value(s: &str) -> String {
    let trimmed = s.trim_matches(js_trim);
    let mut out = String::with_capacity(trimmed.len());
    let mut in_ws = false;
    for c in trimmed.chars() {
        if js_trim(c) {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(c);
            in_ws = false;
        }
    }
    out
}

/// UTF-16 code-unit ordering, matching JS `<` on strings.
fn utf16_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Canonical array-index key check ("0".."4294967294", no leading zeros).
fn is_array_index(k: &str) -> bool {
    if k.is_empty() || k.len() > 10 || (k.len() > 1 && k.starts_with('0')) {
        return false;
    }
    k.bytes().all(|b| b.is_ascii_digit()) && k.parse::<u64>().is_ok_and(|n| n < 4_294_967_295)
}

/// `Object.entries` order: canonical index keys ascending, then insertion.
fn entries_in_js_order(pairs: &[(String, HeaderValue)]) -> Vec<(&str, &HeaderValue)> {
    let mut indexed: Vec<(u64, &str, &HeaderValue)> = Vec::new();
    let mut rest: Vec<(&str, &HeaderValue)> = Vec::new();
    for (k, v) in pairs {
        if is_array_index(k) {
            indexed.push((k.parse().unwrap_or(0), k.as_str(), v));
        } else {
            rest.push((k.as_str(), v));
        }
    }
    indexed.sort_by_key(|(n, _, _)| *n);
    indexed
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(rest)
        .collect()
}

/// Position-preserving property insert (JS object literal semantics).
fn insert_prop(pairs: &mut Vec<(String, HeaderValue)>, key: &str, value: String) {
    if let Some(slot) = pairs.iter_mut().find(|(k, _)| k == key) {
        slot.1 = HeaderValue::Text(value);
    } else {
        pairs.push((key.to_string(), HeaderValue::Text(value)));
    }
}

// ---------- minimal WHATWG URL subset (as audited in the port) ----------

struct UrlParts {
    host: String,
    pathname: String,
    search: String,
}

fn is_special_scheme(s: &str) -> bool {
    matches!(s, "http" | "https" | "ws" | "wss" | "ftp" | "file")
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

fn parse_url(raw: &str) -> Result<UrlParts, SignError> {
    let colon = raw.find(':').ok_or(SignError::InvalidUrl)?;
    let scheme = &raw[..colon];
    if scheme.is_empty()
        || !scheme
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic())
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return Err(SignError::InvalidUrl);
    }
    let scheme = scheme.to_ascii_lowercase();
    let special = is_special_scheme(&scheme);
    let normalized;
    let normalized2;
    let mut rest = &raw[colon + 1..];
    if special {
        normalized = rest.replace('\\', "/");
        rest = &normalized;
        if !rest.starts_with('/') && !rest.starts_with('?') && !rest.starts_with('#') {
            normalized2 = format!("//{rest}");
            rest = &normalized2;
        }
    }

    let scan_from = if rest.starts_with("//") { 2 } else { 0 };
    let authority_end = rest[scan_from..]
        .char_indices()
        .find(|(_, c)| matches!(c, '/' | '?' | '#'))
        .map_or(rest.len(), |(i, _)| scan_from + i);
    let (host, path_query) = if rest.starts_with("//") {
        let auth = &rest[2..authority_end];
        let hostport = auth.rfind('@').map_or(auth, |i| &auth[i + 1..]);
        let (hostname, port_str) = if let Some(lb) = hostport.find('[') {
            let rb = hostport[lb..]
                .find(']')
                .map(|i| lb + i)
                .ok_or(SignError::InvalidUrl)?;
            let after = &hostport[rb + 1..];
            let ps = after
                .strip_prefix(':')
                .or(if after.is_empty() { Some("") } else { None })
                .ok_or(SignError::InvalidUrl)?;
            (hostport[..=rb].to_string(), ps.to_string())
        } else {
            match hostport.find(':') {
                Some(i) => (hostport[..i].to_string(), hostport[i + 1..].to_string()),
                None => (hostport.to_string(), String::new()),
            }
        };
        if hostname.is_empty() && special {
            return Err(SignError::InvalidUrl);
        }
        let mut host_out = if special {
            hostname.to_lowercase()
        } else {
            hostname
        };
        if !port_str.is_empty() {
            if !port_str.bytes().all(|b| b.is_ascii_digit()) {
                return Err(SignError::InvalidUrl);
            }
            let port: u32 = port_str.parse().map_err(|_| SignError::InvalidUrl)?;
            if port > 65535 {
                return Err(SignError::InvalidUrl);
            }
            if default_port(&scheme) != Some(port as u16) {
                let _ = write!(host_out, ":{port_str}");
            }
        }
        (host_out, &rest[authority_end..])
    } else {
        (String::new(), rest)
    };

    let no_frag = path_query.split('#').next().unwrap_or(path_query);
    let (path_raw, search) = match no_frag.find('?') {
        Some(i) => (&no_frag[..i], no_frag[i..].to_string()),
        None => (no_frag, String::new()),
    };

    let mut path = if path_raw.is_empty() {
        "/".to_string()
    } else if path_raw.starts_with('/') {
        path_raw.to_string()
    } else {
        format!("/{path_raw}")
    };
    let trailing_slash = path.ends_with('/') && path.len() > 1;
    let mut segments: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "." => {}
            ".." => {
                segments.pop();
            }
            s => segments.push(s),
        }
    }
    let mut resolved = segments.join("/");
    if !resolved.starts_with('/') {
        resolved.insert(0, '/');
    }
    if trailing_slash && !resolved.ends_with('/') {
        resolved.push('/');
    }
    path = resolved;

    let mut encoded = String::with_capacity(path.len());
    for c in path.chars() {
        let code = c as u32;
        if code <= 0x20 || code > 0x7E || matches!(c, '"' | '#' | '<' | '>' | '?' | '`' | '{' | '}')
        {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).as_bytes() {
                let _ = write!(encoded, "%{b:02X}");
            }
        } else {
            encoded.push(c);
        }
    }
    Ok(UrlParts {
        host,
        pathname: encoded,
        search,
    })
}

// ---------- SigV4 ----------

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key)
        .unwrap_or_else(|_| unreachable!("HMAC accepts any key length"));
    m.update(data);
    m.finalize().into_bytes().to_vec()
}

/// Per-segment AWS escaping (double encoding) of an already-escaped path.
fn canonical_path(pathname: &str, double_encode: bool) -> String {
    if !double_encode {
        return if pathname.is_empty() {
            "/".to_string()
        } else {
            pathname.to_string()
        };
    }
    let joined = pathname
        .split('/')
        .map(escape_uri)
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        "/".to_string()
    } else {
        joined
    }
}

fn parse_rfc3339(iso: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(iso)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .unwrap_or(chrono::DateTime::<chrono::Utc>::UNIX_EPOCH)
}

fn signing_date(date: SigningTime) -> (String, String) {
    let now = match date {
        SigningTime::Utc(dt) => dt,
        SigningTime::Now => chrono::DateTime::from_timestamp_millis(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64),
        )
        .unwrap_or_else(|| parse_rfc3339("1970-01-01T00:00:00Z")),
    };
    let amz = now.format("%Y%m%dT%H%M%SZ").to_string();
    let stamp = amz[..8].to_string();
    (amz, stamp)
}

/// Sign a request using AWS Signature Version 4.
///
/// Error precedence matches the JS source: credentials → URL → query →
/// date → body → headers → method → path.
pub fn sign_aws_request(req: &SignRequest) -> Result<SignedHeaders, SignError> {
    if req.credentials.access_key_id.is_empty() || req.credentials.secret_access_key.is_empty() {
        return Err(SignError::MissingCredentials);
    }

    let parts = parse_url(&req.url)?;
    if !parts.search.is_empty() {
        let quoted =
            serde_json::to_string(&parts.search).map_err(|e| SignError::Bare(e.to_string()))?;
        return Err(SignError::QueryString(format!(
            "AWS SigV4 signing does not support query strings (got {quoted}). Move the parameters into the request body, or add proper query canonicalisation first."
        )));
    }

    let (amz_date, date_stamp) = signing_date(req.date);
    let payload_hash = sha256_hex(req.body.bytes());

    let mut hprops = req.headers.clone();
    insert_prop(&mut hprops, "host", parts.host.clone());
    insert_prop(&mut hprops, AMZ_DATE, amz_date.clone());
    if let Some(token) = &req.credentials.session_token
        && !token.is_empty()
    {
        insert_prop(&mut hprops, AMZ_SECURITY_TOKEN, token.clone());
    }

    // Canonical headers: skip empty values (JS null/undefined are omitted;
    // the typed API cannot carry them), lowercase names, sort by UTF-16.
    let mut entries: Vec<(String, String)> = entries_in_js_order(&hprops)
        .into_iter()
        .filter_map(|(name, value)| value.signed().map(|v| (js_lower(name), header_value(v))))
        .collect();
    entries.sort_by(|a, b| utf16_cmp(&a.0, &b.0));
    let canonical_headers = entries
        .iter()
        .map(|(n, v)| format!("{n}:{v}\n"))
        .collect::<String>();
    let signed_headers = entries
        .iter()
        .map(|(n, _)| n.as_str())
        .collect::<Vec<_>>()
        .join(";");

    let method_upper = req.method.to_uppercase();
    let canon_path = canonical_path(&parts.pathname, req.double_encode_path);

    let canonical_request = [
        method_upper,
        canon_path,
        String::new(),
        canonical_headers,
        signed_headers.clone(),
        payload_hash,
    ]
    .join("\n");
    let credential_scope = format!("{date_stamp}/{}/{}/{AWS4_REQUEST}", req.region, req.service);
    let string_to_sign = [
        ALGORITHM.to_string(),
        amz_date,
        credential_scope.clone(),
        sha256_hex(canonical_request.as_bytes()),
    ]
    .join("\n");

    let mut key = format!("{}{}", AWS4_PREFIX, req.credentials.secret_access_key).into_bytes();
    for part in [
        date_stamp.as_str(),
        req.region.as_str(),
        req.service.as_str(),
        AWS4_REQUEST,
    ] {
        key = hmac_sha256(&key, part.as_bytes());
    }
    let signature = hmac_sha256(&key, string_to_sign.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();

    insert_prop(
        &mut hprops,
        "Authorization",
        format!(
            "{ALGORITHM} Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
            req.credentials.access_key_id
        ),
    );
    Ok(SignedHeaders {
        pairs: entries_in_js_order(&hprops)
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decoded<T> {
    Value(T),
    Error(SignError),
    Skip,
}

/// Decode a recorded `args[0]` for `escapeUri`. Only strings and `$utf16`
/// markers replay; the JS `ToString` of other values stays in the compat
/// scaffold, and lone surrogates map to the `URIError`.
pub fn escape_uri_arg(arg: &Value) -> Decoded<String> {
    match arg {
        Value::String(s) => Decoded::Value(s.clone()),
        Value::Object(o) if o.len() == 1 && o.contains_key("$utf16") => {
            let Some(units) = o["$utf16"].as_array().and_then(|a| {
                a.iter()
                    .map(|u| u.as_u64().map(|u| u as u16))
                    .collect::<Option<Vec<_>>>()
            }) else {
                return Decoded::Skip;
            };
            if has_lone_surrogate(&units) {
                Decoded::Error(SignError::Bare("URI malformed".to_string()))
            } else {
                match String::from_utf16(&units) {
                    Ok(s) => Decoded::Value(s),
                    Err(_) => Decoded::Skip,
                }
            }
        }
        _ => Decoded::Skip,
    }
}

fn has_lone_surrogate(units: &[u16]) -> bool {
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        if (0xD800..0xDC00).contains(&u) {
            if i + 1 >= units.len() || !(0xDC00..0xE000).contains(&units[i + 1]) {
                return true;
            }
            i += 2;
        } else if (0xDC00..0xE000).contains(&u) {
            return true;
        } else {
            i += 1;
        }
    }
    false
}

fn is_undefined_marker(v: &Value) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == 1 && o.contains_key("$undefined"))
}

fn body_type_name(v: &Value) -> &'static str {
    match v {
        Value::Bool(_) => "Boolean",
        Value::Number(_) => "Number",
        Value::String(_) => "String",
        Value::Array(_) => "Array",
        _ => "Object",
    }
}

fn is_falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f == 0.0 || f.is_nan()),
        Value::String(s) => s.is_empty(),
        _ => false,
    }
}

fn crate_js_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        (n as i64).to_string()
    } else {
        n.to_string()
    }
}

/// Decode a recorded `signAwsRequest` argument. `Skip` marks cases whose
/// JS coercions (non-string credentials/region/service/date, primitive
/// opts, arbitrary objects) are deliberately unrepresentable in the typed
/// API; the other errors replay through `sign_aws_request` itself.
pub fn request_from_json(arg: &Value) -> Decoded<SignRequest> {
    // `null` fails the destructuring itself; primitives destructure to
    // all-undefined and reach the credentials check.
    if arg.is_null() {
        return Decoded::Error(SignError::Bare(
            "Cannot destructure property 'method' of 'object null' as it is null.".to_string(),
        ));
    }
    let Some(obj) = arg.as_object() else {
        return Decoded::Error(SignError::MissingCredentials);
    };
    if is_undefined_marker(arg) {
        return Decoded::Error(SignError::Bare(
            "Cannot destructure property 'method' of 'undefined' as it is undefined.".to_string(),
        ));
    }
    let Some(creds) = obj.get("credentials") else {
        return Decoded::Error(SignError::MissingCredentials);
    };
    let (access_key_id, secret_access_key) = match creds {
        Value::Object(o) => {
            let ak = o.get("accessKeyId").filter(|v| !is_falsy(v));
            let sk = o.get("secretAccessKey").filter(|v| !is_falsy(v));
            match (ak, sk) {
                (Some(Value::String(a)), Some(Value::String(s)))
                    if !a.is_empty() && !s.is_empty() =>
                {
                    (a.clone(), s.clone())
                }
                _ => return Decoded::Error(SignError::MissingCredentials),
            }
        }
        _ => return Decoded::Error(SignError::MissingCredentials),
    };
    let session_token = match creds.as_object().and_then(|o| o.get("sessionToken")) {
        None => None,
        Some(v) if is_falsy(v) => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => return Decoded::Skip,
    };

    // `method.toUpperCase()` runs after credentials/URL/date/body/headers,
    // so the typed API carries its error as an explicit signal for the
    // replay harness to emit at the correct precedence point.
    let method = match obj.get("method") {
        None => " MISSING ".to_string(),
        Some(v) if is_undefined_marker(v) => " MISSING ".to_string(),
        Some(Value::Null) => " NULL ".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => {
            return Decoded::Error(SignError::Bare(
                "method.toUpperCase is not a function".to_string(),
            ));
        }
    };

    let url = match obj.get("url") {
        Some(Value::String(s)) => s.clone(),
        _ => return Decoded::Skip,
    };
    let headers = match obj.get("headers") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Object(m)) => {
            let mut pairs = Vec::new();
            for (k, v) in m {
                match v {
                    Value::String(s) => pairs.push((k.clone(), HeaderValue::Text(s.clone()))),
                    Value::Null => pairs.push((k.clone(), HeaderValue::Null)),
                    v if is_undefined_marker(v) => {
                        pairs.push((k.clone(), HeaderValue::Undefined));
                    }
                    _ => return Decoded::Skip,
                }
            }
            pairs
        }
        Some(Value::String(s)) => s
            .encode_utf16()
            .enumerate()
            .map(|(i, u)| {
                (
                    i.to_string(),
                    HeaderValue::Text(String::from_utf16(&[u]).unwrap_or_default()),
                )
            })
            .collect(),
        _ => return Decoded::Skip,
    };
    let body = match obj.get("body") {
        None | Some(Value::Null) => Body::Bytes(Vec::new()),
        Some(Value::String(s)) => Body::Bytes(s.clone().into_bytes()),
        Some(Value::Object(o)) if o.len() == 1 && o.contains_key("$bytes") => {
            let Some(bytes) = o["$bytes"].as_array().and_then(|a| {
                a.iter()
                    .map(|b| b.as_u64().map(|b| b as u8))
                    .collect::<Option<Vec<_>>>()
            }) else {
                return Decoded::Skip;
            };
            Body::RawBytes(bytes)
        }
        Some(Value::Number(n)) => {
            let text = n.as_f64().map(crate_js_number).unwrap_or_default();
            return Decoded::Error(SignError::InvalidBody(format!(
                "The \"data\" argument must be of type string or an instance of Buffer, TypedArray, or DataView. Received type number ({text})"
            )));
        }
        Some(v) => {
            return Decoded::Error(SignError::InvalidBody(format!(
                "The \"data\" argument must be of type string or an instance of Buffer, TypedArray, or DataView. Received an instance of {}",
                body_type_name(v)
            )));
        }
    };
    let region = match obj.get("region") {
        Some(Value::String(s)) => s.clone(),
        None => String::new(),
        _ => return Decoded::Skip,
    };
    let service = match obj.get("service") {
        Some(Value::String(s)) => s.clone(),
        None => String::new(),
        _ => return Decoded::Skip,
    };
    let double_encode_path = match obj.get("doubleEncodePath") {
        Some(Value::Bool(b)) => *b,
        None | Some(Value::Null) => true,
        Some(v) if is_undefined_marker(v) => true,
        Some(_) => return Decoded::Skip,
    };
    let date = match obj.get("date") {
        None => SigningTime::Now,
        Some(Value::Null) => return Decoded::Error(SignError::NullDate),
        Some(Value::String(_)) | Some(Value::Number(_)) | Some(Value::Bool(_)) => {
            return Decoded::Error(SignError::NotADate);
        }
        Some(Value::Object(o)) if o.len() == 1 && o.contains_key("$date") => {
            match o["$date"].as_str() {
                Some("Invalid") => return Decoded::Error(SignError::InvalidDate),
                Some(iso) => match chrono::DateTime::parse_from_rfc3339(iso) {
                    Ok(dt) => SigningTime::Utc(dt.with_timezone(&chrono::Utc)),
                    Err(_) => return Decoded::Error(SignError::InvalidDate),
                },
                None => return Decoded::Skip,
            }
        }
        Some(v) if is_undefined_marker(v) => SigningTime::Now,
        Some(_) => return Decoded::Error(SignError::NotADate),
    };
    Decoded::Value(SignRequest {
        method,
        url,
        headers,
        body,
        region,
        service,
        credentials: Credentials {
            access_key_id,
            secret_access_key,
            session_token,
        },
        double_encode_path,
        date,
    })
}
