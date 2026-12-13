//! Provider registry names, JSON-path extraction, Xiaomi-MiMo authorize URL + callback decrypt (`oauth/providers/`).

use serde_json::Value;

const MARKER_KEYS: [&str; 10] = [
    "$undefined",
    "$utf16",
    "$num",
    "$bigint",
    "$date",
    "$bytes",
    "$buffer",
    "$map",
    "$set",
    "$object",
];

/// Single-key marker key of a JS value JSON cannot express; `None` for plain
/// objects and non-objects.
fn marker(v: &Value) -> Option<&str> {
    let o = v.as_object()?;
    if o.len() != 1 {
        return None;
    }
    let k = o.keys().next()?.as_str();
    MARKER_KEYS.contains(&k).then_some(k)
}

fn is_undef(v: &Value) -> bool {
    marker(v) == Some("$undefined")
}

/// `v == null` — loose equality: only null and undefined match.
fn is_nullish(v: &Value) -> bool {
    matches!(v, Value::Null) || is_undef(v)
}

/// UTF-16 code units of a JS string (`String` or `$utf16` marker).
fn units(v: &Value) -> Option<Vec<u16>> {
    string_units(v)
}

/// `typeof v === "string"`.
fn is_str(v: &Value) -> bool {
    matches!(v, Value::String(_)) || marker(v) == Some("$utf16")
}

/// `typeof v === "number"` — plain numbers and the `$num` marker.
fn is_num(v: &Value) -> bool {
    matches!(v, Value::Number(_)) || marker(v) == Some("$num")
}

/// `typeof v === "object"` for the values `extractJsonPath` can meet:
/// arrays, plain objects and the object-valued markers (`$date`, `$bytes`,
/// `$buffer`, `$map`, `$set`). Strings/numbers/bigints/undefined are not.
fn is_obj(v: &Value) -> bool {
    match v {
        Value::Array(_) => true,
        Value::Object(_) => !matches!(
            marker(v),
            Some("$undefined" | "$utf16" | "$num" | "$bigint")
        ),
        _ => false,
    }
}

// ── extractJsonPath ───────────────────────────────────────────────────────

/// Whitespace `String.prototype.trim` removes (JS WhiteSpace + LineTerminator,
/// incl. U+FEFF which Unicode `White_Space` excludes).
fn is_js_ws(u: u16) -> bool {
    matches!(
        u,
        0x0009..=0x000D
            | 0x0020
            | 0x00A0
            | 0x1680
            | 0x2000..=0x200A
            | 0x2028
            | 0x2029
            | 0x202F
            | 0x205F
            | 0x3000
            | 0xFEFF
    )
}

/// `for (const x of v)` items. Strings yield code points (surrogate pairs
/// together, lone surrogates as single-unit strings — `$utf16` markers keep
/// them lossless); arrays yield elements; Map yields `[k, v]` pairs; Set and
/// typed arrays (Uint8Array/Buffer) yield their values/bytes. Anything else
/// throws `TypeError: <expr> is not iterable` where `<expr>` is the source
/// text of the iterated expression (`paths` / `path` here).
fn iter_items(v: &Value, expr: &str) -> Result<Vec<Value>, String> {
    let not_iterable = || format!("{expr} is not iterable");
    if is_str(v) {
        // INFALLIBLE: callers pass string values; `units` covers both forms.
        let u = units(v).unwrap_or_default();
        let mut out = Vec::new();
        let mut i = 0;
        while i < u.len() {
            let cu = u[i];
            if (0xD800..0xDC00).contains(&cu)
                && i + 1 < u.len()
                && (0xDC00..0xE000).contains(&u[i + 1])
            {
                out.push(utf16_string(&u[i..i + 2]));
                i += 2;
            } else {
                out.push(utf16_string(&u[i..i + 1]));
                i += 1;
            }
        }
        return Ok(out);
    }
    match v {
        Value::Array(a) => Ok(a.clone()),
        Value::Object(_) => match marker(v) {
            Some("$map") => {
                // JS Map iterator yields [key, value] entry arrays; the
                // `$map` encoding already stores them as pairs.
                Ok(v["$map"].as_array().cloned().unwrap_or_default())
            }
            Some("$set") => Ok(v["$set"].as_array().cloned().unwrap_or_default()),
            Some(k @ ("$bytes" | "$buffer")) => Ok(v[k]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|n| n.as_u64())
                        .map(Value::from)
                        .collect()
                })
                .unwrap_or_default()),
            _ => Err(not_iterable()),
        },
        _ => Err(not_iterable()),
    }
}

/// `ToString` of a value used as an array-join element or object key —
/// best-effort for the exotic markers; plain JSON is exact.
fn to_string_units(v: &Value) -> Vec<u16> {
    match v {
        Value::Null => Vec::new(), // join renders null/undefined as ""
        Value::Bool(b) => if *b {
            b"true".to_vec()
        } else {
            b"false".to_vec()
        }
        .into_iter()
        .map(u16::from)
        .collect(),
        Value::Number(_) => number_to_string(as_number(v).unwrap_or(0.0))
            .encode_utf16()
            .collect(),
        Value::String(_) => units(v).unwrap_or_default(),
        Value::Array(a) => {
            // Array.prototype.join: elements ToString'd, null/undefined → "".
            let mut out = Vec::new();
            for (i, el) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b',' as u16);
                }
                if !is_nullish(el) {
                    out.extend(to_string_units(el));
                }
            }
            out
        }
        Value::Object(_) => match marker(v) {
            Some("$utf16") => units(v).unwrap_or_default(),
            Some("$num") => number_to_string(as_number(v).unwrap_or(0.0))
                .encode_utf16()
                .collect(),
            Some("$bigint") => v["$bigint"].as_str().unwrap_or("").encode_utf16().collect(),
            Some("$map") => b"[object Map]".iter().map(|&b| b as u16).collect(),
            Some("$set") => b"[object Set]".iter().map(|&b| b as u16).collect(),
            Some("$date") => {
                // Date.prototype.toString in the host zone (never
                // "[object Date]" — that is Object.prototype.toString).
                match v["$date"].as_str() {
                    Some("Invalid") | None => "Invalid Date".encode_utf16().collect(),
                    Some(iso) => v8_date_to_string(iso).encode_utf16().collect(),
                }
            }
            Some("$bytes") => {
                // Uint8Array.prototype.toString → Array join of the bytes.
                let mut out = Vec::new();
                let bytes = v["$bytes"].as_array().cloned().unwrap_or_default();
                for (i, b) in bytes.iter().enumerate() {
                    if i > 0 {
                        out.push(b',' as u16);
                    }
                    if let Some(n) = b.as_u64() {
                        out.extend(n.to_string().encode_utf16());
                    }
                }
                out
            }
            Some("$buffer") => {
                // Buffer.prototype.toString() → UTF-8 decode (lossy).
                let bytes: Vec<u8> = v["$buffer"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|n| n.as_u64().and_then(|n| u8::try_from(n).ok()))
                            .collect()
                    })
                    .unwrap_or_default();
                String::from_utf8_lossy(&bytes).encode_utf16().collect()
            }
            _ => b"[object Object]".iter().map(|&b| b as u16).collect(),
        },
    }
}

/// `ToPropertyKey(v)` — the UTF-16 units of the property name `v[key]` uses.
fn prop_key(v: &Value) -> Vec<u16> {
    match v {
        Value::Null => b"null".iter().map(|&b| b as u16).collect(),
        Value::Bool(b) => if *b {
            b"true".to_vec()
        } else {
            b"false".to_vec()
        }
        .into_iter()
        .map(u16::from)
        .collect(),
        _ if is_undef(v) => b"undefined".iter().map(|&b| b as u16).collect(),
        _ if is_num(v) => number_to_string(as_number(v).unwrap_or(0.0))
            .encode_utf16()
            .collect(),
        _ if is_str(v) => units(v).unwrap_or_default(),
        _ if matches!(v, Value::Object(_)) && marker(v) == Some("$bigint") => {
            v["$bigint"].as_str().unwrap_or("").encode_utf16().collect()
        }
        _ => to_string_units(v),
    }
}

/// Canonical array-index check: `"0"`, `"1"`, … < 2³²−1 with no leading zeros.
fn array_index(key: Option<&str>) -> Option<usize> {
    let s = key?;
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0'))
    {
        return None;
    }
    let n: u64 = s.parse().ok()?;
    (n < 4_294_967_295).then_some(n as usize)
}

/// `cur[key]` where `cur` is object-typed. Prototype members are functions or
/// accessors whose results are never string/number here, so own-property
/// lookup is observationally exact — except `length`/`size`/typed-array
/// indices which ARE observable.
fn prop_get(cur: &Value, key: &[u16]) -> Value {
    let undef = js_undefined();
    // Object keys are valid UTF-8; a lone-surrogate key can never match.
    let key_str = String::from_utf16(key).ok();
    let key_ref = key_str.as_deref();
    match cur {
        Value::Array(items) => {
            if key_ref == Some("length") {
                return Value::from(items.len() as u64);
            }
            match array_index(key_ref).and_then(|i| items.get(i)) {
                Some(v) => v.clone(),
                None => undef,
            }
        }
        Value::Object(o) => match marker(cur) {
            Some(m @ ("$map" | "$set")) => {
                // Map/Set expose `size` (prototype accessor → number).
                if key_ref == Some("size") {
                    let n = o.get(m).and_then(Value::as_array).map_or(0, |a| a.len());
                    Value::from(n as u64)
                } else {
                    undef
                }
            }
            Some(m @ ("$bytes" | "$buffer")) => {
                // TypedArray/Buffer: canonical indices + `length`.
                let bytes = o
                    .get(m)
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if key_ref == Some("length") {
                    return Value::from(bytes.len() as u64);
                }
                match array_index(key_ref).and_then(|i| bytes.get(i)) {
                    Some(v) => v.clone(),
                    None => undef,
                }
            }
            Some("$date") => undef, // Date instances carry no own data props.
            _ => match key_str {
                Some(k) => o.get(&k).cloned().unwrap_or_else(js_undefined),
                None => undef,
            },
        },
        _ => undef,
    }
}

/// Port of `extractJsonPath` (`src/lib/oauth/providers/_shared.js:3`).
pub fn extract_json_path(root: &Value, paths: &Value) -> Result<Value, String> {
    let path_items = iter_items(paths, "paths")?;
    for path in &path_items {
        let keys = iter_items(path, "path")?;
        let mut cur = root.clone();
        for key in &keys {
            if is_nullish(&cur) || !is_obj(&cur) {
                cur = js_undefined();
                break;
            }
            cur = prop_get(&cur, &prop_key(key));
        }
        if is_str(&cur) {
            // INFALLIBLE: `is_str` guarantees `units` succeeds.
            let u = units(&cur).unwrap_or_default();
            let start = u.iter().position(|&c| !is_js_ws(c));
            let end = u.iter().rposition(|&c| !is_js_ws(c));
            if let (Some(s), Some(e)) = (start, end)
                && s <= e
            {
                return Ok(utf16_string(&u[s..=e]));
            }
            // All-whitespace string: `cur.trim()` is "" → falsy → no return.
        } else if is_num(&cur) {
            // INFALLIBLE: `is_num` guarantees `as_number` succeeds.
            let f = as_number(&cur).unwrap_or(0.0);
            return Ok(Value::String(number_to_string(f)));
        }
    }
    Ok(Value::Null)
}

// ── buildAuthorizeUrl ─────────────────────────────────────────────────────

/// application/x-www-form-urlencoded percent-encode set used by
/// `URLSearchParams.toString()`: ASCII alphanumerics and `* - . _` pass
/// through, space becomes `+`, everything else is `%XX` of the UTF-8 bytes.
fn url_encode(s: &str, out: &mut String) {
    for &b in s.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'.' | b'_');
        if unreserved {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
}

/// Port of `buildAuthorizeUrl` (`src/lib/oauth/providers/xiaomi-mimo.js:100`).
/// `XIAOMI_MIMO_CONFIG.platformUrl` is `process.env.MIMO_PLATFORM_URL ||
/// "https://platform.xiaomimimo.com"` (constants/oauth.js:148) — the env read
/// happens at module load; `std::env` reads the same block `process.env`
/// wraps. Empty string is falsy in JS, so it falls back too.
pub fn build_authorize_url(public_key: &str, redirect_uri: &str, key_name: Option<&str>) -> String {
    let platform_url = std::env::var("MIMO_PLATFORM_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://platform.xiaomimimo.com".to_string());
    let mut params = String::new();
    for (i, (k, v)) in [
        ("pk", public_key),
        ("redirect_uri", redirect_uri),
        ("kn", "mimocode"),
    ]
    .into_iter()
    .enumerate()
    {
        if i > 0 {
            params.push('&');
        }
        url_encode(k, &mut params);
        params.push('=');
        url_encode(v, &mut params);
    }
    // `if (keyName)` — empty string is falsy and is not appended.
    if let Some(kn) = key_name
        && !kn.is_empty()
    {
        params.push_str("&key_name=");
        url_encode(kn, &mut params);
    }
    format!("{platform_url}/authorize?{params}")
}

// ── decryptCallback ───────────────────────────────────────────────────────

/// Port of `decryptCallback` (`src/lib/oauth/providers/xiaomi-mimo.js:43`).
pub fn decrypt_callback(
    private_key_der: &serde_json::Value,
    encrypted_b64: &str,
) -> Result<serde_json::Value, String> {
    decrypt_callback_inner(private_key_der, encrypted_b64)
}

fn decrypt_callback_inner(
    private_key_der: &serde_json::Value,
    encrypted_b64: &str,
) -> Result<serde_json::Value, String> {
    // `Buffer.from(encryptedB64, "base64")` — Node's base64 decoder ignores
    // characters outside the alphabet and tolerates missing padding.
    let raw = b64_decode(encrypted_b64);
    if raw.len() < 12 + 32 + 16 + 1 {
        return Err(format!("Encrypted payload too short: {} bytes", raw.len()));
    }
    let nonce = &raw[0..12];
    let ephemeral_pub_raw = &raw[12..44];
    let tag_start = raw.len() - 16;
    let ciphertext = &raw[44..tag_start];
    let tag = &raw[tag_start..];

    // PKCS8 DER for X25519 generated by node:crypto is the fixed 48-byte
    // `302e…04220420` prefix + 32-byte seed; the seed is the last 32 bytes.
    // `privateKeyDer` is a Buffer in real callers → `$buffer` marker; a
    // Uint8Array also works for createPrivateKey → `$bytes`.
    let der: Vec<u8> = match marker(private_key_der) {
        Some(k @ ("$buffer" | "$bytes")) => private_key_der[k]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|n| n.as_u64().and_then(|n| u8::try_from(n).ok()))
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    const PKCS8_PREFIX: [u8; 16] = [
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x04, 0x22, 0x04,
        0x20,
    ];
    if der.len() != 48 || !der.starts_with(&PKCS8_PREFIX) {
        return Err("error:1E08010C:DECODER routines::unsupported".to_string());
    }
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&der[16..48]);

    // ECDH: X25519(clientPrivate, ephemeralPublic) → SHA256(sharedSecret).
    let secret = x25519_dalek::StaticSecret::from(seed);
    let public = x25519_dalek::PublicKey::from(
        <[u8; 32]>::try_from(ephemeral_pub_raw)
            .map_err(|_| "error:1E08010C:DECODER routines::unsupported".to_string())?,
    );
    let shared = secret.diffie_hellman(&public);
    use sha2::Digest as _;
    let derived: [u8; 32] = sha2::Sha256::digest(shared.to_bytes()).into();

    // AES-256-GCM decrypt over ciphertext‖tag.
    use aes_gcm::aead::{Aead as _, KeyInit as _};
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(&derived)
        .map_err(|_| "error:1E08010C:DECODER routines::unsupported".to_string())?;
    let mut ct_tag = ciphertext.to_vec();
    ct_tag.extend_from_slice(tag);
    let plaintext = cipher
        .decrypt(
            aes_gcm::Nonce::from_slice(nonce),
            aes_gcm::aead::Payload {
                msg: &ct_tag,
                aad: &[],
            },
        )
        .map_err(|_| "Unsupported state or unable to authenticate data".to_string())?;

    let text = String::from_utf8(plaintext)
        .map_err(|_| "error:1E08010C:DECODER routines::unsupported".to_string())?;
    let parsed: Value =
        serde_json::from_str(&text).map_err(|_| "Unexpected token in JSON".to_string())?;

    // `!parsed || typeof parsed !== "object"` — arrays pass (typeof "object"
    // and truthy); every scalar JSON value throws.
    if !matches!(parsed, Value::Object(_) | Value::Array(_)) {
        return Err("Decrypted payload is not a valid object".to_string());
    }
    // `parsed.x || fallback`: falsy (null/undefined/false/0/""/NaN) → fallback,
    // otherwise the raw value crosses through unchanged (any type).
    let pick = |k: &str, fallback: Value| -> Value {
        let v = match &parsed {
            Value::Object(o) => o.get(k),
            _ => None, // arrays have no own `uid`/`sk`/`url` props here
        };
        match v {
            Some(x) if js_truthy(x) => x.clone(),
            _ => fallback,
        }
    };
    Ok(serde_json::json!({
        "uid": pick("uid", Value::Null),
        "sk": pick("sk", Value::Null),
        "url": pick("url", Value::String("https://api.xiaomimimo.com/v1".to_string())),
    }))
}

/// JS truthiness for the `parsed.x || fallback` checks.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// Node `Buffer.from(s, "base64")`: iterates UTF-16 code units and looks up
/// each unit's low byte in the decode table (verified against Node: `中`
/// U+4E2D decodes as `-`, surrogate halves like U+D83D truncate as `=`,
/// non-alphabet units are skipped). Accepts base64url `-`/`_`, tolerates
/// missing padding, and stops at the first `=`.
fn b64_decode(s: &str) -> Vec<u8> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut nbits = 0u32;
    for unit in s.encode_utf16() {
        let c = unit as u8;
        if c == b'=' {
            break;
        }
        let Some(v) = val(c) else { continue };
        acc = (acc << 6) | v as u32;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push((acc >> nbits) as u8);
        }
    }
    out
}

/// `Object.keys(PROVIDERS)` (`index.js:37,89`) — the static provider-name
/// list, in source order. The provider objects themselves stay JS-side.
pub fn get_provider_names() -> Value {
    const PROVIDER_NAMES: [&str; 28] = [
        "claude",
        "codex",
        "xai",
        "grok-cli",
        "muse",
        "gemini-cli",
        "antigravity",
        "iflow",
        "qoder",
        "qoder-cn",
        "github",
        "kiro",
        "cursor",
        "kimi",
        "kilocode",
        "cline",
        "clinepass",
        "gitlab",
        "codebuddy-cn",
        "codebuddy-intl",
        "kimchi",
        "trae",
        "windsurf",
        "zed",
        "glm",
        "minimax-code",
        "minimax-code-global",
        "nous",
    ];
    Value::Array(
        PROVIDER_NAMES
            .iter()
            .map(|n| serde_json::json!(n))
            .collect(),
    )
}

/// Port of `getKeyName` (`xiaomi-mimo.js:64`):
/// `sha256("${process.platform}-${COMPUTERNAME || HOSTNAME || "unknown"}")`
/// hex, first 8 chars, prefixed `9router-xmd-`. `||` is JS truthiness
/// (empty string falls through); `std::env::consts::OS` is
/// `process.platform` on the targets this runs on (linux/darwin/windows).
pub fn get_key_name() -> String {
    let host = std::env::var("COMPUTERNAME")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "unknown".to_string());
    let input = format!("{}-{}", std::env::consts::OS, host);
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(input.as_bytes());
    let hex: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("9router-xmd-{hex}")
}

// ---- wire-marker JS-semantics helpers (plain-JSON + recorded markers) -------

/// The UTF-16 code units of a string value, plain or `{"$utf16":[…]}`.
fn string_units(value: &Value) -> Option<Vec<u16>> {
    match value {
        Value::String(s) => Some(s.encode_utf16().collect()),
        Value::Object(o) if o.len() == 1 => o
            .get("$utf16")?
            .as_array()?
            .iter()
            .map(|u| u.as_u64().and_then(|u| u16::try_from(u).ok()))
            .collect(),
        _ => None,
    }
}

/// `{"$num": "…"}` → f64 (NaN/±Infinity/-0), plus plain JSON numbers.
fn as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::Object(o) if o.len() == 1 => match o.get("$num")?.as_str()? {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            "-0" => Some(-0.0),
            _ => None,
        },
        _ => None,
    }
}

/// JS `undefined` marker value.
fn js_undefined() -> Value {
    serde_json::json!({ "$undefined": true })
}

/// A JS string from UTF-16 code units (lossy-marker form).
fn utf16_string(units: &[u16]) -> Value {
    match String::from_utf16(units) {
        Ok(s) => Value::String(s),
        Err(_) => serde_json::json!({ "$utf16": units }),
    }
}

/// JS `Number.prototype.toString()` — copied from the scaffold's
/// `src/js.rs` (same implementation used across crates).
fn number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if x == 0.0 {
        return "0".into();
    }
    if x.fract() == 0.0 && x.abs() < 9007199254740992.0 {
        return (x as i64).to_string();
    }
    let json = serde_json::to_string(&x).unwrap_or_default();
    let (sign, json) = match json.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", json.as_str()),
    };
    let (mantissa, exponent) = match json.find(['e', 'E']) {
        Some(i) => (&json[..i], json[i + 1..].parse::<i64>().unwrap_or(0)),
        None => (json, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{int}{frac}");
    let lead = all.len() - all.trim_start_matches('0').len();
    let digits = all[lead..].trim_end_matches('0');
    let k = digits.len() as i64;
    let n = int.len() as i64 - lead as i64 + exponent;
    let mut out = String::with_capacity(digits.len() + 8);
    out.push_str(sign);
    if k <= n && n <= 21 {
        out.push_str(digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        out.push_str(digits);
    } else {
        let e = n - 1;
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if e < 0 { '-' } else { '+' });
        out.push_str(&e.abs().to_string());
    }
    out
}

/// V8 `Date.prototype.toString` for a `$date` payload (ISO string from
/// `toISOString`, or `"Invalid"` handled by the caller): local wall time
/// with `GMT±HHMM` offset, exactly as V8 renders it — weekday, month
/// name, zero-padded day/time, year zero-padded to 4 (`0999`, `-0001`,
/// plain beyond ±9999). The host offset/DST come from chrono's local
/// zone, matching the JS host. Residual divergence: the parenthetical
/// zone *name* is ICU's long name in V8 (`Eastern Standard Time`);
/// without ICU data we emit `Coordinated Universal Time` at offset 0
/// (exact under `TZ=UTC`, the recorder) and chrono's abbreviation
/// (`EST`) otherwise — the wall time and numeric offset are exact.
fn v8_date_to_string(iso: &str) -> String {
    // Parse `[-+]YYYYYY-MM-DDTHH:MM:SS[.fff]Z` (toISOString shape).
    let (sign, rest) = match iso.strip_prefix('-') {
        Some(r) => (-1i64, r),
        None => (1, iso.strip_prefix('+').unwrap_or(iso)),
    };
    let mut parts = rest.splitn(2, '-');
    let (Some(ystr), Some(tail)) = (parts.next(), parts.next()) else {
        return iso.to_string();
    };
    let Ok(year_abs) = ystr.parse::<i64>() else {
        return iso.to_string();
    };
    let year = sign * year_abs;
    let num = |s: &str| s.parse::<i64>().unwrap_or(0);
    let b = tail.as_bytes();
    if b.len() < 14 {
        return iso.to_string();
    }
    let (mo, d) = (num(&tail[0..2]), num(&tail[3..5]));
    let (h, mi, se) = (num(&tail[6..8]), num(&tail[9..11]), num(&tail[12..14]));
    // days_from_civil (Howard Hinnant), then epoch ms.
    let y = if mo <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let epoch_ms = (days * 86_400 + h * 3600 + mi * 60 + se) * 1000;
    const WD: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MO: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let fmt_year = |y: i64| {
        if (0..=9999).contains(&y) {
            format!("{y:04}")
        } else if (-9999..0).contains(&y) {
            format!("-{:04}", -y)
        } else {
            y.to_string()
        }
    };
    if let Some(dt) = chrono::DateTime::from_timestamp_millis(epoch_ms) {
        use chrono::{Datelike, Timelike};
        let local = dt.with_timezone(&chrono::Local);
        let off = local.offset().local_minus_utc();
        let (sign_c, aoff) = if off < 0 { ('-', -off) } else { ('+', off) };
        let zone_name = if off == 0 {
            "Coordinated Universal Time".to_string()
        } else {
            local.format("%Z").to_string()
        };
        return format!(
            "{} {} {:02} {} {:02}:{:02}:{:02} GMT{}{:02}{:02} ({})",
            WD[local.weekday().num_days_from_sunday() as usize],
            MO[(local.month() - 1) as usize],
            local.day(),
            fmt_year(i64::from(local.year())),
            local.hour(),
            local.minute(),
            local.second(),
            sign_c,
            aoff / 3600,
            (aoff % 3600) / 60,
            zone_name
        );
    }
    // Outside chrono's range: render in UTC (offset 0 name is exact).
    let wd = (days + 4).rem_euclid(7) as usize;
    format!(
        "{} {} {:02} {} {:02}:{:02}:{:02} GMT+0000 (Coordinated Universal Time)",
        WD[wd],
        MO[(mo.clamp(1, 12) - 1) as usize],
        d,
        fmt_year(year),
        h,
        mi,
        se
    )
}

#[cfg(test)]
mod unknown_triage_tests {
    use super::*;

    #[test]
    fn date_key_to_string_is_date_tostring() {
        // A Date used as a key/array element stringifies via
        // Date.prototype.toString, not "[object Date]".
        let out = to_string_units(&serde_json::json!({"$date": "Invalid"}));
        assert_eq!(String::from_utf16_lossy(&out), "Invalid Date");
        let out = to_string_units(&serde_json::json!({"$date": "+275760-01-02T03:04:05.000Z"}));
        assert_eq!(
            String::from_utf16_lossy(&out),
            "Wed Jan 02 275760 03:04:05 GMT+0000 (Coordinated Universal Time)"
        );
        let key = prop_key(&serde_json::json!({"$date": "Invalid"}));
        assert_eq!(String::from_utf16_lossy(&key), "Invalid Date");
    }
}
