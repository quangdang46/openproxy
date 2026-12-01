//! Identity + liveness probes for web-cookie providers — port of
//! `open-sse/services/webIdentity.js` `fetchWebIdentity` (9router).
//!
//! A probe answers three things — ok / rejected / unknown — so a flaky
//! network never flips a healthy connection to "error". The web-login save
//! path treats `invalid` as fatal (the freshly captured session was
//! rejected) but proceeds on `valid` OR `unknown`.
//!
//! Reuse note: `provider_validate.rs` / `provider_connection_test.rs`
//! already carry parallel copies of these probes, but they return a flat
//! `(bool, Option<String>)` / `ConnectionTestResult` — no tri-state and no
//! account email, both of which the web-login route needs (naming the
//! connection + match-by-email). The shared helpers those copies use
//! (`web_cookie::*`, `grok_tls`) are reused here; only the probe bodies are
//! ported, mirroring how the JS side keeps `webIdentity.js` as its own
//! module.

use std::time::Duration;

use serde_json::Value;

use crate::core::utils::web_cookie::{
    cookie_jar, decode_jwt_payload, extract_cookie_value, normalize_session_cookie_header,
    strip_cookie_input_prefix,
};

const TIMEOUT: Duration = Duration::from_secs(15);
const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityStatus {
    /// `status: "valid"` — credential accepted, `email` may name the account.
    Valid,
    /// `status: "invalid"` — credential definitively rejected.
    Invalid,
    /// `status: "unknown"` — network/shape failure; NOT a rejection.
    Unknown,
}

#[derive(Debug)]
pub struct WebIdentity {
    pub status: IdentityStatus,
    pub email: String,
    pub error: Option<String>,
}

fn ok(email: &str) -> WebIdentity {
    WebIdentity {
        status: IdentityStatus::Valid,
        email: email.to_string(),
        error: None,
    }
}

fn rejected(error: impl Into<String>) -> WebIdentity {
    WebIdentity {
        status: IdentityStatus::Invalid,
        email: String::new(),
        error: Some(error.into()),
    }
}

fn unknown(error: impl Into<String>) -> WebIdentity {
    WebIdentity {
        status: IdentityStatus::Unknown,
        email: String::new(),
        error: Some(error.into()),
    }
}

/// `request()` helper (webIdentity.js:43-56): buffered GET/POST with a
/// 15s timeout. Transport failure → status 0, which callers map to
/// `unknown`.
async fn request(
    client: &reqwest::Client,
    url: &str,
    method: reqwest::Method,
    headers: &[(&str, String)],
    body: Option<String>,
) -> (u16, bool, String, Option<String>) {
    let mut req = client.request(method, url);
    for (name, value) in headers {
        req = req.header(*name, value);
    }
    if let Some(body) = body {
        req = req.body(body);
    }
    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let ok = resp.status().is_success();
            match resp.text().await {
                Ok(text) => (status, ok, text, None),
                Err(e) => (status, ok, String::new(), Some(e.to_string())),
            }
        }
        Err(e) => (0, false, String::new(), Some(e.to_string())),
    }
}

fn json_or_unknown(text: &str, what: &str) -> Result<Value, WebIdentity> {
    serde_json::from_str::<Value>(text)
        .map_err(|_| unknown(format!("{what} returned invalid JSON")))
}

/// `PROBES["deepseek-web"]` (webIdentity.js:77-107).
async fn probe_deepseek_web(client: &reqwest::Client, credential: &str) -> WebIdentity {
    let mut token = credential.trim().to_string();
    if let Ok(parsed) = serde_json::from_str::<Value>(&token) {
        if let Some(inner) = parsed.get("value").and_then(Value::as_str) {
            token = inner.to_string();
        }
    }
    if token.is_empty() {
        return rejected("Missing userToken");
    }
    let (status, ok_flag, text, err) = request(
        client,
        "https://chat.deepseek.com/api/v0/users/current",
        reqwest::Method::GET,
        &[
            ("Authorization", format!("Bearer {token}")),
            ("Accept", "*/*".to_string()),
            ("Origin", "https://chat.deepseek.com".to_string()),
            ("Referer", "https://chat.deepseek.com/".to_string()),
            ("User-Agent", UA.to_string()),
            ("X-Client-Bundle-Id", "com.deepseek.chat".to_string()),
            ("X-Client-Platform", "web".to_string()),
            ("X-Client-Version", "2.0.0".to_string()),
        ],
        None,
    )
    .await;
    if status == 0 {
        return unknown(err.unwrap_or_default());
    }
    if status == 401 || status == 403 {
        return rejected("userToken is invalid or expired");
    }
    if !ok_flag {
        return unknown(format!("DeepSeek returned HTTP {status}"));
    }
    let json = match json_or_unknown(&text, "DeepSeek") {
        Ok(j) => j,
        Err(e) => return e,
    };
    // Auth failures arrive as HTTP 200 with application-level code 40003.
    if json.get("code").and_then(Value::as_i64) == Some(40003) {
        return rejected("userToken is invalid or expired");
    }
    let biz = json.pointer("/data/biz_data");
    match biz.and_then(|b| b.get("token")).and_then(Value::as_str) {
        Some(_) => {
            let email = biz
                .and_then(|b| b.get("email"))
                .and_then(Value::as_str)
                .unwrap_or("");
            ok(email)
        }
        None => rejected("DeepSeek rejected the userToken"),
    }
}

/// `PROBES["chatgpt-web"]` (webIdentity.js:109-123).
async fn probe_chatgpt_web(client: &reqwest::Client, credential: &str) -> WebIdentity {
    let cookie = normalize_session_cookie_header(credential, "__Secure-next-auth.session-token");
    if cookie.is_empty() {
        return rejected("Missing session cookie");
    }
    let (status, ok_flag, text, err) = request(
        client,
        "https://chatgpt.com/api/auth/session",
        reqwest::Method::GET,
        &[
            ("Cookie", cookie),
            ("Accept", "application/json".to_string()),
            ("User-Agent", UA.to_string()),
        ],
        None,
    )
    .await;
    if status == 0 {
        return unknown(err.unwrap_or_default());
    }
    if status == 401 || status == 403 {
        return rejected("Session cookie is invalid or expired");
    }
    if !ok_flag {
        return unknown(format!("ChatGPT returned HTTP {status}"));
    }
    let json = match json_or_unknown(&text, "ChatGPT") {
        Ok(j) => j,
        Err(e) => return e,
    };
    match json.pointer("/user/email").and_then(Value::as_str) {
        Some(email) if !email.is_empty() => ok(email),
        _ => rejected("ChatGPT session is not signed in"),
    }
}

/// `PROBES["grok-web"]` (webIdentity.js:125-144): TLS-impersonated fetch
/// first (Cloudflare Enterprise rejects plain-TLS fingerprints), plain
/// reqwest only when the TLS client cannot connect at all.
async fn probe_grok_web(client: &reqwest::Client, credential: &str) -> WebIdentity {
    let sso = extract_cookie_value(credential, "sso");
    if sso.is_empty() {
        return rejected("Missing sso cookie");
    }

    let mut headers = axum::http::HeaderMap::new();
    for (name, value) in [
        (axum::http::header::ACCEPT, "application/json"),
        (
            axum::http::header::COOKIE,
            strip_cookie_input_prefix(credential).as_str(),
        ),
        (axum::http::header::ORIGIN, "https://grok.com"),
        (axum::http::header::REFERER, "https://grok.com/"),
        (
            axum::http::header::USER_AGENT,
            crate::core::executor::GROK_WEB_USER_AGENT,
        ),
    ] {
        if let Ok(v) = axum::http::HeaderValue::from_str(value) {
            headers.insert(name, v);
        }
    }

    // Upstream tries grokTlsFetch FIRST and only falls back to plain fetch
    // when the TLS client is unavailable (webIdentity.js:131-135). An HTTP
    // response — including a Cloudflare challenge — is a definitive answer.
    if let Ok(resp) = crate::core::executor::grok_tls::request(
        axum::http::Method::GET,
        "https://grok.com/api/auth/session",
        headers.clone(),
        None,
        TIMEOUT,
        None,
    )
    .await
    {
        return grok_session_verdict(resp.status, &resp.text());
    }

    // TLS transport failed — plain-fetch fallback.
    let (status, ok_flag, text, err) = request(
        client,
        "https://grok.com/api/auth/session",
        reqwest::Method::GET,
        &[
            ("Cookie", strip_cookie_input_prefix(credential)),
            ("Accept", "application/json".to_string()),
            ("Origin", "https://grok.com".to_string()),
            ("Referer", "https://grok.com/".to_string()),
            (
                "User-Agent",
                crate::core::executor::GROK_WEB_USER_AGENT.to_string(),
            ),
        ],
        None,
    )
    .await;
    if status == 0 {
        return unknown(err.unwrap_or_default());
    }
    if status == 401 || status == 403 {
        return rejected("sso cookie is invalid or expired");
    }
    if !ok_flag {
        return unknown(format!("Grok returned HTTP {status}"));
    }
    grok_session_verdict(status, &text)
}

fn grok_session_verdict(status: u16, text: &str) -> WebIdentity {
    if status == 401 || status == 403 {
        return rejected("sso cookie is invalid or expired");
    }
    if !(200..300).contains(&status) {
        return unknown(format!("Grok returned HTTP {status}"));
    }
    match serde_json::from_str::<Value>(text) {
        Ok(payload) if payload.get("status").and_then(Value::as_str) == Some("authenticated") => {
            let email = payload
                .pointer("/session/email")
                .and_then(Value::as_str)
                .unwrap_or("");
            ok(email)
        }
        Ok(_) => rejected("Grok session is not signed in"),
        Err(_) => unknown("Grok returned invalid JSON"),
    }
}

/// `PROBES["gemini-web"]` (webIdentity.js:147-157). Lower priority — the
/// executor is not ported yet — but the probe itself is cheap.
async fn probe_gemini_web(client: &reqwest::Client, credential: &str) -> WebIdentity {
    let psid = extract_cookie_value(credential, "__Secure-1PSID");
    if psid.is_empty() {
        return rejected("Missing __Secure-1PSID cookie");
    }
    // normalizeGeminiValidationCookie keeps PSID (+PSIDTS when present).
    let mut cookie = format!("__Secure-1PSID={psid}");
    let psidts = extract_cookie_value(credential, "__Secure-1PSIDTS");
    if !psidts.is_empty() {
        cookie.push_str(&format!("; __Secure-1PSIDTS={psidts}"));
    }
    let (status, ok_flag, text, err) = request(
        client,
        "https://gemini.google.com/app",
        reqwest::Method::GET,
        &[
            ("Cookie", cookie),
            ("Accept", "text/html,application/xhtml+xml".to_string()),
            ("User-Agent", UA.to_string()),
        ],
        None,
    )
    .await;
    if status == 0 {
        return unknown(err.unwrap_or_default());
    }
    if status == 401 || status == 403 {
        return rejected("__Secure-1PSID cookie is invalid or expired");
    }
    if !ok_flag {
        return unknown(format!("Gemini returned HTTP {status}"));
    }
    // A signed-out landing page also answers 200; only a real session
    // carries `"SNlM0e"\s*:\s*"[^"]+"` (webIdentity.js:155).
    static SNLM0E: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#""SNlM0e"\s*:\s*"[^"]+""#).expect("static regex")
    });
    if SNLM0E.is_match(&text) {
        ok("")
    } else {
        rejected("Gemini session is not signed in")
    }
}

/// `PROBES["muse-web"]` (webIdentity.js:159-173).
async fn probe_muse_web(client: &reqwest::Client, credential: &str) -> WebIdentity {
    // normalizeCookieHeaderInput: JSON arrays expand, `=` blobs pass
    // through, anything else is returned trimmed.
    let normalized = {
        let stripped = strip_cookie_input_prefix(credential);
        match crate::core::utils::web_cookie::parse_json_cookies_to_header(&stripped) {
            Ok(Some(header)) => header,
            _ if stripped.contains('=') => stripped,
            _ => stripped,
        }
    };
    if cookie_jar(&normalized).get("hatch_sess").is_none() {
        return rejected("Missing hatch_sess cookie");
    }
    let (status, ok_flag, _text, err) = request(
        client,
        "https://muse.ai/api/session",
        reqwest::Method::GET,
        &[
            ("Cookie", normalized),
            ("Accept", "application/json".to_string()),
            ("Origin", "https://muse.ai".to_string()),
            ("Referer", "https://muse.ai/thread/new".to_string()),
            ("User-Agent", UA.to_string()),
        ],
        None,
    )
    .await;
    if status == 0 {
        return unknown(err.unwrap_or_default());
    }
    if status == 401 || status == 403 {
        return rejected("muse.ai session cookie is invalid or expired");
    }
    if !ok_flag {
        return unknown(format!("muse.ai returned HTTP {status}"));
    }
    ok("")
}

/// `PROBES["uc-web"]` (webIdentity.js:178-214): the durable Clerk `__client`
/// cookie must mint a `__session` JWT. Legacy `__client` JWTs carry `sid`;
/// current ones only `{id, rotating_token}`, so fall back to the client's
/// own session list.
async fn probe_uc_web(client: &reqwest::Client, credential: &str) -> WebIdentity {
    let jar = cookie_jar(credential);
    let Some(client_jwt) = jar.get("__client") else {
        return rejected("Missing __client cookie");
    };
    let client_jwt = client_jwt.clone();
    let cookie_header = format!("__client={client_jwt}");
    let clerk_origin = "https://uncensored.com";

    let mut sid = decode_jwt_payload(&client_jwt)
        .and_then(|p| p.get("sid").and_then(Value::as_str).map(str::to_string))
        .filter(|s| !s.is_empty());

    if sid.is_none() {
        let (status, ok_flag, text, err) = request(
            client,
            "https://clerk.uncensored.com/v1/client?_clerk_js_version=5.127.1",
            reqwest::Method::GET,
            &[
                ("Cookie", cookie_header.clone()),
                ("Accept", "application/json".to_string()),
                ("Origin", clerk_origin.to_string()),
                ("Referer", format!("{clerk_origin}/")),
                ("User-Agent", UA.to_string()),
            ],
            None,
        )
        .await;
        if status == 0 {
            return unknown(err.unwrap_or_default());
        }
        if status == 401 || status == 403 {
            return rejected("Clerk session is invalid or expired");
        }
        if !ok_flag {
            return unknown(format!("Clerk returned HTTP {status}"));
        }
        let body = match json_or_unknown(&text, "Clerk") {
            Ok(b) => b,
            Err(e) => return e,
        };
        let payload = body
            .get("response")
            .or_else(|| body.get("client"))
            .unwrap_or(&body);
        sid = payload
            .get("sessions")
            .and_then(Value::as_array)
            .and_then(|sessions| {
                sessions
                    .iter()
                    .find(|s| s.get("status").and_then(Value::as_str) == Some("active"))
                    .or_else(|| sessions.first())
            })
            .and_then(|s| s.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string);
    }

    let Some(sid) = sid.filter(|s| !s.is_empty()) else {
        return rejected("Not signed in to uncensored.com — use Login via Browser");
    };
    // encodeURIComponent parity for the path segment.
    let sid_enc = urlencoding::encode(&sid).into_owned();
    let (status, ok_flag, text, err) = request(
        client,
        &format!(
            "https://clerk.uncensored.com/v1/client/sessions/{sid_enc}/tokens?_clerk_js_version=5.127.1"
        ),
        reqwest::Method::POST,
        &[
            ("Cookie", cookie_header),
            (
                "Content-Type",
                "application/x-www-form-urlencoded".to_string(),
            ),
            ("Origin", clerk_origin.to_string()),
            ("Referer", format!("{clerk_origin}/")),
            ("User-Agent", UA.to_string()),
        ],
        Some(String::new()),
    )
    .await;
    if status == 0 {
        return unknown(err.unwrap_or_default());
    }
    if status == 401 || status == 403 {
        return rejected("Clerk session is invalid or expired");
    }
    if !ok_flag {
        return unknown(format!("Clerk returned HTTP {status}"));
    }
    let json = match json_or_unknown(&text, "Clerk") {
        Ok(j) => j,
        Err(e) => return e,
    };
    match json.get("jwt").and_then(Value::as_str) {
        Some(jwt) if !jwt.is_empty() => {
            // The identity lives in the minted JWT's `uid` claim.
            let email = decode_jwt_payload(jwt)
                .and_then(|p| p.get("uid").and_then(Value::as_str).map(str::to_string))
                .filter(|s| s.contains('@'))
                .unwrap_or_default();
            ok(&email)
        }
        _ => rejected("Clerk did not mint a session token"),
    }
}

/// `hasWebIdentityProbe` (webIdentity.js:219-221).
pub fn has_web_identity_probe(provider: &str) -> bool {
    matches!(
        provider,
        "deepseek-web" | "chatgpt-web" | "grok-web" | "gemini-web" | "muse-web" | "uc-web"
    )
}

/// `fetchWebIdentity(providerId, credential)` (webIdentity.js:227-236).
/// Providers without a probe get `unknown` — the save path still proceeds,
/// same as upstream.
pub async fn fetch_web_identity(provider: &str, credential: &str) -> WebIdentity {
    let client = match reqwest::Client::builder().timeout(TIMEOUT).build() {
        Ok(c) => c,
        Err(e) => return unknown(e.to_string()),
    };
    match provider {
        "deepseek-web" | "ds-web" => probe_deepseek_web(&client, credential).await,
        "chatgpt-web" | "cg" => probe_chatgpt_web(&client, credential).await,
        "grok-web" => probe_grok_web(&client, credential).await,
        "gemini-web" => probe_gemini_web(&client, credential).await,
        "muse-web" => probe_muse_web(&client, credential).await,
        "uc-web" | "uc" => probe_uc_web(&client, credential).await,
        _ => unknown("No identity probe for this provider"),
    }
}
