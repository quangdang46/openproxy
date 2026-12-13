#![forbid(unsafe_code)]

//! AWS credential helpers — real-Rust port of the sync exports of
//! 9router `open-sse/shared/awsCredentials.js`, migrated off the
//! adapter at `js/9router/open-sse/shared/awsCredentials.js` (the
//! async `resolveAwsCredentials` SDK/cache path and
//! `clearAwsCredentialCache` stay JS-side and are not part of this
//! crate).
//!
//! Semantics, mirroring the recorded JS original:
//! - [`detect_credential_mode`] — `credentials?.providerSpecificData
//!   || {}` truthy → reads `.profile`; truthy →
//!   [`CredentialMode::Profile`], else [`CredentialMode::Static`].
//! - [`resolve_region`] — first *truthy* candidate wins, in order:
//!   `credentials.providerSpecificData.region`, `AWS_REGION`,
//!   `AWS_DEFAULT_REGION`, then the built-in `"us-east-1"`. Strings
//!   are JS-`trim`med (full JS whitespace set over UTF-16 units) and
//!   must match `^[a-z0-9][a-z0-9-]{0,30}$` (1–31 UTF-16 units);
//!   anything else raises `Invalid AWS region <JSON.stringify(raw)>
//!   from <source>. <tail>`.
//!
//! `env` is `Option<&Value>`: `None` reads the process environment
//! (`std::env`, the same block `process.env` wraps); `Some` reads the
//! two keys off a plain object (JS `env.AWS_REGION` is *not*
//! optional-chained — a `null` env throws a TypeError, unrepresentable
//! in the typed domain and documented below).
//!
//! API; `tests/unit.rs` covers the domain semantics.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **Plain-JSON domain.** Wire-marker objects (`{"$undefined":…}`,
//!   `{"$num":…}`, `{"$utf16":…}`, `{"$bytes":…}`, `{"$map":…}`,
//!   `{"$set":…}`, `{"$date":…}`, `{"$bigint":…}`, `{"$aliasproto":…}`)
//!   as ordinary objects. Recorded cases containing markers are
//!   skipped and counted.
//! - **`env: null`** throws `TypeError: Cannot read properties of
//!   null` in JS; `Option` cannot express `null` — such recorded cases
//!   are skipped.
//! - **`undefined` members** model as absent keys / `None`.
//! - **Error-message `JSON.stringify`** is reproduced for the plain
//!   JSON domain (JS number formatting via `js-bridge`, JS string
//!   escaping); `BigInt` raw regions (marker-only) are unrepresentable.
//! - **Non-UTF8 process env vars** read as `None` (JS would surface
//!   them as strings); not reachable from recorded cases.
//!
//! ## Transition artifacts
//!
//! port-format scaffold, compiled only under the non-default
//! `js/9router/open-sse/shared/awsCredentials.js` keep working during
//! the JS→Rust transition. The scaffold is slated for deletion — see
//! the feature comment in `Cargo.toml`.

// module retains the scaffold's `unsafe` buffer access, so the crate
// cannot carry `#![forbid(unsafe_code)]` until that feature is deleted.

use serde_json::Value;

// ---- JS-semantics helpers (plain JSON only) --------------------------------

/// JS truthiness for plain JSON values.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `obj?.key` — nullish short-circuits; primitives yield `None`
/// (boxed property reads find nothing this module touches).
fn opt_chain<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v.is_null() {
        return None;
    }
    prop(v, key)
}

/// `obj.key` on plain objects only.
fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key),
        _ => None,
    }
}

// ---- JS trim (UTF-16 whitespace set) ----------------------------------------

/// `String.prototype.trim`'s whitespace set as `char`s (all BMP).
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{0020}'
            | '\u{0009}'
            | '\u{000a}'
            | '\u{000d}'
            | '\u{000b}'
            | '\u{000c}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim_str(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

// ---- JSON.stringify for the plain-JSON domain -------------------------------

/// `JSON.stringify(v)` for plain JSON values, reproducing V8 output:
/// JS number formatting (`1e+21`, `-0` → `0`), JS string escaping.
fn js_json_stringify(v: &Value) -> String {
    let mut out = String::new();
    js_json_write(v, &mut out);
    out
}

fn js_json_write(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.is_nan() || f.is_infinite() {
                out.push_str("null");
            } else {
                out.push_str(&js_values::js::number_to_string(f));
            }
        }
        Value::String(s) => js_json_quote_str(s, out),
        Value::Array(arr) => {
            out.push('[');
            for (i, x) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                js_json_write(x, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            let mut first = true;
            for (k, x) in o {
                if !first {
                    out.push(',');
                }
                first = false;
                js_json_quote_str(k, out);
                out.push(':');
                js_json_write(x, out);
            }
            out.push('}');
        }
    }
}

fn js_json_quote_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

// ---- public API ---------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialMode {
    /// `providerSpecificData.profile` is truthy.
    Profile,
    /// Otherwise.
    Static,
}

impl CredentialMode {
    /// The JS string result (`"profile"` / `"static"`).
    pub fn as_str(&self) -> &'static str {
        match self {
            CredentialMode::Profile => "profile",
            CredentialMode::Static => "static",
        }
    }
}

/// `detectCredentialMode(credentials)`.
pub fn detect_credential_mode(credentials: &Value) -> CredentialMode {
    // `credentials?.providerSpecificData || {}`
    let psd_raw = opt_chain(credentials, "providerSpecificData");
    let psd = match psd_raw {
        Some(v) if js_truthy(v) => v,
        _ => return CredentialMode::Static, // {} has no truthy profile
    };
    // `psd.profile` truthy → "profile".
    match prop(psd, "profile") {
        Some(p) if js_truthy(p) => CredentialMode::Profile,
        _ => CredentialMode::Static,
    }
}

const REGION_ERR_TAIL: &str = " A region looks like \"us-east-1\": lowercase letters, digits and hyphens only. It is used to build the Bedrock hostname, so anything else is rejected rather than sent to an unintended host.";

/// `resolveRegion(credentials, env = process.env)`.
///
/// `env`: `None` reads `AWS_REGION`/`AWS_DEFAULT_REGION` from the
/// process environment; `Some(&Value)` reads them off a plain object.
pub fn resolve_region(credentials: &Value, env: Option<&Value>) -> Result<String, String> {
    // `credentials?.providerSpecificData?.region` (safe-chained).
    let psd = opt_chain(credentials, "providerSpecificData");
    let psd_region = psd.and_then(|p| opt_chain(p, "region"));

    // `env.AWS_REGION` / `env.AWS_DEFAULT_REGION` — non-optional reads.
    let (aws_region, aws_default) = match env {
        None => (
            std::env::var("AWS_REGION").ok().map(Value::String),
            std::env::var("AWS_DEFAULT_REGION").ok().map(Value::String),
        ),
        Some(e) => (
            prop(e, "AWS_REGION").cloned(),
            prop(e, "AWS_DEFAULT_REGION").cloned(),
        ),
    };

    let candidates: [(&str, Option<Value>); 4] = [
        ("providerSpecificData.region", psd_region.cloned()),
        ("the AWS_REGION environment variable", aws_region),
        ("the AWS_DEFAULT_REGION environment variable", aws_default),
        (
            "the built-in default",
            Some(Value::String("us-east-1".into())),
        ),
    ];
    // First TRUTHY raw value; the built-in default is always truthy.
    let mut found: Option<(Value, &str)> = None;
    for (source, v) in &candidates {
        if let Some(v) = v
            && js_truthy(v)
        {
            found = Some((v.clone(), *source));
            break;
        }
    }
    let (raw_region, source) = found.unwrap_or((Value::Null, ""));

    // `typeof rawRegion === "string" ? rawRegion.trim() : rawRegion`
    let trimmed = match &raw_region {
        Value::String(s) => Value::String(js_trim_str(s).to_string()),
        other => other.clone(),
    };

    // `/^[a-z0-9][a-z0-9-]{0,30}$/` on the trimmed UTF-16 units.
    let valid = match &trimmed {
        Value::String(s) => {
            let units: Vec<u16> = s.encode_utf16().collect();
            let is_lower_alnum = |c: u16| (0x61..=0x7a).contains(&c) || (0x30..=0x39).contains(&c);
            let is_region_char = |c: u16| is_lower_alnum(c) || c == b'-' as u16;
            (1..=31).contains(&units.len())
                && is_lower_alnum(units[0])
                && units[1..].iter().all(|&c| is_region_char(c))
        }
        _ => false,
    };

    if !valid {
        return Err(format!(
            "Invalid AWS region {} from {source}.{REGION_ERR_TAIL}",
            js_json_stringify(&raw_region)
        ));
    }
    match trimmed {
        Value::String(s) => Ok(s),
        _ => unreachable!(),
    }
}

/// Resolved AWS credentials + region (`resolveAwsCredentials`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAwsCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    pub region: String,
    pub mode: CredentialMode,
}

fn psd_str(credentials: &Value, key: &str) -> Option<String> {
    credentials
        .get("providerSpecificData")
        .and_then(|p| p.get(key))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Minimal AWS INI profile read (`~/.aws/credentials`, then
/// `~/.aws/config` `[profile name]`): static keys + session token.
/// SSO / credential_process / assume-role chains are NOT executed
/// (no subprocess from a validate probe) — honest error naming the
/// fix, mirroring the oracle's SSO hint.
fn read_profile_credentials(
    profile: &str,
    home: &std::path::Path,
) -> Result<(String, String, Option<String>), String> {
    if profile.is_empty()
        || profile.len() > 64
        || !profile
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " _-@+.%:".contains(c))
    {
        return Err(format!(
            "Invalid AWS profile name {profile:?}. Use the profile's name as it appears in ~/.aws/config or ~/.aws/credentials: letters, digits, spaces and _ - @ + . % :, up to 64 characters."
        ));
    }
    for (file, section) in [
        (home.join(".aws").join("credentials"), profile.to_string()),
        (
            home.join(".aws").join("config"),
            format!("profile {profile}"),
        ),
        (home.join(".aws").join("config"), profile.to_string()),
    ] {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let mut in_section = false;
        let (mut ak, mut sk, mut token, mut sso) = (None, None, None, false);
        for line in text.lines() {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') {
                in_section = t[1..t.len() - 1].trim() == section;
                continue;
            }
            if !in_section {
                continue;
            }
            if let Some((k, v)) = t.split_once('=') {
                match k.trim() {
                    "aws_access_key_id" => ak = Some(v.trim().to_string()),
                    "aws_secret_access_key" => sk = Some(v.trim().to_string()),
                    "aws_session_token" => token = Some(v.trim().to_string()),
                    "sso_start_url" | "sso_account_id" | "credential_process" | "role_arn" => {
                        sso = true
                    }
                    _ => {}
                }
            }
        }
        if let (Some(ak), Some(sk)) = (ak, sk) {
            return Ok((ak, sk, token));
        }
        if sso {
            return Err(format!(
                "AWS profile \"{profile}\" uses SSO/assume-role/credential_process, which this probe does not execute. Run: aws sso login --profile {profile}, or switch this connection to static accessKeyId/secretAccessKey credentials."
            ));
        }
    }
    Err(format!(
        "AWS profile \"{profile}\" resolved without usable credentials. Check that the profile exists in ~/.aws/config and grants Bedrock access."
    ))
}

/// `resolveAwsCredentials(credentials)` (`awsCredentials.js`):
/// profile mode wins; static mode reads psd.accessKeyId + apiKey
/// secret (+ optional sessionToken, ASIA guard).
pub fn resolve_aws_credentials(credentials: &Value) -> Result<ResolvedAwsCredentials, String> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    resolve_aws_credentials_in(credentials, &home)
}

pub fn resolve_aws_credentials_in(
    credentials: &Value,
    home: &std::path::Path,
) -> Result<ResolvedAwsCredentials, String> {
    let region = resolve_region(credentials, None)?;
    let mode = detect_credential_mode(credentials);
    let (access_key_id, secret_access_key, session_token) = match mode {
        CredentialMode::Profile => {
            let profile = psd_str(credentials, "profile").unwrap_or_default();
            read_profile_credentials(&profile, home)?
        }
        CredentialMode::Static => {
            let access_key_id = psd_str(credentials, "accessKeyId");
            let secret = credentials
                .get("apiKey")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let (Some(ak), Some(sk)) = (access_key_id, secret) else {
                return Err(
                    "Bedrock static credentials are incomplete. Set the AWS secret access key as the provider API key and providerSpecificData.accessKeyId to the AWS access key id, or set providerSpecificData.profile to use a local AWS profile instead."
                        .to_string(),
                );
            };
            let token = psd_str(credentials, "sessionToken");
            if ak.starts_with("ASIA") && token.is_none() {
                return Err(
                    "This looks like a temporary AWS access key (ASIA…) but no sessionToken was provided. Add providerSpecificData.sessionToken, or use providerSpecificData.profile so credentials are resolved and refreshed automatically."
                        .to_string(),
                );
            }
            (ak, sk, token)
        }
    };
    Ok(ResolvedAwsCredentials {
        access_key_id,
        secret_access_key,
        session_token,
        region,
        mode,
    })
}
