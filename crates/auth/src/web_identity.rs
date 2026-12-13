//! Web-cookie identity + liveness probes — port of oracle
//! `open-sse/services/webIdentity.js` (`fetchWebIdentity`,
//! `hasWebIdentityProbe`, PROBES table `:78-217`).
//!
//! A probe answers valid / invalid / unknown so a flaky network never
//! flips a healthy connection to "error" (oracle header comment).
//! Callers: web-login save (name the connection after the account,
//! `src/app/api/providers/web-login/route.js:29-41`) and the provider
//! Test button (`src/app/api/providers/[id]/test/testUtils.js:585-590`).
//!
//! Transport is injected: [`IdentityProbe`] is a step machine —
//! `next_request()` yields the HTTP request to perform, `accept()`
//! consumes its result and either yields the next request (uc-web's
//! two-step Clerk flow) or the final verdict. The server drives it
//! with reqwest; tests drive it with a loopback mock. No provider is
//! contacted by this module itself.
//!
//! Deviation: grok-web's oracle probe first tries a TLS-impersonating
//! fetch (`grokTlsFetch`, wreq-js) and falls back to plain fetch
//! (`webIdentity.js:140-148`). Rust has no wreq equivalent here, so
//! only the plain-fetch leg runs (same URL/headers); a Cloudflare
//! rejection of the plain leg surfaces as invalid/unknown exactly as
//! the oracle fallback leg would report it.

use serde_json::Value;

const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";
/// Oracle `GROK_TLS_USER_AGENT` (`grokTlsClient.js:17-18`).
const GROK_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/155.0.0.0 Safari/537.36";
/// Oracle `TIMEOUT_MS` (`webIdentity.js:16`).
pub const PROBE_TIMEOUT_MS: u64 = 15_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityStatus {
    Valid,
    Invalid,
    Unknown,
}

impl IdentityStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Invalid => "invalid",
            Self::Unknown => "unknown",
        }
    }
}

/// Oracle probe result `{ ok, status, email, error? }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityResult {
    pub ok: bool,
    pub status: IdentityStatus,
    pub email: String,
    pub error: Option<String>,
}

impl IdentityResult {
    fn valid(email: impl Into<String>) -> Self {
        Self {
            ok: true,
            status: IdentityStatus::Valid,
            email: email.into(),
            error: None,
        }
    }
    fn invalid(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            status: IdentityStatus::Invalid,
            email: String::new(),
            error: Some(error.into()),
        }
    }
    fn unknown(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            status: IdentityStatus::Unknown,
            email: String::new(),
            error: Some(error.into()),
        }
    }
}

/// One HTTP request the transport must perform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeRequest {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}

/// Transport result; network failure is `Err(message)` at the
/// `accept` boundary (oracle `request()` returns `status: 0`).
#[derive(Debug, Clone)]
pub struct ProbeResponse {
    pub status: u16,
    pub text: String,
}

impl ProbeResponse {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Oracle `hasWebIdentityProbe` (`webIdentity.js:219-221`).
pub fn has_web_identity_probe(provider_id: &str) -> bool {
    matches!(
        provider_id,
        "deepseek-web" | "chatgpt-web" | "grok-web" | "gemini-web" | "muse-web" | "uc-web"
    )
}

/// Oracle `cookieJar` (`webIdentity.js:24-32`).
pub fn cookie_jar(raw: &str) -> std::collections::HashMap<String, String> {
    let mut jar = std::collections::HashMap::new();
    for part in raw.split(';') {
        let Some(eq) = part.find('=') else { continue };
        if eq == 0 {
            continue;
        }
        jar.insert(
            part[..eq].trim().to_string(),
            part[eq + 1..].trim().to_string(),
        );
    }
    jar
}

/// Oracle `decodeJwtPayload` (`webIdentity.js:35-43`): payload JSON
/// of a JWT (optionally `base64-` prefixed), no signature check —
/// identity extraction only, never an auth decision.
fn decode_jwt_payload(token: &str) -> Option<Value> {
    let stripped = token.strip_prefix("base64-").unwrap_or(token);
    let payload = stripped.split('.').nth(1)?;
    let bytes = crate::rsa_keys::b64_decode_flexible(payload)?;
    serde_json::from_slice(&bytes).ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// First (usually only) request.
    Primary,
    /// uc-web: Clerk client session list (sid discovery).
    UcClientList,
    /// uc-web: Clerk session token mint.
    UcTokenMint,
    Done,
}

/// Step-machine identity probe for one provider + credential.
pub struct IdentityProbe {
    provider: String,
    credential: String,
    /// Operator/test origin override: replaces scheme+host of every
    /// probe URL (fixture IdP). `None` = real provider origins.
    origin_override: Option<String>,
    stage: Stage,
    uc_client_cookie: String,
    uc_sid: String,
    pending: Option<ProbeRequest>,
    finished: Option<IdentityResult>,
}

impl IdentityProbe {
    pub fn new(provider: &str, credential: &str) -> Self {
        Self::with_origin_override(provider, credential, None)
    }

    pub fn with_origin_override(
        provider: &str,
        credential: &str,
        origin_override: Option<&str>,
    ) -> Self {
        let mut probe = Self {
            provider: provider.to_string(),
            credential: credential.to_string(),
            origin_override: origin_override
                .map(|o| o.trim().trim_end_matches('/').to_string())
                .filter(|o| !o.is_empty()),
            stage: Stage::Primary,
            uc_client_cookie: String::new(),
            uc_sid: String::new(),
            pending: None,
            finished: None,
        };
        probe.prepare_primary();
        probe
    }

    fn url(&self, absolute: &str) -> String {
        match &self.origin_override {
            None => absolute.to_string(),
            Some(origin) => {
                // Replace scheme://host with the override origin,
                // keep path+query.
                let after_scheme = absolute
                    .split_once("://")
                    .map(|(_, r)| r)
                    .unwrap_or(absolute);
                match after_scheme.find('/') {
                    Some(idx) => format!("{origin}{}", &after_scheme[idx..]),
                    None => origin.clone(),
                }
            }
        }
    }

    fn request(
        &self,
        method: &'static str,
        url: &str,
        headers: Vec<(&str, String)>,
        body: Option<String>,
    ) -> ProbeRequest {
        let mut all = vec![("User-Agent".to_string(), UA.to_string())];
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("user-agent") {
                all[0].1 = v;
            } else {
                all.push((k.to_string(), v));
            }
        }
        ProbeRequest {
            method,
            url: self.url(url),
            headers: all,
            body,
        }
    }

    fn finish(&mut self, result: IdentityResult) {
        self.stage = Stage::Done;
        self.pending = None;
        self.finished = Some(result);
    }

    fn prepare_primary(&mut self) {
        let credential = self.credential.clone();
        match self.provider.as_str() {
            "deepseek-web" => {
                let mut token = credential.trim().to_string();
                if let Ok(parsed) = serde_json::from_str::<Value>(&token)
                    && let Some(v) = parsed.get("value").and_then(Value::as_str)
                {
                    token = v.to_string();
                }
                if token.is_empty() {
                    return self.finish(IdentityResult::invalid("Missing userToken"));
                }
                self.pending = Some(self.request(
                    "GET",
                    "https://chat.deepseek.com/api/v0/users/current",
                    vec![
                        ("Authorization", format!("Bearer {token}")),
                        ("Accept", "*/*".into()),
                        ("Origin", "https://chat.deepseek.com".into()),
                        ("Referer", "https://chat.deepseek.com/".into()),
                        ("X-Client-Bundle-Id", "com.deepseek.chat".into()),
                        ("X-Client-Platform", "web".into()),
                        ("X-Client-Version", "2.0.0".into()),
                    ],
                    None,
                ));
            }
            "chatgpt-web" => {
                let cookie = openproxy_core::web_cookie_auth::normalize_session_cookie_header(
                    &Value::String(credential),
                    &Value::String("__Secure-next-auth.session-token".into()),
                )
                .unwrap_or_default();
                if cookie.is_empty() {
                    return self.finish(IdentityResult::invalid("Missing session cookie"));
                }
                self.pending = Some(self.request(
                    "GET",
                    "https://chatgpt.com/api/auth/session",
                    vec![("Cookie", cookie), ("Accept", "application/json".into())],
                    None,
                ));
            }
            "grok-web" => {
                let sso = openproxy_core::web_cookie_auth::extract_cookie_value(
                    &Value::String(credential.clone()),
                    &Value::String("sso".into()),
                )
                .unwrap_or_default();
                if sso.is_empty() {
                    return self.finish(IdentityResult::invalid("Missing sso cookie"));
                }
                self.pending = Some(self.request(
                    "GET",
                    "https://grok.com/api/auth/session",
                    vec![
                        ("Cookie", credential),
                        ("User-Agent", GROK_UA.into()),
                        ("Accept", "application/json".into()),
                        ("Origin", "https://grok.com".into()),
                        ("Referer", "https://grok.com/".into()),
                    ],
                    None,
                ));
            }
            "gemini-web" => {
                let Some(cookie) =
                    openproxy_core::gemini_cookies::normalize_gemini_validation_cookie(&credential)
                else {
                    return self.finish(IdentityResult::invalid("Missing __Secure-1PSID cookie"));
                };
                self.pending = Some(self.request(
                    "GET",
                    "https://gemini.google.com/app",
                    vec![
                        ("Cookie", cookie),
                        ("Accept", "text/html,application/xhtml+xml".into()),
                    ],
                    None,
                ));
            }
            "muse-web" => {
                let normalized =
                    match openproxy_core::web_cookie_auth::normalize_cookie_header_input(
                        &Value::String(credential),
                    ) {
                        Ok(v) => v,
                        Err(e) => return self.finish(IdentityResult::invalid(e.to_string())),
                    };
                if cookie_jar(&normalized)
                    .get("hatch_sess")
                    .is_none_or(|v| v.is_empty())
                {
                    return self.finish(IdentityResult::invalid("Missing hatch_sess cookie"));
                }
                self.pending = Some(self.request(
                    "GET",
                    "https://muse.ai/api/session",
                    vec![
                        ("Cookie", normalized),
                        ("Accept", "application/json".into()),
                        ("Origin", "https://muse.ai".into()),
                        ("Referer", "https://muse.ai/thread/new".into()),
                    ],
                    None,
                ));
            }
            "uc-web" => {
                let jar = cookie_jar(&credential);
                let Some(client) = jar.get("__client").filter(|v| !v.is_empty()) else {
                    return self.finish(IdentityResult::invalid("Missing __client cookie"));
                };
                self.uc_client_cookie = client.clone();
                let sid = decode_jwt_payload(client)
                    .and_then(|p| p.get("sid").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_default();
                if sid.is_empty() {
                    self.stage = Stage::UcClientList;
                    self.pending = Some(self.uc_request(
                        "GET",
                        "https://clerk.uncensored.com/v1/client?_clerk_js_version=5.127.1",
                        vec![("Accept", "application/json".into())],
                        None,
                    ));
                } else {
                    self.uc_sid = sid;
                    self.prepare_uc_token_mint();
                }
            }
            _ => self.finish(IdentityResult::unknown(
                "No identity probe for this provider",
            )),
        }
    }

    fn uc_request(
        &self,
        method: &'static str,
        url: &str,
        mut headers: Vec<(&str, String)>,
        body: Option<String>,
    ) -> ProbeRequest {
        headers.push(("Cookie", format!("__client={}", self.uc_client_cookie)));
        headers.push(("Origin", "https://uncensored.com".into()));
        if method == "GET" {
            headers.push(("Referer", "https://uncensored.com/".into()));
        }
        self.request(method, url, headers, body)
    }

    fn prepare_uc_token_mint(&mut self) {
        self.stage = Stage::UcTokenMint;
        let url = format!(
            "https://clerk.uncensored.com/v1/client/sessions/{}/tokens?_clerk_js_version=5.127.1",
            url_encode_component(&self.uc_sid)
        );
        self.pending = Some(self.uc_request(
            "POST",
            &url,
            vec![("Content-Type", "application/x-www-form-urlencoded".into())],
            Some(String::new()),
        ));
    }

    /// The next HTTP request to perform, or `None` when finished
    /// (then [`Self::result`] is `Some`).
    pub fn next_request(&mut self) -> Option<ProbeRequest> {
        self.pending.take()
    }

    pub fn result(&self) -> Option<IdentityResult> {
        self.finished.clone()
    }

    /// Consume a transport result. Returns the final verdict when
    /// the probe completes, else `None` (call `next_request` again).
    pub fn accept(&mut self, response: Result<ProbeResponse, String>) -> Option<IdentityResult> {
        let response = match response {
            Ok(r) => r,
            Err(e) => {
                self.finish(IdentityResult::unknown(e));
                return self.finished.clone();
            }
        };
        match (self.provider.as_str(), self.stage) {
            ("uc-web", Stage::UcClientList) => self.accept_uc_client_list(response),
            ("uc-web", Stage::UcTokenMint) => self.accept_uc_token_mint(response),
            _ => self.accept_primary(response),
        }
        self.finished.clone()
    }

    fn accept_primary(&mut self, res: ProbeResponse) {
        let provider = self.provider.clone();
        let result = classify_primary(&provider, &res);
        self.finish(result);
    }

    fn accept_uc_client_list(&mut self, res: ProbeResponse) {
        if res.status == 401 || res.status == 403 {
            return self.finish(IdentityResult::invalid(
                "Clerk session is invalid or expired",
            ));
        }
        if !res.ok() {
            return self.finish(IdentityResult::unknown(format!(
                "Clerk returned HTTP {}",
                res.status
            )));
        }
        let Ok(body) = serde_json::from_str::<Value>(&res.text) else {
            return self.finish(IdentityResult::unknown("Clerk returned invalid JSON"));
        };
        let payload = body
            .get("response")
            .or_else(|| body.get("client"))
            .cloned()
            .unwrap_or(body);
        let sessions = payload
            .get("sessions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let active = sessions
            .iter()
            .find(|s| s.get("status").and_then(Value::as_str) == Some("active"))
            .or_else(|| sessions.first());
        let sid = active
            .and_then(|s| s.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if sid.is_empty() {
            return self.finish(IdentityResult::invalid(
                "Not signed in to uncensored.com — use Login via Browser",
            ));
        }
        self.uc_sid = sid;
        self.prepare_uc_token_mint();
    }

    fn accept_uc_token_mint(&mut self, res: ProbeResponse) {
        if res.status == 401 || res.status == 403 {
            return self.finish(IdentityResult::invalid(
                "Clerk session is invalid or expired",
            ));
        }
        if !res.ok() {
            return self.finish(IdentityResult::unknown(format!(
                "Clerk returned HTTP {}",
                res.status
            )));
        }
        let Ok(json) = serde_json::from_str::<Value>(&res.text) else {
            return self.finish(IdentityResult::unknown("Clerk returned invalid JSON"));
        };
        let Some(jwt) = json
            .get("jwt")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return self.finish(IdentityResult::invalid(
                "Clerk did not mint a session token",
            ));
        };
        let uid = decode_jwt_payload(jwt)
            .and_then(|p| p.get("uid").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();
        let email = if uid.contains('@') {
            uid
        } else {
            String::new()
        };
        self.finish(IdentityResult::valid(email));
    }
}

/// Primary-response classification per provider (oracle PROBES bodies).
fn classify_primary(provider: &str, res: &ProbeResponse) -> IdentityResult {
    let rejected = |msg: &str| IdentityResult::invalid(msg.to_string());
    let unknown_http =
        |name: &str| IdentityResult::unknown(format!("{name} returned HTTP {}", res.status));
    match provider {
        "deepseek-web" => {
            if res.status == 401 || res.status == 403 {
                return rejected("userToken is invalid or expired");
            }
            if !res.ok() {
                return unknown_http("DeepSeek");
            }
            let Ok(json) = serde_json::from_str::<Value>(&res.text) else {
                return IdentityResult::unknown("DeepSeek returned invalid JSON");
            };
            if json.get("code").and_then(Value::as_f64) == Some(40003.0) {
                return rejected("userToken is invalid or expired");
            }
            let biz = json
                .get("data")
                .and_then(|d| d.get("biz_data"))
                .cloned()
                .unwrap_or(Value::Null);
            if biz.get("token").is_none_or(|t| t.is_null()) {
                return rejected("DeepSeek rejected the userToken");
            }
            IdentityResult::valid(
                biz.get("email")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )
        }
        "chatgpt-web" => {
            if res.status == 401 || res.status == 403 {
                return rejected("Session cookie is invalid or expired");
            }
            if !res.ok() {
                return unknown_http("ChatGPT");
            }
            let Ok(json) = serde_json::from_str::<Value>(&res.text) else {
                return IdentityResult::unknown("ChatGPT returned invalid JSON");
            };
            let email = json
                .get("user")
                .and_then(|u| u.get("email"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if email.is_empty() {
                return rejected("ChatGPT session is not signed in");
            }
            IdentityResult::valid(email.to_string())
        }
        "grok-web" => {
            if res.status == 401 || res.status == 403 {
                return rejected("sso cookie is invalid or expired");
            }
            if !res.ok() {
                return unknown_http("Grok");
            }
            let Ok(json) = serde_json::from_str::<Value>(&res.text) else {
                return IdentityResult::unknown("Grok returned invalid JSON");
            };
            if json.get("status").and_then(Value::as_str) != Some("authenticated") {
                return rejected("Grok session is not signed in");
            }
            IdentityResult::valid(
                json.get("session")
                    .and_then(|s| s.get("email"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            )
        }
        "gemini-web" => {
            if res.status == 401 || res.status == 403 {
                return rejected("__Secure-1PSID cookie is invalid or expired");
            }
            if !res.ok() {
                return unknown_http("Gemini");
            }
            // Signed-out landing page also answers 200; only a real
            // session carries SNlM0e (oracle regex).
            if !has_snlm0e(&res.text) {
                return rejected("Gemini session is not signed in");
            }
            IdentityResult::valid("")
        }
        "muse-web" => {
            if res.status == 401 || res.status == 403 {
                return rejected("muse.ai session cookie is invalid or expired");
            }
            if !res.ok() {
                return unknown_http("muse.ai");
            }
            IdentityResult::valid("")
        }
        _ => IdentityResult::unknown("No identity probe for this provider"),
    }
}

fn has_snlm0e(text: &str) -> bool {
    // /"SNlM0e"\s*:\s*"[^"]+"/
    let Some(idx) = text.find("\"SNlM0e\"") else {
        return false;
    };
    let rest = text[idx + 8..].trim_start();
    let Some(rest) = rest.strip_prefix(':') else {
        return false;
    };
    let rest = rest.trim_start();
    let Some(rest) = rest.strip_prefix('"') else {
        return false;
    };
    match rest.find('"') {
        Some(end) => end > 0,
        None => false,
    }
}

fn url_encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Synchronous driver over an injected transport (tests / blocking
/// callers). Oracle `fetchWebIdentity` (`webIdentity.js:227-236`):
/// unknown provider → unknown verdict, probe errors → unknown.
pub fn fetch_web_identity_with<F>(
    provider: &str,
    credential: &str,
    origin_override: Option<&str>,
    transport: &mut F,
) -> IdentityResult
where
    F: FnMut(&ProbeRequest) -> Result<ProbeResponse, String>,
{
    if !has_web_identity_probe(provider) {
        return IdentityResult::unknown("No identity probe for this provider");
    }
    let mut probe = IdentityProbe::with_origin_override(provider, credential, origin_override);
    loop {
        if let Some(result) = probe.result() {
            return result;
        }
        let Some(request) = probe.next_request() else {
            return probe
                .result()
                .unwrap_or_else(|| IdentityResult::unknown("identity probe stalled"));
        };
        let response = transport(&request);
        if let Some(result) = probe.accept(response) {
            return result;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(
        provider: &str,
        credential: &str,
        responses: Vec<Result<ProbeResponse, String>>,
    ) -> (IdentityResult, Vec<ProbeRequest>) {
        let mut queue = std::collections::VecDeque::from(responses);
        let mut seen = Vec::new();
        let result = fetch_web_identity_with(provider, credential, None, &mut |req| {
            seen.push(req.clone());
            queue
                .pop_front()
                .unwrap_or_else(|| Err("no mock response".into()))
        });
        (result, seen)
    }

    fn resp(status: u16, text: &str) -> Result<ProbeResponse, String> {
        Ok(ProbeResponse {
            status,
            text: text.to_string(),
        })
    }

    #[test]
    fn chatgpt_valid_invalid_unknown() {
        let (r, reqs) = drive(
            "chatgpt-web",
            "__Secure-next-auth.session-token=abc",
            vec![resp(200, r#"{"user":{"email":"a@example.com"}}"#)],
        );
        assert_eq!(r.status, IdentityStatus::Valid);
        assert_eq!(r.email, "a@example.com");
        assert_eq!(reqs[0].url, "https://chatgpt.com/api/auth/session");

        let (r, _) = drive("chatgpt-web", "tok", vec![resp(200, "{}")]);
        assert_eq!(r.status, IdentityStatus::Invalid);
        let (r, _) = drive("chatgpt-web", "tok", vec![resp(500, "")]);
        assert_eq!(r.status, IdentityStatus::Unknown);
        let (r, _) = drive("chatgpt-web", "tok", vec![Err("dns".into())]);
        assert_eq!(r.status, IdentityStatus::Unknown);
        let (r, reqs) = drive("chatgpt-web", "", vec![]);
        assert_eq!(r.status, IdentityStatus::Invalid);
        assert!(reqs.is_empty());
    }

    #[test]
    fn deepseek_code_40003_and_email() {
        let (r, reqs) = drive(
            "deepseek-web",
            r#"{"value":"token-value-1234567890"}"#,
            vec![resp(
                200,
                r#"{"code":0,"data":{"biz_data":{"token":"t","email":"d@example.com"}}}"#,
            )],
        );
        assert_eq!(r.email, "d@example.com");
        assert!(
            reqs[0]
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "Bearer token-value-1234567890")
        );
        let (r, _) = drive("deepseek-web", "tok", vec![resp(200, r#"{"code":40003}"#)]);
        assert_eq!(r.status, IdentityStatus::Invalid);
    }

    #[test]
    fn grok_and_gemini_and_muse() {
        let (r, _) = drive(
            "grok-web",
            "sso=abc; cf_clearance=xyz",
            vec![resp(
                200,
                r#"{"status":"authenticated","session":{"email":"g@example.com"}}"#,
            )],
        );
        assert_eq!(r.email, "g@example.com");
        let (r, _) = drive("grok-web", "other=1; foo=2", vec![]);
        assert_eq!(r.status, IdentityStatus::Invalid);

        let (r, _) = drive(
            "gemini-web",
            "__Secure-1PSID=abc",
            vec![resp(
                200,
                r#"<script>window.WIZ_global_data = {"SNlM0e":"xyz"};</script>"#,
            )],
        );
        assert_eq!(r.status, IdentityStatus::Valid);
        let (r, _) = drive(
            "gemini-web",
            "__Secure-1PSID=abc",
            vec![resp(200, "<html>sign in</html>")],
        );
        assert_eq!(r.status, IdentityStatus::Invalid);

        let (r, _) = drive("muse-web", "hatch_sess=abc", vec![resp(200, "{}")]);
        assert_eq!(r.status, IdentityStatus::Valid);
        let (r, _) = drive("muse-web", "hatch_sess=abc", vec![resp(401, "")]);
        assert_eq!(r.status, IdentityStatus::Invalid);
    }

    #[test]
    fn uc_web_two_step_clerk_flow() {
        // __client without sid → list sessions → mint token → uid email.
        let jwt_payload = {
            use base64::Engine as _;
            let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
            format!(
                "{}.{}.{}",
                b64(br#"{"alg":"RS256"}"#),
                b64(br#"{"uid":"uc@example.com"}"#),
                b64(b"sig")
            )
        };
        let (r, reqs) = drive(
            "uc-web",
            "__client=opaque; __client_uat=123",
            vec![
                resp(
                    200,
                    r#"{"response":{"sessions":[{"id":"sess_1","status":"active"}]}}"#,
                ),
                resp(200, &format!(r#"{{"jwt":"{jwt_payload}"}}"#)),
            ],
        );
        assert_eq!(r.status, IdentityStatus::Valid, "{r:?}");
        assert_eq!(r.email, "uc@example.com");
        assert_eq!(reqs.len(), 2);
        assert!(reqs[1].url.contains("/sessions/sess_1/tokens"));
        assert_eq!(reqs[1].method, "POST");

        // No sessions → invalid with oracle message.
        let (r, _) = drive(
            "uc-web",
            "__client=opaque",
            vec![resp(200, r#"{"response":{"sessions":[]}}"#)],
        );
        assert_eq!(r.status, IdentityStatus::Invalid);
        assert!(r.error.unwrap().contains("Not signed in"));
    }

    #[test]
    fn unknown_provider_and_origin_override() {
        let (r, _) = drive("nope-web", "x", vec![]);
        assert_eq!(r.status, IdentityStatus::Unknown);
        assert!(!has_web_identity_probe("nope-web"));
        assert!(has_web_identity_probe("grok-web"));

        let mut probe = IdentityProbe::with_origin_override(
            "grok-web",
            "sso=abc",
            Some("http://127.0.0.1:9999/"),
        );
        let req = probe.next_request().unwrap();
        assert_eq!(req.url, "http://127.0.0.1:9999/api/auth/session");
    }
}
