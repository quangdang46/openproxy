#![forbid(unsafe_code)]

//! Xiaomi MiMo cookie-session login core (U1 parity).
//!
//! Oracle: `js/9router/src/lib/mimoLoginSession.js` (session/jar/identity/
//! rewriting), `js/9router/src/app/api/oauth/xiaomi-mimo/login/start/route.js`,
//! `.../login/status/route.js`, `js/9router/src/proxy.js` (cookie relay gate),
//! `js/9router/src/shared/components/XiaomiMimoAuthModal.js:130-189`.
//!
//! Deliberate hardening vs oracle: the oracle carries the whole cookie jar
//! (incl. `passToken`) in an *unsigned* httpOnly cookie
//! (`mimoLoginSession.js:63-66`, `src/proxy.js:18-21`). Here the jar lives in
//! a server-side [`MimoLoginStore`] with expiry and the browser cookie carries
//! only the opaque session `state`. External behaviour (pageUrl, status
//! payloads, relay paths) is unchanged; no secret ever reaches the browser
//! except the one-shot `login/status` identity the modal persists via
//! `POST /api/oauth/xiaomi-mimo/api-key` (`XiaomiMimoAuthModal.js:163-174`).
//! Secrets are never logged by this module.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{Value, json};

/// `SESSION_COOKIE` (`mimoLoginSession.js:22`).
pub const SESSION_COOKIE: &str = "9r_mimo_login";
/// `SESSION_TTL_MS` (`mimoLoginSession.js:23`) — 15 minutes.
pub const SESSION_TTL_MS: i64 = 15 * 60 * 1000;
/// `ACCOUNT_HOST` (`mimoLoginSession.js:21`).
pub const ACCOUNT_HOST: &str = "account.xiaomi.com";
/// Default account origin the relay proxies to (`mimoLoginSession.js:462`).
pub const ACCOUNT_BASE: &str = "https://account.xiaomi.com";
/// `API_UA` (`login/start/route.js:19-20`, `mimoLoginSession.js:24-25`).
pub const API_UA: &str = "miNative PC/Normal Windows_NT/10.0.19045 SDKV/1.0.0 DEVT/PC DEVS/Windows APP/miaccount_desktop APPV/0.1.0";
/// `SSO_UA` (`login/start/route.js:21`, `mimoLoginSession.js:26`).
pub const SSO_UA: &str = "MiClaw/1.0";

/// `MIMO_BASES` (`mimoLoginSession.js:30-36`): region cluster -> mimo-server.
pub const MIMO_BASES: [(&str, &str); 5] = [
    ("cn", "https://mimo-server-cn.xiaomimimo.com"),
    ("sgp", "https://mimo-server-sgp.xiaomimimo.com"),
    ("ams", "https://mimo-server-ams.xiaomimimo.com"),
    ("ru", "https://mimo-server-ru.xiaomimimo.com"),
    ("in", "https://mimo-server-in.xiaomimimo.com"),
];

/// `DEFAULT_REGION` (`mimoLoginSession.js:38`): unknown/absent -> SGP.
pub const DEFAULT_REGION: &str = "sgp";

/// Region validation for `login/start`: body region is lower-cased and only
/// the five known clusters are accepted, anything else defaults to `cn`
/// (`login/start/route.js:73-79`). Note this differs from
/// [`resolve_region_base`]'s SGP fallback, exactly as in the oracle.
pub fn start_region(input: Option<&str>) -> &'static str {
    let r = input.unwrap_or("").to_lowercase();
    MIMO_BASES
        .iter()
        .find(|(k, _)| *k == r)
        .map(|(k, _)| *k)
        .unwrap_or("cn")
}

/// `resolveMimoRegionBase` (`mimoLoginSession.js:37-45`): known region ->
/// its base, unknown/absent -> SGP base.
pub fn resolve_region_base(region: Option<&str>) -> &'static str {
    let r = region.unwrap_or("").to_lowercase();
    MIMO_BASES
        .iter()
        .find(|(k, _)| *k == r)
        .map(|(_, v)| *v)
        .unwrap_or("https://mimo-server-sgp.xiaomimimo.com")
}

/// True when `host` is one of the five mimo-server cluster hosts. Used to
/// recognise the cross-host sts redirect in the relay
/// (`mimoLoginSession.js:541` only regex-matched cn|sgp; all five clusters
/// the modal offers must take over, so the allow-list is the full table).
pub fn is_mimo_server_host(host: &str) -> bool {
    let h = host.to_lowercase();
    MIMO_BASES
        .iter()
        .any(|(_, base)| base.strip_prefix("https://") == Some(h.as_str()))
}

/// One jar cookie: `{ name, value, domain, path }` (`mimoLoginSession.js:74`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JarCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
}

impl JarCookie {
    fn key(&self) -> String {
        // `jarKey` (`mimoLoginSession.js:170-172`).
        format!("{}|{}|{}", self.name, self.domain, self.path)
    }
}

/// `domainMatch` (`mimoLoginSession.js:174-178`).
pub fn domain_match(cookie_domain: &str, host: &str) -> bool {
    let d = cookie_domain
        .strip_prefix('.')
        .unwrap_or(cookie_domain)
        .to_lowercase();
    let h = host.to_lowercase();
    !d.is_empty() && (h == d || h.ends_with(&format!(".{d}")))
}

/// Parse one `Set-Cookie` header value (`parseSetCookie`,
/// `mimoLoginSession.js:181-212`). Returns `(cookie, expired)`.
/// `now_ms` is injected for tests (oracle uses `Date.now()`).
pub fn parse_set_cookie(raw: &str, request_url: &str, now_ms: i64) -> Option<(JarCookie, bool)> {
    if raw.is_empty() {
        return None;
    }
    let mut parts = raw.split(';');
    let first = parts.next()?.trim();
    let (name, value) = first.split_once('=')?;
    let url = url::Url::parse(request_url).ok()?;
    let mut cookie = JarCookie {
        name: name.trim().to_string(),
        value: value.trim().to_string(),
        domain: url.host_str().unwrap_or_default().to_string(),
        // `(url.pathname || "/").replace(/[^/]*$/, "") || "/"` (:193)
        path: {
            let p = url.path();
            let dir = &p[..p.rfind('/').map(|i| i + 1).unwrap_or(0)];
            if dir.is_empty() {
                "/".to_string()
            } else {
                dir.to_string()
            }
        },
    };
    if cookie.name.is_empty() {
        return None;
    }
    let mut expired = cookie.value == "EXPIRED";
    for part in parts {
        let f = part.trim();
        let (k, v) = match f.split_once('=') {
            Some((k, v)) => (k.trim().to_lowercase(), v.trim()),
            None => (f.to_lowercase(), ""),
        };
        match k.as_str() {
            "domain" if !v.is_empty() => {
                cookie.domain = v.strip_prefix('.').unwrap_or(v).to_string();
            }
            "path" if !v.is_empty() => cookie.path = v.to_string(),
            "expires"
                if v.to_lowercase().contains("expired")
                    || parse_http_date_ms(v).is_some_and(|t| t <= now_ms) =>
            {
                expired = true;
            }
            "max-age" if v.parse::<i64>().is_ok_and(|n| n <= 0) => {
                expired = true;
            }
            _ => {}
        }
    }
    Some((cookie, expired))
}

/// Minimal HTTP-date parser (RFC 1123 / RFC 850 / asctime) -> epoch ms.
/// Only used for cookie expiry; unparseable dates are ignored, matching
/// `Date.parse` NaN handling (`mimoLoginSession.js:206-208`).
fn parse_http_date_ms(s: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let lower = s.to_lowercase();
    let month = MONTHS.iter().position(|m| lower.contains(m))? as i64 + 1;
    let nums: Vec<i64> = lower
        .split(|c: char| !c.is_ascii_digit())
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.parse().ok())
        .collect();
    // Shapes: [day, year, hh, mm, ss] (1123/850) or [day, hh, mm, ss, year].
    let (day, year, hh, mm, ss) = match nums.as_slice() {
        [d, y, h, m, sec] if *y > 31 => (*d, *y, *h, *m, *sec),
        [d, h, m, sec, y] => (*d, *y, *h, *m, *sec),
        _ => return None,
    };
    let year = if year < 100 { year + 1900 } else { year };
    // days-from-civil (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 24 + hh) * 3600 + mm * 60 + ss) * 1000)
}

/// `absorbSetCookies` (`mimoLoginSession.js:214-222`): expired/empty cookies
/// delete their jar entry, others upsert by `name|domain|path`.
pub fn absorb_set_cookies(
    jar: &mut Vec<JarCookie>,
    set_cookies: &[String],
    request_url: &str,
    now_ms: i64,
) {
    for raw in set_cookies {
        let Some((cookie, expired)) = parse_set_cookie(raw, request_url, now_ms) else {
            continue;
        };
        let key = cookie.key();
        jar.retain(|c| c.key() != key);
        if !expired && !cookie.value.is_empty() {
            jar.push(cookie);
        }
    }
}

/// `cookieHeaderFor` (`mimoLoginSession.js:224-233`).
pub fn cookie_header_for(jar: &[JarCookie], target_url: &str) -> String {
    let Ok(u) = url::Url::parse(target_url) else {
        return String::new();
    };
    let host = u.host_str().unwrap_or_default();
    let path = if u.path().is_empty() { "/" } else { u.path() };
    jar.iter()
        .filter(|c| domain_match(&c.domain, host) && path.starts_with(&c.path))
        .map(|c| format!("{}={}", c.name, c.value))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Identity captured from the account-host jar (`readSessionIdentity`,
/// `mimoLoginSession.js:235-239`; body ported in
/// `crates/auth/src/session.rs` `read_session_identity`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIdentity {
    pub pass_token: String,
    pub user_id: Option<String>,
    pub c_user_id: Option<String>,
}

/// First cookie with `name` whose domain matches the account host wins;
/// missing/empty/`EXPIRED` passToken -> `None` (login not complete).
/// `account_host` is a parameter so mocked upstreams (tests) can use their
/// own host; production passes [`ACCOUNT_HOST`].
pub fn read_session_identity(jar: &[JarCookie], account_host: &str) -> Option<SessionIdentity> {
    let pick = |name: &str| -> Option<String> {
        jar.iter()
            .find(|c| c.name == name && domain_match(&c.domain, account_host))
            .map(|c| c.value.clone())
    };
    let pass_token = pick("passToken")?;
    if pass_token.is_empty() || pass_token == "EXPIRED" {
        return None;
    }
    Some(SessionIdentity {
        pass_token,
        user_id: pick("userId"),
        c_user_id: pick("cUserId"),
    })
}

impl SessionIdentity {
    /// `login/status` done payload (`login/status/route.js:40`):
    /// `{ status:"done", region, passToken, userId, cUserId }`.
    pub fn status_payload(&self, region: &str) -> Value {
        json!({
            "status": "done",
            "region": region,
            "passToken": self.pass_token,
            "userId": self.user_id,
            "cUserId": self.c_user_id,
        })
    }

    /// Body the modal POSTs to `/api/oauth/xiaomi-mimo/api-key` to persist
    /// the weekly-quota session credential (`XiaomiMimoAuthModal.js:163-174`;
    /// stored session-only by `api-key/route.js:16,105-130`).
    pub fn api_key_payload(&self, region: &str) -> Value {
        json!({
            "apiKey": "",
            "uid": self.user_id,
            "mimoPassToken": self.pass_token,
            "mimoUserId": self.user_id,
            "mimoCUserId": self.c_user_id,
            "region": region,
        })
    }
}

/// Login session state (`beginSession`, `mimoLoginSession.js:68-79`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStatus {
    Pending,
    Done,
}

#[derive(Debug, Clone)]
pub struct MimoLoginSession {
    pub state: String,
    pub region: String,
    /// Egress proxy URL resolved by the start route, if any
    /// (`login/start/route.js:83-94`); rides the session so every hop uses
    /// the same exit. Never logged with credentials.
    pub proxy_url: Option<String>,
    pub jar: Vec<JarCookie>,
    pub status: SessionStatus,
    pub created_at_ms: i64,
    /// mimo-server base for this cluster (`resolveMimoRegionBase`), or an
    /// operator/test override supplied by the server layer.
    pub upstream_base: String,
    /// Account origin for the relay; [`ACCOUNT_BASE`] in production.
    pub account_base: String,
}

impl MimoLoginSession {
    pub fn new(
        state: String,
        region: &str,
        upstream_base: String,
        account_base: String,
        now_ms: i64,
    ) -> Self {
        Self {
            state,
            region: region.to_string(),
            proxy_url: None,
            jar: Vec::new(),
            status: SessionStatus::Pending,
            created_at_ms: now_ms,
            upstream_base,
            account_base,
        }
    }

    pub fn is_expired(&self, now_ms: i64) -> bool {
        // `Date.now() - payload.t > SESSION_TTL_MS` (`mimoLoginSession.js:111`)
        now_ms - self.created_at_ms > SESSION_TTL_MS
    }

    pub fn account_host(&self) -> String {
        url::Url::parse(&self.account_base)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| ACCOUNT_HOST.to_string())
    }

    pub fn identity(&self) -> Option<SessionIdentity> {
        read_session_identity(&self.jar, &self.account_host())
    }
}

/// Server-side session store with TTL expiry. Replaces the oracle's
/// cookie-carried jar (see module docs). Sessions are cloned out for the
/// duration of an upstream hop and merged back, so no lock is held across
/// network IO and concurrent relay XHRs cannot drop each other's cookies.
#[derive(Debug, Default)]
pub struct MimoLoginStore {
    inner: Mutex<HashMap<String, MimoLoginSession>>,
}

impl MimoLoginStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, session: MimoLoginSession, now_ms: i64) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, s| !s.is_expired(now_ms));
        map.insert(session.state.clone(), session);
    }

    /// Clone of the live session for `state`, pruning it if expired.
    pub fn get_clone(&self, state: &str, now_ms: i64) -> Option<MimoLoginSession> {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(state) {
            Some(s) if !s.is_expired(now_ms) => Some(s.clone()),
            Some(_) => {
                map.remove(state);
                None
            }
            None => None,
        }
    }

    /// Merge a worked-on clone back: jar entries union (incoming wins per
    /// key), `Done` status wins, creation time (TTL anchor) is preserved.
    /// No-op if the session was consumed/expired meanwhile.
    pub fn merge_back(&self, session: MimoLoginSession, now_ms: i64) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(existing) = map.get_mut(&session.state) else {
            return;
        };
        if existing.is_expired(now_ms) {
            map.remove(&session.state);
            return;
        }
        for cookie in session.jar {
            let key = cookie.key();
            existing.jar.retain(|c| c.key() != key);
            existing.jar.push(cookie);
        }
        if session.status == SessionStatus::Done {
            existing.status = SessionStatus::Done;
        }
        existing.proxy_url = session.proxy_url;
    }

    pub fn remove(&self, state: &str) -> Option<MimoLoginSession> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(state)
    }

    pub fn prune_expired(&self, now_ms: i64) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, s| !s.is_expired(now_ms));
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

// ---------- URL rewriting (mimo-server base <-> /__mimo_login/mimo) ----------

/// `encodeURIComponent` — unreserved: A-Z a-z 0-9 - _ . ! ~ * ' ( ).
fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric()
            || matches!(c, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')')
        {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `encodingVariants(s)` — s plus 3 rounds of encodeURIComponent
/// (`mimoLoginSession.js:311-320` delegates to the Rust port; see
/// `crates/auth/src/session.rs` `rewrite_mimo_bases`).
fn encoding_variants(s: &str) -> Vec<String> {
    let mut out = vec![s.to_string()];
    let mut cur = s.to_string();
    for _ in 0..3 {
        cur = encode_uri_component(&cur);
        out.push(cur.clone());
    }
    out
}

fn strip_protocol(s: &str) -> String {
    // `x.replace(/^https?:/, "")` — keeps the `//`.
    for proto in ["https:", "http:"] {
        if let Some(rest) = s.strip_prefix(proto) {
            return rest.to_string();
        }
    }
    s.to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewriteDirection {
    /// mimo/account bases -> same-origin proxy space.
    ToProxy,
    /// Proxy space -> upstream bases (undo before hitting Xiaomi, so the
    /// callback `_sign` validation still passes; `mimoLoginSession.js:464-466`).
    ToUpstream,
}

/// Typed port of `rewriteMimoBases` (`mimoLoginSession.js:318-320`, body in
/// `crates/auth/src/session.rs`). `extra_bases` lets the server include an
/// operator/test upstream override base in the rewrite table; production
/// passes an empty slice and only the five cluster bases + account origin
/// are rewritten.
pub fn rewrite_mimo_bases(
    text: &str,
    direction: RewriteDirection,
    origin: &str,
    upstream_base: Option<&str>,
    account_base: &str,
    extra_bases: &[&str],
) -> String {
    if text.is_empty() {
        return String::new();
    }
    let proxy_base = format!("{origin}/__mimo_login/mimo");
    let mut bases: Vec<String> = MIMO_BASES.iter().map(|(_, u)| u.to_string()).collect();
    for extra in extra_bases {
        let extra = extra.trim_end_matches('/');
        if !extra.is_empty() && !bases.iter().any(|b| b == extra) {
            bases.push(extra.to_string());
        }
    }
    let to_proxy = direction == RewriteDirection::ToProxy;
    let from_bases: Vec<String> = if to_proxy {
        bases.clone()
    } else {
        vec![proxy_base.clone()]
    };
    let to_base: String = if to_proxy {
        proxy_base.clone()
    } else {
        upstream_base.unwrap_or(bases[0].as_str()).to_string()
    };
    let mut out = text.to_string();
    for from_base in &from_bases {
        let variants = [
            from_base.clone(),
            from_base.replacen("https://", "http://", 1),
            strip_protocol(from_base),
            from_base.replace('/', "\\/"),
            from_base
                .replacen("https://", "http://", 1)
                .replace('/', "\\/"),
        ];
        let to_variants = [
            to_base.clone(),
            to_base.replacen("https://", "http://", 1),
            to_base.clone(),
            to_base.replace('/', "\\/"),
            to_base.replace('/', "\\/"),
        ];
        for i in 0..variants.len() {
            let from_list = encoding_variants(&variants[i]);
            let to_list = encoding_variants(&to_variants[i]);
            for j in 0..from_list.len() {
                if !from_list[j].is_empty() {
                    out = out.replace(&from_list[j], &to_list[j]);
                }
            }
        }
    }
    // account.xiaomi.com block (account_base is ACCOUNT_BASE in production).
    let account_base = account_base.trim_end_matches('/');
    let acct_host = account_base
        .split("://")
        .nth(1)
        .unwrap_or(account_base)
        .split('/')
        .next()
        .unwrap_or(ACCOUNT_HOST);
    let acct_origins = [
        format!("https://{acct_host}"),
        format!("http://{acct_host}"),
        format!("//{acct_host}"),
    ];
    if to_proxy {
        let to_l = encoding_variants(origin);
        for a in &acct_origins {
            let from_l = encoding_variants(a);
            for i in 0..from_l.len() {
                out = out.replace(&from_l[i], &to_l[i]);
            }
        }
    } else {
        let to_a = encoding_variants(account_base);
        let to_a_escaped = encoding_variants(&account_base.replace('/', "\\/"));
        let from_l = encoding_variants(origin);
        let from_l_proto = encoding_variants(&strip_protocol(origin));
        let from_l_escaped = encoding_variants(&origin.replace('/', "\\/"));
        for i in 0..from_l.len() {
            out = out.replace(&from_l[i], &to_a[i]);
            out = out.replace(&from_l_proto[i], &to_a[i]);
            out = out.replace(&from_l_escaped[i], &to_a_escaped[i]);
        }
    }
    out
}

/// `deRewriteUrl` (`mimoLoginSession.js:324-326`).
pub fn de_rewrite_url(
    raw_url: &str,
    origin: &str,
    upstream_base: Option<&str>,
    account_base: &str,
    extra_bases: &[&str],
) -> String {
    rewrite_mimo_bases(
        raw_url,
        RewriteDirection::ToUpstream,
        origin,
        upstream_base,
        account_base,
        extra_bases,
    )
}

/// `isAccountProxyPath` (`mimoLoginSession.js:329-333`): inverted — proxy
/// EVERYTHING except the app's own paths, only consulted while a login
/// session is present. App file/prefix lists per the Rust port in
/// `crates/auth/src/session.rs` `is_account_proxy_path`.
pub fn is_account_proxy_path(pathname: &str) -> bool {
    const APP_FILES: [&str; 10] = [
        "/favicon.svg",
        "/favicon.ico",
        "/file.svg",
        "/globe.svg",
        "/next.svg",
        "/vercel.svg",
        "/window.svg",
        "/sw.js",
        "/robots.txt",
        "/manifest.webmanifest",
    ];
    const APP_PREFIXES: [&str; 11] = [
        "/_next/",
        "/api/",
        "/dashboard",
        "/v1/",
        "/v1beta/",
        "/login",
        "/landing",
        "/__mimo_login/",
        "/i18n/",
        "/icons/",
        "/providers/",
    ];
    let is_app = APP_FILES.contains(&pathname)
        || APP_PREFIXES.iter().any(|pre| {
            if pre.ends_with('/') {
                pathname == *pre || pathname.starts_with(pre)
            } else {
                pathname == *pre || pathname.starts_with(&format!("{pre}/"))
            }
        });
    !is_app
}

/// `isMimoTakeoverPath` (`mimoLoginSession.js:336-338`).
pub fn is_mimo_takeover_path(pathname: &str) -> bool {
    pathname.starts_with("/__mimo_login/mimo/")
}

/// `takeoverUpstreamPath` (`mimoLoginSession.js:342-344`).
pub fn takeover_upstream_path(pathname: &str) -> String {
    let sliced = pathname.strip_prefix("/__mimo_login/mimo").unwrap_or("");
    if sliced.is_empty() {
        "/".to_string()
    } else {
        sliced.to_string()
    }
}

/// Headers never forwarded to the upstream account host
/// (`STRIP_UPSTREAM_HEADERS`, `mimoLoginSession.js:447-452`; pinned by
/// `tests/unit/xiaomi-mimo-login-session-security.test.js:17-21`).
pub const STRIP_UPSTREAM_HEADERS: [&str; 11] = [
    "host",
    "cookie",
    "connection",
    "content-length",
    "transfer-encoding",
    "keep-alive",
    "upgrade",
    "expect",
    "proxy-connection",
    // Credentials for the app itself — must never reach a third-party upstream.
    "authorization",
    "proxy-authorization",
];

pub fn is_stripped_upstream_header(name: &str) -> bool {
    STRIP_UPSTREAM_HEADERS.contains(&name.to_lowercase().as_str())
}

/// Session verdict (`login/status/route.js:14-23`): expired when no session or
/// a supplied `state` mismatches `sess.state`; otherwise the effective status
/// (`done` once an identity exists).
/// Returns `(status, body)` mirroring the route responses.
pub fn poll_verdict(
    query_state: Option<&str>,
    sess: Option<&Value>,
    identity: Option<&Value>,
) -> (u16, Value) {
    let state = query_state.unwrap_or("");
    match sess {
        None => (404, json!({"status": "expired"})),
        Some(s) => {
            let sess_state = s.get("state").and_then(Value::as_str).unwrap_or("");
            if !state.is_empty() && sess_state != state {
                return (404, json!({"status": "expired"}));
            }
            let status = s.get("status").and_then(Value::as_str).unwrap_or_default();
            let effective = if status == "done" || truthy_identity(identity) {
                "done"
            } else {
                "pending"
            };
            let region = s.get("region").cloned().unwrap_or(Value::Null);
            if effective == "done" {
                match identity {
                    Some(id) if id.is_object() => {
                        let mut body = serde_json::Map::new();
                        body.insert("status".into(), json!("done"));
                        body.insert("region".into(), region);
                        for (k, v) in id.as_object().unwrap() {
                            body.insert(k.clone(), v.clone());
                        }
                        (200, Value::Object(body))
                    }
                    _ => (
                        200,
                        json!({"status": "error", "error": "session captured but passToken missing"}),
                    ),
                }
            } else {
                (200, json!({"status": "pending", "region": region}))
            }
        }
    }
}

fn truthy_identity(id: Option<&Value>) -> bool {
    matches!(id, Some(v) if v.is_object())
}
