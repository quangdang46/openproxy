//! Per-provider login-capture configs — port of
//! `open-sse/services/webLoginConfig.js` (9router).
//!
//! Each entry describes how to log the user in through a real (headed)
//! browser window and what to harvest afterwards: open `login_url`, poll
//! until every required token source is present, then turn the browser
//! context into a connection credential.

/// `TokenSource.type` — where the token is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceType {
    Cookie,
    LocalStorage,
}

/// Where the persisted credential comes from once `ready` is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialFrom {
    /// Sorted `name=value; …` cookie header (default).
    CookieHeader,
    /// The raw localStorage value of the first token source (deepseek-web).
    LocalStorageValue,
}

/// One token the harvest must find before the login counts as complete.
/// Mirrors the JS `TokenSource` typedef: `{type, name, names?, optional?,
/// validateCookie?, validateToken?}`.
#[derive(Debug, Clone)]
pub struct TokenSource {
    pub source_type: SourceType,
    pub name: String,
    /// Alternate cookie names tried after `name` (JS `names`). None of the
    /// shipped configs use it; kept for parity.
    pub alt_names: Vec<String>,
    /// Optional sources enrich the credential without gating completion.
    pub optional: bool,
    /// JS `validateCookie(value)`.
    pub validate_cookie: Option<fn(&str) -> bool>,
    /// JS `validateToken(value)`.
    pub validate_token: Option<fn(&str) -> bool>,
}

impl TokenSource {
    pub(crate) fn cookie(name: &str) -> Self {
        Self {
            source_type: SourceType::Cookie,
            name: name.to_string(),
            alt_names: Vec::new(),
            optional: false,
            validate_cookie: None,
            validate_token: None,
        }
    }

    pub(crate) fn local_storage(name: &str) -> Self {
        Self {
            source_type: SourceType::LocalStorage,
            name: name.to_string(),
            alt_names: Vec::new(),
            optional: false,
            validate_cookie: None,
            validate_token: None,
        }
    }
}

/// `WEB_LOGIN_CONFIGS[providerId]`.
#[derive(Debug)]
pub struct WebLoginConfig {
    pub provider: &'static str,
    pub login_url: &'static str,
    pub cookie_domain: &'static str,
    pub token_sources: Vec<TokenSource>,
    pub credential_from: CredentialFrom,
    /// JS `validateToken` — applied to the harvested value when the token
    /// source itself carries no validator.
    pub validate_token: Option<fn(&str) -> bool>,
    /// JS `validateCookie`.
    pub validate_cookie: Option<fn(&str) -> bool>,
}

/// deepseek-web `validateToken` (webLoginConfig.js:52-61): the localStorage
/// `userToken` is either a raw token or JSON `{"value":"<base64-token>"}`;
/// the unwrapped token must be at least 20 chars.
pub fn validate_deepseek_token(value: &str) -> bool {
    // JS checks `!value.trim()` up front but measures `.length` on the raw
    // (untrimmed) string afterwards — port that exactly.
    if value.trim().is_empty() {
        return false;
    }
    let token = match serde_json::from_str::<serde_json::Value>(value) {
        Ok(parsed) => match parsed.get("value").and_then(|v| v.as_str()) {
            Some(inner) => inner.to_string(),
            None => value.to_string(),
        },
        Err(_) => value.to_string(),
    };
    // JS `.length` counts UTF-16 units; tokens are ASCII so bytes == units.
    token.len() >= 20
}

/// uc-web `validateCookie` for `__client_uat` (webLoginConfig.js:74):
/// `Number(value) > 0` — only becomes a real timestamp once a session
/// exists (a bare `__client` cookie is handed to every anonymous visitor).
pub fn validate_uc_client_uat(value: &str) -> bool {
    // JS `Number("")` is 0 and `Number("  ")` is 0; Rust's parse rejects both,
    // which lands on the same `false`. Hex/`Infinity` literals differ but are
    // never produced by Clerk.
    value
        .trim()
        .parse::<f64>()
        .map(|n| n > 0.0)
        .unwrap_or(false)
}

// The config table is built once — `TokenSource` holds fn pointers, so it
// cannot be a `const`. `OnceLock` keeps lookup allocation-free.
static CONFIGS: std::sync::OnceLock<Vec<WebLoginConfig>> = std::sync::OnceLock::new();

fn configs() -> &'static [WebLoginConfig] {
    CONFIGS.get_or_init(|| {
        vec![
            WebLoginConfig {
                provider: "grok-web",
                login_url: "https://grok.com/",
                cookie_domain: ".grok.com",
                // sso appears on login; sso-rw follows. cf_clearance/__cf_bm
                // ride along when Cloudflare challenges the fresh profile.
                token_sources: vec![TokenSource::cookie("sso")],
                credential_from: CredentialFrom::CookieHeader,
                validate_token: None,
                validate_cookie: None,
            },
            WebLoginConfig {
                provider: "chatgpt-web",
                login_url: "https://chatgpt.com/",
                cookie_domain: ".chatgpt.com",
                // NextAuth splits large session tokens into `.0`, `.1`, … chunks.
                token_sources: vec![TokenSource::cookie("__Secure-next-auth.session-token")],
                credential_from: CredentialFrom::CookieHeader,
                validate_token: None,
                validate_cookie: None,
            },
            WebLoginConfig {
                provider: "gemini-web",
                login_url: "https://gemini.google.com/",
                cookie_domain: ".google.com",
                // PSID alone identifies the session; PSIDTS rotates and is
                // often absent.
                token_sources: vec![
                    TokenSource::cookie("__Secure-1PSID"),
                    TokenSource {
                        optional: true,
                        ..TokenSource::cookie("__Secure-1PSIDTS")
                    },
                ],
                credential_from: CredentialFrom::CookieHeader,
                validate_token: None,
                validate_cookie: None,
            },
            WebLoginConfig {
                provider: "muse-web",
                login_url: "https://muse.ai/",
                cookie_domain: ".muse.ai",
                // hatch_sess identifies the login; the rest rotate and only
                // enrich the jar.
                token_sources: vec![
                    TokenSource::cookie("hatch_sess"),
                    TokenSource {
                        optional: true,
                        ..TokenSource::cookie("hatch_gw")
                    },
                    TokenSource {
                        optional: true,
                        ..TokenSource::cookie("hatch_vml")
                    },
                    TokenSource {
                        optional: true,
                        ..TokenSource::cookie("hatch_native_auth_device")
                    },
                ],
                credential_from: CredentialFrom::CookieHeader,
                validate_token: None,
                validate_cookie: None,
            },
            // deepseek-web stores its credential in localStorage, not a cookie.
            // Stored as JSON {"value":"<base64-token>","__version":"0"} or raw.
            WebLoginConfig {
                provider: "deepseek-web",
                login_url: "https://chat.deepseek.com/sign_in",
                cookie_domain: ".deepseek.com",
                token_sources: vec![TokenSource::local_storage("userToken")],
                // The executor expects the raw token value, not a cookie header.
                credential_from: CredentialFrom::LocalStorageValue,
                validate_token: Some(validate_deepseek_token),
                validate_cookie: None,
            },
            WebLoginConfig {
                provider: "uc-web",
                login_url: "https://uncensored.com/",
                cookie_domain: ".uncensored.com",
                token_sources: vec![
                    TokenSource::cookie("__client"),
                    TokenSource {
                        validate_cookie: Some(validate_uc_client_uat),
                        ..TokenSource::cookie("__client_uat")
                    },
                ],
                credential_from: CredentialFrom::CookieHeader,
                validate_token: None,
                validate_cookie: None,
            },
        ]
    })
}

/// `getWebLoginConfig(providerId)`.
pub fn web_login_config(provider: &str) -> Option<&'static WebLoginConfig> {
    configs().iter().find(|c| c.provider == provider)
}

/// `listWebLoginProviders()`.
pub fn list_web_login_providers() -> Vec<&'static str> {
    configs().iter().map(|c| c.provider).collect()
}

/// `AI_PROVIDERS[provider].name` — the registry `display.name` the JS route
/// uses to name a captured connection when the probe returns no email.
pub fn display_name(provider: &str) -> &'static str {
    match provider {
        "grok-web" => "Grok Web (Subscription)",
        "chatgpt-web" => "ChatGPT Web",
        "deepseek-web" => "DeepSeek Web",
        "uc-web" => "UC Web",
        "gemini-web" => "Gemini Web",
        "muse-web" => "Muse Web",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_lookup_covers_six_providers() {
        let providers = list_web_login_providers();
        assert_eq!(
            providers,
            vec![
                "grok-web",
                "chatgpt-web",
                "gemini-web",
                "muse-web",
                "deepseek-web",
                "uc-web"
            ]
        );
        assert!(web_login_config("unknown-provider").is_none());
    }

    #[test]
    fn deepseek_token_validator() {
        assert!(!validate_deepseek_token(""));
        assert!(!validate_deepseek_token("short"));
        assert!(validate_deepseek_token(&"a".repeat(20)));
        // JSON-wrapped form unwraps `value`.
        let wrapped = format!("{{\"value\":\"{}\",\"__version\":\"0\"}}", "b".repeat(25));
        assert!(validate_deepseek_token(&wrapped));
        // JSON without a usable value falls back to the raw string length.
        assert!(!validate_deepseek_token("{\"value\":\"x\"}"));
    }

    #[test]
    fn uc_uat_validator() {
        assert!(validate_uc_client_uat("1728000000"));
        assert!(!validate_uc_client_uat("0"));
        assert!(!validate_uc_client_uat(""));
        assert!(!validate_uc_client_uat("abc"));
    }
}
