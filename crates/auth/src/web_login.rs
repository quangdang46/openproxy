//! Web-login provider catalog (`webLoginConfig.js`). Row selection lives in `session`.

use serde_json::{Map, Value, json};

/// The `type` of a token source in a web-login config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenSourceKind {
    /// A browser cookie matching `cookieDomain`.
    Cookie,
    /// A `localStorage` entry.
    LocalStorage,
}

impl TokenSourceKind {
    /// The JS string ID used in `tokenSources[]`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cookie => "cookie",
            Self::LocalStorage => "localStorage",
        }
    }
}

/// One `tokenSources[]` entry of a config (`webLoginConfig.js:11-14` typedef).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSource {
    pub kind: TokenSourceKind,
    pub name: &'static str,
    /// JS `optional?: true` — non-optional sources are required for `ready`.
    pub optional: bool,
    /// JS `validateCookie` arrow function, as the recorder's `$function` marker.
    pub validate_cookie: Option<&'static str>,
}

impl TokenSource {
    const fn cookie(name: &'static str) -> Self {
        Self {
            kind: TokenSourceKind::Cookie,
            name,
            optional: false,
            validate_cookie: None,
        }
    }

    const fn optional_cookie(name: &'static str) -> Self {
        Self {
            kind: TokenSourceKind::Cookie,
            name,
            optional: true,
            validate_cookie: None,
        }
    }

    const fn local_storage(name: &'static str) -> Self {
        Self {
            kind: TokenSourceKind::LocalStorage,
            name,
            optional: false,
            validate_cookie: None,
        }
    }

    /// Serialize in the JS object's key order: `type`, `name`, then extras.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("type".into(), Value::String(self.kind.as_str().into()));
        m.insert("name".into(), Value::String(self.name.into()));
        if self.optional {
            m.insert("optional".into(), Value::Bool(true));
        }
        if let Some(name) = self.validate_cookie {
            m.insert("validateCookie".into(), json!({ "$function": name }));
        }
        Value::Object(m)
    }
}

/// One `WEB_LOGIN_CONFIGS` entry (`webLoginConfig.js:10-78`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebLoginConfig {
    pub login_url: &'static str,
    pub cookie_domain: &'static str,
    pub token_sources: Vec<TokenSource>,
    /// `credentialFrom` on deepseek-web only (`:50`).
    pub credential_from: Option<&'static str>,
    /// `validateToken` on deepseek-web only (`:52-61`), as a `$function` marker.
    pub validate_token: Option<&'static str>,
}

impl WebLoginConfig {
    /// Serialize in the JS object's key order: the three common fields,
    /// then `credentialFrom` and `validateToken` where present.
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("loginUrl".into(), Value::String(self.login_url.into()));
        m.insert(
            "cookieDomain".into(),
            Value::String(self.cookie_domain.into()),
        );
        m.insert(
            "tokenSources".into(),
            Value::Array(
                self.token_sources
                    .iter()
                    .map(TokenSource::to_value)
                    .collect(),
            ),
        );
        if let Some(v) = self.credential_from {
            m.insert("credentialFrom".into(), Value::String(v.into()));
        }
        if let Some(name) = self.validate_token {
            m.insert("validateToken".into(), json!({ "$function": name }));
        }
        Value::Object(m)
    }
}

/// The ordered catalog: `Object.keys(WEB_LOGIN_CONFIGS)` order is the table
/// order (`webLoginConfig.js:10-78`).
/// `std::sync::LazyLock` keeps the `Vec` builders runtime-safe while the
/// catalog stays an immutable shared slice.
pub static WEB_LOGIN_CONFIGS: std::sync::LazyLock<Vec<(&'static str, WebLoginConfig)>> =
    std::sync::LazyLock::new(|| {
        vec![
            (
                "grok-web",
                WebLoginConfig {
                    login_url: "https://grok.com/",
                    cookie_domain: ".grok.com",
                    token_sources: vec![TokenSource::cookie("sso")],
                    credential_from: None,
                    validate_token: None,
                },
            ),
            (
                "chatgpt-web",
                WebLoginConfig {
                    login_url: "https://chatgpt.com/",
                    cookie_domain: ".chatgpt.com",
                    token_sources: vec![TokenSource::cookie("__Secure-next-auth.session-token")],
                    credential_from: None,
                    validate_token: None,
                },
            ),
            (
                "gemini-web",
                WebLoginConfig {
                    login_url: "https://gemini.google.com/",
                    cookie_domain: ".google.com",
                    token_sources: vec![
                        TokenSource::cookie("__Secure-1PSID"),
                        TokenSource::optional_cookie("__Secure-1PSIDTS"),
                    ],
                    credential_from: None,
                    validate_token: None,
                },
            ),
            (
                "muse-web",
                WebLoginConfig {
                    login_url: "https://muse.ai/",
                    cookie_domain: ".muse.ai",
                    token_sources: vec![
                        TokenSource::cookie("hatch_sess"),
                        TokenSource::optional_cookie("hatch_gw"),
                        TokenSource::optional_cookie("hatch_vml"),
                        TokenSource::optional_cookie("hatch_native_auth_device"),
                    ],
                    credential_from: None,
                    validate_token: None,
                },
            ),
            (
                "deepseek-web",
                WebLoginConfig {
                    login_url: "https://chat.deepseek.com/sign_in",
                    cookie_domain: ".deepseek.com",
                    token_sources: vec![TokenSource::local_storage("userToken")],
                    credential_from: Some("localStorageValue"),
                    validate_token: Some("validateToken"),
                },
            ),
            (
                "uc-web",
                WebLoginConfig {
                    login_url: "https://uncensored.com/",
                    cookie_domain: ".uncensored.com",
                    token_sources: vec![
                        TokenSource::cookie("__client"),
                        TokenSource {
                            kind: TokenSourceKind::Cookie,
                            name: "__client_uat",
                            optional: false,
                            validate_cookie: Some("validateCookie"),
                        },
                    ],
                    credential_from: None,
                    validate_token: None,
                },
            ),
        ]
    });

/// `Object.prototype` members reachable through `WEB_LOGIN_CONFIGS[key]`,
/// serialized as the recorder's `enc` emits them (functions → `{"$function":
/// name}`, `__proto__` → `Object.prototype` → `{}`). Every member is truthy,
/// so `|| null` keeps it.
fn prototype_member(key: &str) -> Option<Value> {
    Some(match key {
        "constructor" => json!({ "$function": "Object" }),
        "__proto__" => json!({}),
        "toString"
        | "toLocaleString"
        | "valueOf"
        | "hasOwnProperty"
        | "isPrototypeOf"
        | "propertyIsEnumerable"
        | "__defineGetter__"
        | "__defineSetter__"
        | "__lookupGetter__"
        | "__lookupSetter__" => json!({ "$function": key }),
        _ => return None,
    })
}

/// Port of `getWebLoginConfig` (`webLoginConfig.js:80`):
/// `WEB_LOGIN_CONFIGS[providerId] || null`.
///
/// `None` models JS `undefined` (the `"undefined"` key misses). Own keys hit
/// the typed catalog; other keys fall through to the `Object.prototype`
/// member table; everything else is `None` (JS `null`).
pub fn get_web_login_config(provider_id: Option<&str>) -> Option<WebLoginConfig> {
    let key = provider_id?;
    if let Some((_, cfg)) = WEB_LOGIN_CONFIGS.iter().find(|(id, _)| *id == key) {
        return Some(cfg.clone());
    }
    None
}

/// The `Value` form of a lookup, including inherited `Object.prototype`
/// members the recorder serializes as `$function`/`{}` markers.
///
/// Use this when replaying the recorded JS oracle; typed consumers should
/// use [`get_web_login_config`].
pub fn get_web_login_config_value(provider_id: Option<&Value>) -> Value {
    let Some(id) = provider_id else {
        return Value::Null;
    };
    let key = match id {
        Value::String(s) => s.as_str(),
        _ => return Value::Null,
    };
    if let Some(cfg) = get_web_login_config(Some(key)) {
        return cfg.to_value();
    }
    prototype_member(key).unwrap_or(Value::Null)
}

/// Port of `listWebLoginProviders` (`webLoginConfig.js:84`): `Object.keys`.
pub fn list_web_login_providers() -> Vec<&'static str> {
    WEB_LOGIN_CONFIGS.iter().map(|(id, _)| *id).collect()
}

// ---------------------------------------------------------------------------
// Harvest from supplied material (round 2).
//
// Oracle `harvest()` (`open-sse/services/webLogin.js:64-101`) reads a
// live Playwright context. The same ready-check + credential shaping
// applies to material the user supplies directly (pasted Cookie header,
// cookie array exported from DevTools, localStorage map), which is the
// manual alternative the design doc (`docs/design/web-login-service.md`
// §9.1) keeps for headless hosts. Headed-browser capture itself still
// requires a display + Chrome and is NOT faked here.
// ---------------------------------------------------------------------------

/// One supplied cookie (DevTools/Playwright export shape).
#[derive(Debug, Clone, Default)]
pub struct SuppliedCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarvestResult {
    pub ready: bool,
    /// Sorted `name=value; …` cookie header (oracle credential), or the
    /// raw localStorage value for `credentialFrom: "localStorageValue"`.
    pub credential: String,
    /// Required token sources still missing/invalid.
    pub missing: Vec<String>,
}

fn matches_domain(cookie_domain: &str, cookie: &SuppliedCookie) -> bool {
    // Oracle matchesDomain: empty cookie domain (pasted header, no
    // domain known) is accepted; otherwise host == want or subdomain.
    let want = cookie_domain.trim_start_matches('.').to_lowercase();
    let host = cookie.domain.trim_start_matches('.').to_lowercase();
    want.is_empty() || host.is_empty() || host == want || host.ends_with(&format!(".{want}"))
}

/// Oracle `findCookieValue`: direct value or joined `.0/.1/…` chunks.
fn find_cookie_value(
    jar: &std::collections::HashMap<String, String>,
    name: &str,
) -> Option<String> {
    if let Some(v) = jar.get(name).filter(|v| !v.is_empty()) {
        return Some(v.clone());
    }
    let mut chunks: std::collections::BTreeMap<usize, String> = Default::default();
    for (cookie_name, value) in jar {
        if let Some(rest) = cookie_name.strip_prefix(&format!("{name}."))
            && let Ok(idx) = rest.parse::<usize>()
        {
            chunks.insert(idx, value.clone());
        }
    }
    let mut joined = String::new();
    let mut i = 0;
    while let Some(v) = chunks.get(&i) {
        joined.push_str(v);
        i += 1;
    }
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

/// Per-source validators from `webLoginConfig.js`: uc-web
/// `__client_uat` must be a positive number (`:68-71`); deepseek-web
/// token (JSON `{"value":…}` unwrapped) must be ≥20 chars (`:52-61`).
fn validate_source(provider: &str, source: &TokenSource, value: &str) -> bool {
    match (provider, source.name) {
        ("uc-web", "__client_uat") => value.parse::<f64>().is_ok_and(|n| n > 0.0),
        ("deepseek-web", "userToken") => {
            if value.trim().is_empty() {
                return false;
            }
            let token = serde_json::from_str::<Value>(value)
                .ok()
                .and_then(|v| v.get("value").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_else(|| value.to_string());
            token.chars().count() >= 20
        }
        _ => true,
    }
}

/// Oracle `harvest()` over supplied cookies + localStorage values.
pub fn harvest_supplied(
    provider: &str,
    cookies: &[SuppliedCookie],
    local_storage: &std::collections::HashMap<String, String>,
) -> Option<HarvestResult> {
    let config = get_web_login_config(Some(provider))?;
    Some(harvest_with_target(
        provider,
        config.cookie_domain,
        &config.token_sources,
        config.credential_from,
        cookies,
        local_storage,
    ))
}

/// `harvest()` against an explicit target (cookie domain + token
/// sources). The browser-capture service uses this when the operator
/// overrides the login URL (e.g. a local fixture/SSO mirror), where
/// the catalog cookie domain would filter out every harvested cookie.
pub fn harvest_with_target(
    provider: &str,
    cookie_domain: &str,
    token_sources: &[TokenSource],
    credential_from: Option<&str>,
    cookies: &[SuppliedCookie],
    local_storage: &std::collections::HashMap<String, String>,
) -> HarvestResult {
    let kept: Vec<&SuppliedCookie> = cookies
        .iter()
        .filter(|c| matches_domain(cookie_domain, c))
        .collect();
    let jar: std::collections::HashMap<String, String> = kept
        .iter()
        .map(|c| (c.name.clone(), c.value.clone()))
        .collect();
    let mut missing = Vec::new();
    for source in token_sources {
        if source.optional {
            continue;
        }
        let value = match source.kind {
            TokenSourceKind::Cookie => find_cookie_value(&jar, source.name),
            TokenSourceKind::LocalStorage => local_storage
                .get(source.name)
                .filter(|v| !v.is_empty())
                .cloned(),
        };
        match value {
            Some(v) if validate_source(provider, source, &v) => {}
            _ => missing.push(source.name.to_string()),
        }
    }
    let credential = if credential_from == Some("localStorageValue") {
        let source = &token_sources[0];
        let raw = local_storage.get(source.name).cloned().unwrap_or_default();
        // Oracle runLogin: unwrap JSON {"value": …} (webLogin.js:214-222).
        serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| v.get("value").and_then(Value::as_str).map(str::to_string))
            .unwrap_or(raw)
    } else {
        let mut pairs: Vec<String> = kept
            .iter()
            .filter(|c| !c.value.is_empty())
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        pairs.sort();
        pairs.dedup();
        pairs.join("; ")
    };
    HarvestResult {
        ready: missing.is_empty(),
        credential,
        missing,
    }
}

/// Parse a pasted `Cookie:` header value into supplied cookies.
pub fn parse_cookie_header(header: &str) -> Vec<SuppliedCookie> {
    header
        .split(';')
        .filter_map(|part| {
            let (name, value) = part.trim().split_once('=')?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some(SuppliedCookie {
                name: name.to_string(),
                value: value.trim().to_string(),
                domain: String::new(),
            })
        })
        .collect()
}

/// Sanitize a browser-profile name (oracle `sanitizeProfileName`,
/// webLogin.js:141-145): `[a-zA-Z0-9_-]`, ≤40 chars, default `default`.
pub fn sanitize_profile_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .take(40)
        .collect();
    if cleaned.is_empty() {
        "default".to_string()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod harvest_tests {
    use super::*;

    fn cookie(name: &str, value: &str, domain: &str) -> SuppliedCookie {
        SuppliedCookie {
            name: name.into(),
            value: value.into(),
            domain: domain.into(),
        }
    }

    #[test]
    fn grok_cookie_header_harvest() {
        let cookies = parse_cookie_header("sso=abc123; cf_clearance=xyz");
        let r = harvest_supplied("grok-web", &cookies, &Default::default()).unwrap();
        assert!(r.ready);
        assert_eq!(r.credential, "cf_clearance=xyz; sso=abc123");
    }

    #[test]
    fn chatgpt_chunked_nextauth_cookie_joins() {
        let cookies = vec![
            cookie(
                "__Secure-next-auth.session-token.0",
                "part1",
                ".chatgpt.com",
            ),
            cookie(
                "__Secure-next-auth.session-token.1",
                "part2",
                ".chatgpt.com",
            ),
            cookie("other", "nope", ".evil.example"),
        ];
        let r = harvest_supplied("chatgpt-web", &cookies, &Default::default()).unwrap();
        assert!(r.ready, "{r:?}");
        assert!(!r.credential.contains("evil"));
    }

    #[test]
    fn uc_web_requires_positive_client_uat() {
        let anon = vec![
            cookie("__client", "x", ".uncensored.com"),
            cookie("__client_uat", "0", ".uncensored.com"),
        ];
        let r = harvest_supplied("uc-web", &anon, &Default::default()).unwrap();
        assert!(!r.ready);
        assert_eq!(r.missing, vec!["__client_uat".to_string()]);
        let logged = vec![
            cookie("__client", "x", ".uncensored.com"),
            cookie("__client_uat", "1767225600", ".uncensored.com"),
        ];
        assert!(
            harvest_supplied("uc-web", &logged, &Default::default())
                .unwrap()
                .ready
        );
    }

    #[test]
    fn deepseek_localstorage_unwrap_and_length() {
        let mut ls = std::collections::HashMap::new();
        ls.insert(
            "userToken".to_string(),
            r#"{"value":"0123456789abcdefghij","__version":"0"}"#.to_string(),
        );
        let r = harvest_supplied("deepseek-web", &[], &ls).unwrap();
        assert!(r.ready);
        assert_eq!(r.credential, "0123456789abcdefghij");
        ls.insert("userToken".to_string(), "short".to_string());
        assert!(!harvest_supplied("deepseek-web", &[], &ls).unwrap().ready);
    }

    #[test]
    fn profile_sanitize() {
        assert_eq!(sanitize_profile_name(""), "default");
        assert_eq!(sanitize_profile_name("../etc/passwd"), "---etc-passwd");
        assert_eq!(sanitize_profile_name("work profile!"), "work-profile-");
    }
}
