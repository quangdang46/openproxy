#![forbid(unsafe_code)]

//! Secret redaction for log lines and locally-composed error
//! messages.
//!
//! Error strings in this gateway routinely embed text we do not
//! control: reqwest errors carry the full upstream URL (Gemini
//! auth rides in `?key=…`), upstream error bodies echo the
//! provider credential back (`Incorrect API key provided:
//! sk-…`), and OAuth refresh failures carry token-endpoint
//! responses. Anything interpolated into an `eprintln!` or an
//! error envelope must pass through [`redact_secrets`] first.
//!
//! This is a defense-in-depth scrubber, not a parser: it
//! recognizes the shapes secrets actually take in those strings
//! —
//! - `Authorization:` / `Cookie:` / `x-api-key:` style header
//!   lines and JSON/kv assignments for sensitive field names
//!   (`apiKey`, `accessToken`, `password`, `clientSecret`, …),
//! - `Bearer …` / `Basic …` credentials anywhere in text,
//! - URL userinfo (`scheme://user:pass@host`) and sensitive
//!   query/form parameters (`?key=`, `access_token=`, …),
//! - well-known token prefixes (`sk-…`, `ghp_…`, `AKIA…`,
//!   `AIza…`, `xoxb-…`, …) and JWTs (`eyJ….….…`),
//! - PEM private-key blocks.
//!
//! Non-secret text is preserved byte-for-byte, and redaction is
//! idempotent (`[redacted]` never re-matches). Deliberately NOT
//! redacted: token *counts* (`promptTokens`, `max_tokens`),
//! `token_type`, model names, and other lookalikes — the
//! sensitive-name match is exact after removing `-`/`_`.

const REDACTED: &str = "[redacted]";

/// Sensitive assignment names, normalized (lowercase, `-`/`_`
/// removed) so `apiKey`, `api-key`, and `api_key` all match.
const SENSITIVE_NAMES: &[&str] = &[
    "authorization",
    "proxyauthorization",
    "xapikey",
    "apikey",
    "cookie",
    "setcookie",
    "password",
    "passwd",
    "newpassword",
    "currentpassword",
    "oldpassword",
    "secret",
    "clientsecret",
    "oidcclientsecret",
    "appsecret",
    "secretkey",
    "privatekey",
    "accesskey",
    "sessionkey",
    "token",
    "accesstoken",
    "refreshtoken",
    "idtoken",
    "authtoken",
    "sessiontoken",
    "csrftoken",
    "x9rclitoken",
    "x9rpeertoken",
];

/// Names whose value runs to end-of-line (cookie jars and auth
/// headers contain spaces/semicolons, so a token scan would
/// leak the tail).
const LINE_VALUE_NAMES: &[&str] = &["authorization", "proxyauthorization", "cookie", "setcookie"];

/// Sensitive query/form parameter names (normalized as above).
/// `key`/`code`/`auth` are only sensitive in this `name=value`
/// parameter position, never as bare assignment names.
const SENSITIVE_PARAMS: &[&str] = &[
    "key",
    "apikey",
    "xapikey",
    "accesskey",
    "token",
    "accesstoken",
    "refreshtoken",
    "idtoken",
    "authtoken",
    "auth",
    "password",
    "secret",
    "clientsecret",
    "code",
    "signature",
    "sig",
];

fn normalize(name: &[u8]) -> String {
    name.iter()
        .filter(|b| **b != b'-' && **b != b'_')
        .map(|b| b.to_ascii_lowercase() as char)
        .collect()
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// Bytes that can appear inside an unquoted secret value.
/// Non-ASCII bytes count as value bytes so a UTF-8 secret is
/// consumed whole instead of leaking its tail.
fn is_value_byte(b: u8) -> bool {
    b >= 0x80
        || b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'-' | b'_' | b'.' | b'~' | b'+' | b'/' | b'=' | b':' | b'@' | b'%' | b'!'
        )
}

fn starts_with_ci(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len() && haystack[..needle.len()].eq_ignore_ascii_case(needle)
}

/// Scrub secrets from `text`. See module docs for the shapes
/// covered. Returns the input unchanged (as a fresh `String`)
/// when nothing matches.
pub fn redact_secrets(text: &str) -> String {
    let mut out = redact_pem_blocks(text.as_bytes());
    out = redact_url_userinfo(&out);
    out = redact_params(&out);
    out = redact_assignments(&out);
    out = redact_auth_schemes(&out);
    out = redact_known_tokens(&out);
    // Every pass copies non-ASCII bytes verbatim and only
    // replaces ASCII runs, so the result is still valid UTF-8.
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

fn redact_pem_blocks(input: &[u8]) -> Vec<u8> {
    const BEGIN: &[u8] = b"-----BEGIN ";
    const KEY: &[u8] = b"PRIVATE KEY-----";
    const END: &[u8] = b"-----END ";
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if starts_with_ci(&input[i..], BEGIN) {
            // Header line: `-----BEGIN <words> PRIVATE KEY-----`.
            let line_end = input[i..]
                .iter()
                .position(|b| *b == b'\n')
                .map_or(input.len(), |p| i + p);
            if input[i..line_end]
                .windows(KEY.len())
                .any(|w| w.eq_ignore_ascii_case(KEY))
            {
                out.extend_from_slice(&input[i..line_end]);
                out.extend_from_slice(b"\n");
                out.extend_from_slice(REDACTED.as_bytes());
                // Skip to the END line (or EOF if truncated).
                let mut j = line_end;
                while j < input.len() && !starts_with_ci(&input[j..], END) {
                    j += 1;
                }
                if j < input.len() {
                    out.extend_from_slice(b"\n");
                    i = j;
                } else {
                    i = input.len();
                }
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

fn redact_url_userinfo(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i..].starts_with(b"://") {
            out.extend_from_slice(b"://");
            i += 3;
            // Authority runs to the first path/query/fragment or
            // whitespace/quote delimiter.
            let auth_start = i;
            while i < input.len()
                && !matches!(
                    input[i],
                    b'/' | b'?' | b'#' | b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\''
                )
            {
                i += 1;
            }
            let authority = &input[auth_start..i];
            match authority.iter().rposition(|b| *b == b'@') {
                Some(at) if at > 0 => {
                    out.extend_from_slice(REDACTED.as_bytes());
                    out.extend_from_slice(&authority[at..]);
                }
                _ => out.extend_from_slice(authority),
            }
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

/// `?key=value`, `&access_token=value`, form bodies: a sensitive
/// parameter name immediately followed by `=`.
fn redact_params(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if matches!(input[i], b'?' | b'&') {
            let name_start = i + 1;
            let mut j = name_start;
            while j < input.len() && is_name_byte(input[j]) {
                j += 1;
            }
            if j > name_start
                && j < input.len()
                && input[j] == b'='
                && SENSITIVE_PARAMS.contains(&normalize(&input[name_start..j]).as_str())
            {
                out.extend_from_slice(&input[i..=j]);
                out.extend_from_slice(REDACTED.as_bytes());
                // Value runs to the next parameter/fragment or
                // whitespace/quote delimiter.
                let mut k = j + 1;
                while k < input.len()
                    && !matches!(
                        input[k],
                        b'&' | b'#' | b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b')'
                    )
                {
                    k += 1;
                }
                i = k;
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

/// Header lines, JSON fields, and `name=value` / `name: value`
/// assignments for sensitive names. The name may be quoted
/// (`"apiKey": "…"`).
fn redact_assignments(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        // Candidate name start: letter, not preceded by a name
        // byte (so `xapikey` inside a longer identifier, or the
        // tail of a word, never matches).
        let prev_ok = i == 0 || !is_name_byte(input[i - 1]);
        if prev_ok && input[i].is_ascii_alphabetic() {
            let name_start = i;
            let mut j = i;
            while j < input.len() && is_name_byte(input[j]) {
                j += 1;
            }
            let normalized = normalize(&input[name_start..j]);
            if SENSITIVE_NAMES.contains(&normalized.as_str()) {
                // Optional closing quote, spaces, then `:` or `=`.
                let mut k = j;
                if k < input.len() && matches!(input[k], b'"' | b'\'') {
                    k += 1;
                }
                while k < input.len() && matches!(input[k], b' ' | b'\t') {
                    k += 1;
                }
                if k < input.len() && matches!(input[k], b':' | b'=') {
                    let mut v = k + 1;
                    while v < input.len() && matches!(input[v], b' ' | b'\t') {
                        v += 1;
                    }
                    // Already-redacted or empty values stay put.
                    if v < input.len()
                        && !input[v..].starts_with(REDACTED.as_bytes())
                        && !matches!(input[v], b'\n' | b'\r' | b',' | b'}' | b']')
                    {
                        out.extend_from_slice(&input[name_start..v]);
                        out.extend_from_slice(REDACTED.as_bytes());
                        i = skip_value(input, v, LINE_VALUE_NAMES.contains(&normalized.as_str()));
                        continue;
                    }
                }
            }
            out.extend_from_slice(&input[name_start..j]);
            i = j;
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

/// Index just past the value starting at `v`.
fn skip_value(input: &[u8], v: usize, to_eol: bool) -> usize {
    if to_eol {
        let mut k = v;
        while k < input.len() && !matches!(input[k], b'\n' | b'\r') {
            k += 1;
        }
        return k;
    }
    if matches!(input[v], b'"' | b'\'') {
        let quote = input[v];
        let mut k = v + 1;
        while k < input.len() && input[k] != quote && input[k] != b'\n' {
            // JSON escape: `\"` does not end the string.
            if input[k] == b'\\' && k + 1 < input.len() {
                k += 1;
            }
            k += 1;
        }
        // Consume the closing quote too; the replacement is
        // unquoted `[redacted]`, which stays valid-ish in both
        // log text and re-serialized JSON error messages.
        return if k < input.len() && input[k] == quote {
            k + 1
        } else {
            k
        };
    }
    let mut k = v;
    while k < input.len() && is_value_byte(input[k]) {
        k += 1;
    }
    // A value of pure punctuation (e.g. `token: -`) is not a
    // secret; but we already emitted the replacement, so
    // consuming it is harmless either way.
    k.max(v + 1).min(input.len())
}

/// `Bearer <token>` / `Basic <token>` anywhere in text.
fn redact_auth_schemes(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let prev_ok = i == 0 || !input[i - 1].is_ascii_alphanumeric();
        let scheme_len = if prev_ok && starts_with_ci(&input[i..], b"bearer") {
            Some(6)
        } else if prev_ok && starts_with_ci(&input[i..], b"basic") {
            Some(5)
        } else {
            None
        };
        if let Some(len) = scheme_len {
            let mut v = i + len;
            // Scheme must be a whole word followed by spaces and
            // a token of at least 8 credential characters (so
            // prose like "basic auth is …" is untouched).
            if v < input.len() && matches!(input[v], b' ' | b'\t') {
                while v < input.len() && matches!(input[v], b' ' | b'\t') {
                    v += 1;
                }
                let mut k = v;
                while k < input.len()
                    && (input[k].is_ascii_alphanumeric()
                        || matches!(input[k], b'-' | b'_' | b'.' | b'~' | b'+' | b'/'))
                {
                    k += 1;
                }
                // Base64 padding only: an interior `=` means
                // this was `token_type=Bearer model=…`, not a
                // credential.
                while k < input.len() && input[k] == b'=' {
                    k += 1;
                }
                if k - v >= 8 {
                    out.extend_from_slice(&input[i..v]);
                    out.extend_from_slice(REDACTED.as_bytes());
                    i = k;
                    continue;
                }
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

/// Well-known credential prefixes and JWTs. `(prefix, minimum
/// tail length in token characters)`.
const KNOWN_PREFIXES: &[(&[u8], usize)] = &[
    (b"sk-ant-", 8),
    (b"sk-proj-", 8),
    (b"sk-", 10),
    (b"github_pat_", 16),
    (b"ghp_", 16),
    (b"gho_", 16),
    (b"ghu_", 16),
    (b"ghs_", 16),
    (b"ghr_", 16),
    (b"glpat-", 16),
    (b"xoxb-", 10),
    (b"xoxp-", 10),
    (b"xoxa-", 10),
    (b"xoxr-", 10),
    (b"xoxs-", 10),
    (b"AIza", 20),
    (b"hf_", 20),
];

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')
}

fn redact_known_tokens(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let prev_ok = i == 0 || !is_token_byte(input[i - 1]);
        if prev_ok {
            // AWS access key id: AKIA + 16 uppercase/digits.
            if input[i..].starts_with(b"AKIA")
                && input.len() - i >= 20
                && input[i + 4..i + 20]
                    .iter()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                out.extend_from_slice(REDACTED.as_bytes());
                i += 20;
                continue;
            }
            // JWT: eyJ<seg>.<seg>.<seg>.
            if input[i..].starts_with(b"eyJ")
                && let Some(end) = jwt_end(input, i)
            {
                out.extend_from_slice(REDACTED.as_bytes());
                i = end;
                continue;
            }
            let mut matched = false;
            for (prefix, min_tail) in KNOWN_PREFIXES {
                if input[i..].starts_with(prefix) {
                    let mut k = i + prefix.len();
                    while k < input.len() && is_token_byte(input[k]) {
                        k += 1;
                    }
                    if k - (i + prefix.len()) >= *min_tail {
                        out.extend_from_slice(REDACTED.as_bytes());
                        i = k;
                        matched = true;
                    }
                    break;
                }
            }
            if matched {
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

fn jwt_end(input: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    for segment in 0..3 {
        let seg_start = i;
        while i < input.len() && is_token_byte(input[i]) {
            i += 1;
        }
        if i - seg_start < 8 {
            return None;
        }
        if segment < 2 {
            if i >= input.len() || input[i] != b'.' {
                return None;
            }
            i += 1;
        }
    }
    Some(i)
}

#[cfg(test)]
mod tests {
    use super::redact_secrets;

    #[test]
    fn bearer_and_basic_credentials() {
        assert_eq!(
            redact_secrets("Authorization: Bearer abcdefgh12345678 failed"),
            "Authorization: [redacted]"
        );
        assert_eq!(
            redact_secrets("sent bearer abcdefgh12345678 upstream"),
            "sent bearer [redacted] upstream"
        );
        assert_eq!(
            redact_secrets("Basic dXNlcjpwYXNzd29yZA=="),
            "Basic [redacted]"
        );
        // Prose is untouched.
        assert_eq!(
            redact_secrets("basic auth is not configured"),
            "basic auth is not configured"
        );
    }

    #[test]
    fn header_and_json_assignments() {
        assert_eq!(
            redact_secrets("x-api-key: super-secret-value"),
            "x-api-key: [redacted]"
        );
        assert_eq!(
            redact_secrets(r#"{"apiKey":"sk-live-1234567890","model":"gpt-4o"}"#),
            r#"{"apiKey":[redacted],"model":"gpt-4o"}"#
        );
        assert_eq!(
            redact_secrets(r#"{"accessToken": "ya29.abc", "refresh_token":"1//xyz"}"#),
            r#"{"accessToken": [redacted], "refresh_token":[redacted]}"#
        );
        assert_eq!(
            redact_secrets("password=hunter2secret&user=alice"),
            "password=[redacted]&user=alice"
        );
        assert_eq!(
            redact_secrets("Cookie: auth_token=eyJhbGciOiJIUzI1NiJ9.payload.sig; other=1"),
            "Cookie: [redacted]"
        );
        assert_eq!(
            redact_secrets("set-cookie: session=abc123; HttpOnly"),
            "set-cookie: [redacted]"
        );
    }

    #[test]
    fn lookalikes_are_preserved() {
        let text = "promptTokens=120 max_tokens: 4096 token_type=Bearer model=sk-model-x";
        assert_eq!(redact_secrets(text), text);
        assert_eq!(
            redact_secrets("token count for provider openai: 42"),
            "token count for provider openai: 42"
        );
    }

    #[test]
    fn urls_userinfo_and_query_params() {
        assert_eq!(
            redact_secrets(
                "error sending request for url (https://generativelanguage.googleapis.com/v1/models?key=AIzaSyD123456789012345678901234567890)"
            ),
            "error sending request for url (https://generativelanguage.googleapis.com/v1/models?key=[redacted])"
        );
        assert_eq!(
            redact_secrets(
                "GET https://user:p%40ss@proxy.example:8080/v1?model=x&access_token=abc123"
            ),
            "GET https://[redacted]@proxy.example:8080/v1?model=x&access_token=[redacted]"
        );
        assert_eq!(
            redact_secrets("callback http://localhost:9/cb?code=oauth-code-123&state=ok"),
            "callback http://localhost:9/cb?code=[redacted]&state=ok"
        );
        // Ordinary URLs survive.
        let url = "https://api.openai.com/v1/chat/completions";
        assert_eq!(redact_secrets(url), url);
    }

    #[test]
    fn known_token_shapes_and_jwt() {
        assert_eq!(
            redact_secrets("Incorrect API key provided: sk-proj-abcdefgh12345678."),
            "Incorrect API key provided: [redacted]."
        );
        assert_eq!(
            redact_secrets("key sk-ant-api03-abcdefgh12345678 rejected"),
            "key [redacted] rejected"
        );
        assert_eq!(
            redact_secrets("ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
            "[redacted]"
        );
        assert_eq!(redact_secrets("AKIAIOSFODNN7EXAMPLE"), "[redacted]");
        assert_eq!(
            redact_secrets(
                "jwt eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signaturepart123 end"
            ),
            "jwt [redacted] end"
        );
    }

    #[test]
    fn pem_private_key_block() {
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAsecret\nmore secret\n-----END RSA PRIVATE KEY-----";
        assert_eq!(
            redact_secrets(pem),
            "-----BEGIN RSA PRIVATE KEY-----\n[redacted]\n-----END RSA PRIVATE KEY-----"
        );
    }

    #[test]
    fn idempotent_and_plain_text_unchanged() {
        let once = redact_secrets("Authorization: Bearer abcdefgh12345678 ?key=abc123");
        assert_eq!(redact_secrets(&once), once);
        let plain = "Live model fetch failed for openai: timed out after 8s (model gpt-4o)";
        assert_eq!(redact_secrets(plain), plain);
        assert_eq!(redact_secrets(""), "");
    }
}
