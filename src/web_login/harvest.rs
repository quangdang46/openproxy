//! Cookie/localStorage harvest — port of `harvest()`, `findCookieValue()`
//! and `matchesDomain()` from `open-sse/services/webLogin.js` (9router).
//!
//! The harvest itself is pure: the browser layer supplies the cookie list
//! (already domain-unfiltered is fine — filtering happens here) and the
//! localStorage values it managed to read, so every rule below is unit
//! testable without a browser.

use std::collections::HashMap;

use crate::web_login::config::{CredentialFrom, SourceType, WebLoginConfig};

/// Minimal cookie shape — decoupled from `chromiumoxide_cdp`'s `Cookie` so
/// the domain filter / jar / header logic stays testable.
#[derive(Debug, Clone)]
pub struct CookieRecord {
    pub name: String,
    pub value: String,
    pub domain: String,
}

/// `matchesDomain(cookieDomain, cookie)` (webLogin.js:30-34): strip a
/// leading dot, lowercase, then exact or `.<want>` suffix match. An empty
/// `want` matches everything.
pub fn matches_domain(config_domain: &str, cookie_domain: &str) -> bool {
    let want = config_domain.trim_start_matches('.').to_lowercase();
    let host = cookie_domain.trim_start_matches('.').to_lowercase();
    want.is_empty() || host == want || host.ends_with(&format!(".{want}"))
}

/// `findCookieValue(jar, source)` (webLogin.js:37-53): direct value first,
/// then the joined `.0/.1/…` chunks (NextAuth/Supabase split large values).
/// `jar` is name → value for cookies already filtered by `cookieDomain`.
pub fn find_cookie_value(
    jar: &HashMap<String, String>,
    name: &str,
    alt_names: &[String],
) -> Option<String> {
    for candidate in std::iter::once(name).chain(alt_names.iter().map(String::as_str)) {
        if candidate.is_empty() {
            continue;
        }
        if let Some(direct) = jar.get(candidate) {
            return Some(direct.clone());
        }
        // Chunked form: `<name>.0`, `<name>.1`, … joined in index order.
        let mut chunks: Vec<(usize, &str)> = jar
            .iter()
            .filter_map(|(cookie_name, value)| {
                let suffix = cookie_name.strip_prefix(&format!("{candidate}."))?;
                let idx: usize = suffix.parse().ok()?;
                // `Number(cookieName.split(".").pop())` in JS only accepts a
                // pure integer suffix; `usize::parse` matches that.
                Some((idx, value.as_str()))
            })
            .collect();
        chunks.sort_by_key(|(idx, _)| *idx);
        if !chunks.is_empty() {
            // JS walks `for (let i = 0; chunks.has(i); i++)` — stops at the
            // first gap, so a missing `.1` truncates rather than skipping.
            let mut joined = String::new();
            let mut expected = 0usize;
            for (idx, value) in chunks {
                if idx != expected {
                    break;
                }
                joined.push_str(value);
                expected += 1;
            }
            if !joined.is_empty() || expected > 0 {
                return Some(joined);
            }
        }
    }
    None
}

/// The `ready` gate + `cookieHeader` half of `harvest()` — everything after
/// the browser has produced `jar` and `local_storage_values`.
#[derive(Debug)]
pub struct Harvest {
    pub ready: bool,
    pub cookie_header: String,
}

/// Port of `harvest(context, config)` (webLogin.js:60-101) once cookies and
/// localStorage values are in hand.
///
/// - `jar`: name → value for cookies matching `config.cookie_domain`.
/// - `local_storage_values`: name → value read from http(s) pages.
pub fn evaluate_harvest(
    config: &WebLoginConfig,
    jar: &HashMap<String, String>,
    domain_cookies: &[CookieRecord],
    local_storage_values: &HashMap<String, String>,
) -> Harvest {
    let ready = config.token_sources.iter().all(|source| {
        let value = match source.source_type {
            SourceType::Cookie => find_cookie_value(jar, &source.name, &source.alt_names),
            SourceType::LocalStorage => local_storage_values
                .get(&source.name)
                .filter(|v| !v.is_empty())
                .cloned(),
        };
        // Optional sources enrich the credential without gating completion.
        if source.optional {
            return true;
        }
        // JS `!value` — missing AND empty string both fail the gate.
        let Some(value) = value.filter(|v| !v.is_empty()) else {
            return false;
        };
        if let Some(validate) = source.validate_cookie {
            return validate(&value);
        }
        if let Some(validate) = source.validate_token {
            return validate(&value);
        }
        if let Some(validate) = config.validate_token {
            return validate(&value);
        }
        if let Some(validate) = config.validate_cookie {
            return validate(&value);
        }
        true
    });

    // Cookie header: cookies with a non-empty value, sorted by name,
    // `name=value` joined with "; ".
    let mut pairs: Vec<(&str, &str)> = domain_cookies
        .iter()
        .filter(|c| !c.value.is_empty())
        .map(|c| (c.name.as_str(), c.value.as_str()))
        .collect();
    // JS `localeCompare` — for the ASCII cookie names involved this is the
    // same ordering as byte-wise `cmp`.
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    let cookie_header = pairs
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ");

    Harvest {
        ready,
        cookie_header,
    }
}

/// The credential persisted for a successful login — port of the
/// `credentialFrom === "localStorageValue"` branch in `runLogin`
/// (webLogin.js:216-228): unwrap a JSON `{"value":…}` envelope when present,
/// otherwise keep the raw localStorage string.
pub fn local_storage_credential(
    local_storage_values: &HashMap<String, String>,
    config: &WebLoginConfig,
) -> Option<String> {
    let source = config.token_sources.first()?;
    let mut val = local_storage_values.get(&source.name)?.clone();
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&val) {
        if let Some(inner) = parsed.get("value").and_then(|v| v.as_str()) {
            val = inner.to_string();
        }
    }
    Some(val)
}

/// Which credential a finished harvest yields (cookie header or the
/// localStorage value), mirroring `runLogin`'s selection.
pub fn credential_for(
    config: &WebLoginConfig,
    harvest: &Harvest,
    local_storage_values: &HashMap<String, String>,
) -> Option<String> {
    match config.credential_from {
        CredentialFrom::CookieHeader => {
            if harvest.cookie_header.is_empty() {
                None
            } else {
                Some(harvest.cookie_header.clone())
            }
        }
        CredentialFrom::LocalStorageValue => local_storage_credential(local_storage_values, config),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_login::config::{TokenSource, WebLoginConfig};

    fn jar(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn domain_match_strips_leading_dot_and_suffixes() {
        assert!(matches_domain(".grok.com", ".grok.com"));
        assert!(matches_domain(".grok.com", "grok.com"));
        assert!(matches_domain(".grok.com", ".www.grok.com"));
        assert!(!matches_domain(".grok.com", ".evilgrok.com"));
        assert!(!matches_domain(".grok.com", ".notgrok.com"));
        assert!(matches_domain("", "anything.example"));
    }

    #[test]
    fn cookie_value_direct_and_chunked() {
        // Direct hit.
        let j = jar(&[("sso", "abc")]);
        assert_eq!(find_cookie_value(&j, "sso", &[]), Some("abc".to_string()));
        // NextAuth chunk reassembly.
        let j = jar(&[
            ("__Secure-next-auth.session-token.0", "part1"),
            ("__Secure-next-auth.session-token.1", "part2"),
            ("__Secure-next-auth.session-token.2", "part3"),
        ]);
        assert_eq!(
            find_cookie_value(&j, "__Secure-next-auth.session-token", &[]),
            Some("part1part2part3".to_string())
        );
        // Missing middle chunk truncates at the gap (JS `for i` loop).
        let j = jar(&[("tok.0", "a"), ("tok.2", "c")]);
        assert_eq!(find_cookie_value(&j, "tok", &[]), Some("a".to_string()));
        // Non-integer suffixes are ignored.
        let j = jar(&[("tok.x", "nope"), ("tok.0", "yes")]);
        assert_eq!(find_cookie_value(&j, "tok", &[]), Some("yes".to_string()));
        // alt_names fallback.
        let j = jar(&[("other", "v")]);
        assert_eq!(
            find_cookie_value(&j, "missing", &["other".to_string()]),
            Some("v".to_string())
        );
    }

    fn cookie_config() -> WebLoginConfig {
        WebLoginConfig {
            provider: "test",
            login_url: "https://example.com",
            cookie_domain: ".example.com",
            token_sources: vec![TokenSource::cookie("session")],
            credential_from: CredentialFrom::CookieHeader,
            validate_token: None,
            validate_cookie: None,
        }
    }

    #[test]
    fn ready_gate_and_header() {
        let config = cookie_config();
        let domain_cookies = vec![
            CookieRecord {
                name: "b".into(),
                value: "2".into(),
                domain: ".example.com".into(),
            },
            CookieRecord {
                name: "a".into(),
                value: "1".into(),
                domain: ".example.com".into(),
            },
            CookieRecord {
                name: "empty".into(),
                value: "".into(),
                domain: ".example.com".into(),
            },
        ];
        let j = jar(&[("session", "tok"), ("b", "2"), ("a", "1")]);
        let ls = HashMap::new();
        let h = evaluate_harvest(&config, &j, &domain_cookies, &ls);
        assert!(h.ready);
        // Sorted by name, empty-value cookie excluded.
        assert_eq!(h.cookie_header, "a=1; b=2");

        // Missing required token → not ready.
        let h = evaluate_harvest(&config, &jar(&[("a", "1")]), &domain_cookies, &ls);
        assert!(!h.ready);
    }

    #[test]
    fn optional_sources_do_not_gate() {
        let mut config = cookie_config();
        config.token_sources = vec![
            TokenSource::cookie("required"),
            TokenSource {
                optional: true,
                ..TokenSource::cookie("nice-to-have")
            },
        ];
        let j = jar(&[("required", "x")]);
        let h = evaluate_harvest(&config, &j, &[], &HashMap::new());
        assert!(h.ready);
    }

    #[test]
    fn local_storage_credential_unwraps_json() {
        let mut config = cookie_config();
        config.credential_from = CredentialFrom::LocalStorageValue;
        config.token_sources = vec![TokenSource::local_storage("userToken")];
        let mut ls = HashMap::new();
        ls.insert(
            "userToken".to_string(),
            "{\"value\":\"inner-token\",\"__version\":\"0\"}".to_string(),
        );
        assert_eq!(
            local_storage_credential(&ls, &config),
            Some("inner-token".to_string())
        );
        ls.insert("userToken".to_string(), "raw-token".to_string());
        assert_eq!(
            local_storage_credential(&ls, &config),
            Some("raw-token".to_string())
        );
    }
}
