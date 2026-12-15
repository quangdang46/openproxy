//! DOM-bound web executors: gemini-web chat + images and
//! muse-web chat + image/video, driven over CDP against a pooled
//! browser (`browser_pool` lease endpoint + `cdp_page::CdpPage`),
//! plus chatgpt-web image generation over its plain-HTTP
//! picture_v2 flow and the chatgpt-web Turnstile browser
//! fallback: the logged-in page's own first-party module solves
//! Sentinel/Turnstile in-page and posts the conversation there,
//! exactly as the oracle clean-room path does.
//!
//! Oracle sources: `js/9router/open-sse/executors/gemini-web.js`
//! (+ `gemini-web/{domCapture,imageGen,modeSelection}.js`),
//! `executors/muse-web.js` (+ `muse-web/{dom,session}.js`),
//! `executors/chatgpt-web/imageGenHttp.js`. Pure shaping already
//! ported in sibling modules is reused (`executors_gemini_web::
//! build_gemini_prompt`, `gemini_web::build_image_prompt`,
//! `gemini_web_mode_selection`, `muse_web::{fill_input_script,
//! attach_file_script, fetch_as_base64_script}`,
//! `muse_web_prompt::flatten_messages`,
//! `precise_web::{muse_renew_session, chatgpt_sentinel_headers}`).
//!
//! Session requirement (honest limit): these transports need a
//! real logged-in web session — the stored cookie credential from
//! web-login capture / manual paste (gemini `__Secure-1PSID[TS]`,
//! muse `hatch_sess` + rotating cookies, chatgpt session cookie)
//! seeded into a pooled Chromium page. There is no plain-HTTP
//! protocol for gemini/muse chat in the oracle; when no browser
//! binary exists the pool acquire fails and the caller must
//! surface 503 (see [`browser_unavailable_message`]), never a
//! fabricated reply. Nothing here was verified against a live
//! account; the DOM/network behaviour is proven against local
//! fixture pages mimicking the oracle selectors in tests below.
//!
//! DOM entry points are synchronous (CDP over std sockets);
//! async callers run them on a blocking thread. The muse async
//! wrappers renew the session first
//! and return the rotated cookie header for persistence.
//!
//! Deliberate divergences from the oracle, all documented at the
//! site: gemini base reply state is read before Enter (oracle
//! reads after, racing an instant reply); gemini quota watching
//! uses an in-page fetch/XHR hook instead of Playwright response
//! events (CDP cannot re-read streamed bodies either); request
//! validation that needs no page (tools, missing cookie/prompt,
//! unknown gemini model mode) runs before browser connect with
//! the oracle's exact status/message; the oracle's latent
//! `hasTools` ReferenceError in gemini-web.js execute (tools are
//! already rejected with 400 above it) is not reproduced.

#![forbid(unsafe_code)]

use crate::cdp_page::CdpPage;
use crate::gemini_web_mode_selection::{
    GeminiModelMode, describe_mode_selection_failure, resolve_gemini_model_mode,
};
use crate::precise_chat::ChatOutcome;
use crate::precise_media::{TransportError, TransportResult};
use openproxy_core::upstream_body::{
    MAX_UPSTREAM_BODY_BYTES, MAX_UPSTREAM_MEDIA_BYTES, read_body_capped, read_body_prefix,
    read_json_capped, read_text_capped,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn err(status: u16, message: impl Into<String>) -> TransportError {
    TransportError::new(status, message)
}
fn upstream(message: impl Into<String>) -> TransportError {
    err(502, message)
}

/// Oracle missing-browser 503 text (`isMissingBrowserExecutable`
/// branch in both executors). The coordinator maps a pool
/// `BrowserError::Unavailable` to this message + status 503.
pub fn browser_unavailable_message(provider: &str) -> String {
    if provider == "chatgpt-web" {
        // Oracle chatgpt-web.js missing-browser 503 text.
        return "ChatGPT Web requires a Chrome/Chromium browser (headed). Install Google Chrome \
                on the host (or set CHATGPT_WEB_CHROME_PATH), and run `npx playwright-core install chromium`."
            .to_string();
    }
    let name = match provider {
        "gemini-web" => "Gemini Web",
        "muse-web" => "Muse Web",
        _ => "This provider",
    };
    format!(
        "{name} needs a Chrome/Chromium binary. Install Google Chrome, set NINEROUTER_BROWSER_BIN \
         or CHROME_PATH to an existing Chrome, or run `npx playwright-core install chromium`."
    )
}

/// One generated media artifact (oracle `{b64, mime, width?,
/// height?}` from `generateMedia`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomMedia {
    pub b64: String,
    pub mime: String,
    pub width: Option<u64>,
    pub height: Option<u64>,
}

/// Normalize a stored web-session credential into cookie pairs:
/// strips a pasted `Cookie:` prefix, accepts a browser-export
/// JSON array / `{cookies: [...]}` or a `name=value; …` header
/// (attributes dropped), and treats a bare token as
/// `default_name`'s value when given. Mirrors oracle
/// `normalizeGeminiCookieInput` / `normalizeCookieHeaderInput` +
/// `toPlaywrightCookies` pair extraction; unparseable JSON
/// yields no pairs (callers report the missing credential).
pub fn normalize_dom_cookie(raw: &str, default_name: Option<&str>) -> Vec<(String, String)> {
    let mut text = raw.trim();
    if text.len() > 7 && text[..7].eq_ignore_ascii_case("cookie:") {
        text = text[7..].trim();
    }
    if text.is_empty() {
        return Vec::new();
    }
    if text.starts_with('[') || text.starts_with('{') {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return Vec::new();
        };
        let list = match &value {
            Value::Array(items) => Some(items.clone()),
            Value::Object(map) => map.get("cookies").and_then(Value::as_array).cloned(),
            _ => None,
        };
        return list
            .unwrap_or_default()
            .iter()
            .filter_map(|item| {
                let name = item.get("name")?.as_str()?.trim().to_string();
                let value = item.get("value")?.as_str()?.trim().to_string();
                (!name.is_empty() && !value.is_empty()).then_some((name, value))
            })
            .collect();
    }
    if !text.contains('=') {
        return match default_name {
            Some(name) => vec![(name.to_string(), text.to_string())],
            None => Vec::new(),
        };
    }
    const ATTRS: [&str; 8] = [
        "path",
        "domain",
        "expires",
        "max-age",
        "secure",
        "httponly",
        "samesite",
        "partitioned",
    ];
    text.split(';')
        .filter_map(|part| {
            let (name, value) = part.trim().split_once('=')?;
            let name = name.trim();
            let value = value.trim();
            if name.is_empty() || value.is_empty() || ATTRS.contains(&name.to_lowercase().as_str())
            {
                None
            } else {
                Some((name.to_string(), value.to_string()))
            }
        })
        .collect()
}

/// Cookie domain + secure flag for seeding `page_url`: the
/// oracle's registrable domain (`.google.com` / `.muse.ai`) when
/// the page is on it, else the page host itself (fixture pages);
/// secure only on https (oracle entries are always secure, which
/// Chrome would drop on a plain-http fixture).
fn cookie_target(page_url: &str, default_domain: &str) -> (String, bool) {
    let Ok(url) = url::Url::parse(page_url) else {
        return (default_domain.to_string(), true);
    };
    let host = url.host_str().unwrap_or_default().to_string();
    let bare = default_domain.strip_prefix('.').unwrap_or(default_domain);
    let domain = if host == bare || host.ends_with(&format!(".{bare}")) {
        default_domain.to_string()
    } else {
        host
    };
    (domain, url.scheme() == "https")
}

fn outcome(content: String, deltas: Vec<String>) -> ChatOutcome {
    ChatOutcome {
        content,
        deltas,
        finish_reason: "stop".to_string(),
        ..Default::default()
    }
}

fn tools_rejected(body: &Value, provider_name: &str) -> Option<TransportError> {
    // Oracle: any non-empty tools/functions (or a non-array
    // truthy value) is a clean 400 — the web agents ignore
    // prompt-level tool contracts.
    for (key, label) in [
        ("tools", "OpenAI function tools"),
        ("functions", "legacy function tools"),
    ] {
        match body.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) if items.is_empty() => {}
            Some(_) => {
                return Some(err(
                    400,
                    format!("{provider_name} does not support {label}"),
                ));
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// gemini-web (executors/gemini-web.js + gemini-web/*)
// ---------------------------------------------------------------------------

pub const GEMINI_WEB_URL: &str = "https://gemini.google.com/app";
const GEMINI_DEFAULT_MODEL: &str = "gemini-2.5-pro";

#[derive(Debug, Clone)]
pub struct GeminiDomOptions {
    /// Page URL override seam (fixture pages); default
    /// `https://gemini.google.com/app`.
    pub page_url: Option<String>,
    /// Reply/image poll interval (oracle 400 ms chat, 1 s image;
    /// this scales both).
    pub poll_interval: Duration,
    pub composer_timeout: Duration,
    pub reply_timeout: Duration,
    pub first_token_timeout: Duration,
    pub image_timeout: Duration,
    /// Pause between insertText and Enter (oracle 300 ms).
    pub send_pause: Duration,
}

impl Default for GeminiDomOptions {
    fn default() -> Self {
        Self {
            page_url: None,
            poll_interval: Duration::from_millis(400),
            composer_timeout: Duration::from_secs(10),
            reply_timeout: Duration::from_secs(60),
            first_token_timeout: Duration::from_secs(30),
            image_timeout: Duration::from_secs(120),
            send_pause: Duration::from_millis(300),
        }
    }
}

const GEMINI_READ_REPLY_STATE: &str = r#"(() => {
  const msgs = [...document.querySelectorAll('model-response, message-content')];
  const last = msgs.length ? (msgs[msgs.length - 1].innerText || '').trim() : '';
  return {
    count: msgs.length,
    lastText: last,
    generating: !!document.querySelector('[data-test-id="thinking-overlay-content"], button[aria-label*="Stop" i]'),
  };
})()"#;

const GEMINI_READ_IMAGE_STATE: &str = r#"(() => {
  const msgs = [...document.querySelectorAll('model-response, message-content')];
  const last = msgs.length ? msgs[msgs.length - 1] : null;
  const imgs = last
    ? [...last.querySelectorAll('img')].map((i) => ({
        src: i.currentSrc || i.src || '',
        w: i.naturalWidth || 0,
        h: i.naturalHeight || 0,
      }))
    : [];
  return {
    count: msgs.length,
    generating: !!document.querySelector('[data-test-id="thinking-overlay-content"], button[aria-label*="Stop" i]'),
    images: imgs.filter((i) => i.src && !i.src.includes('gstatic') && i.w > 0),
  };
})()"#;

/// In-page quota watcher (oracle `watchGeminiQuota` via Playwright
/// response events; CDP cannot re-read streamed batchexecute
/// bodies, so hook fetch/XHR before page JS runs and record the
/// quota rejection on `window.__openproxyGeminiQuota`).
const GEMINI_QUOTA_HOOK: &str = r#"(() => {
  if (window.__openproxyGeminiQuotaHook) return;
  window.__openproxyGeminiQuotaHook = true;
  const QUOTA = /used all of your requests|quota will reset|quota exceeded|reached your limit/i;
  const check = (url, text) => {
    try {
      if (String(url).includes('/BardChatUi/data/batchexecute') && QUOTA.test(text || '')) {
        window.__openproxyGeminiQuota =
          'Gemini says this account is out of quota: "You\'ve used all of your requests for this feature" — wait for the reset, or add another account';
      }
    } catch (e) {}
  };
  const origFetch = window.fetch;
  if (origFetch) {
    window.fetch = function (...args) {
      const p = origFetch.apply(this, args);
      try {
        p.then((res) => { try { res.clone().text().then((t) => check(args[0] && (args[0].url || args[0]), t)).catch(() => {}); } catch (e) {} }).catch(() => {});
      } catch (e) {}
      return p;
    };
  }
  const origOpen = XMLHttpRequest.prototype.open;
  XMLHttpRequest.prototype.open = function (method, url, ...rest) {
    this.__openproxyUrl = url;
    this.addEventListener('load', () => { try { check(this.__openproxyUrl, this.responseText); } catch (e) {} });
    return origOpen.call(this, method, url, ...rest);
  };
})()"#;

fn gemini_quota(page: &mut CdpPage) -> Option<String> {
    page.evaluate("window.__openproxyGeminiQuota || null")
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|s| !s.is_empty())
}

/// `None` when the composer is usable,
/// else the named cause (quota / refused session / marketing
/// bounce). Plain-Error in the oracle → status 500.
fn gemini_app_blocker(
    page: &mut CdpPage,
    poll_interval: Duration,
) -> TransportResult<Option<String>> {
    let composer = page
        .evaluate("document.querySelectorAll('.ql-editor, [contenteditable=\"true\"]').length")
        .ok()
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if composer > 0 {
        return Ok(None);
    }
    if let Some(quota) = gemini_quota(page) {
        return Ok(Some(quota));
    }
    let text = page
        .evaluate("document.body ? document.body.innerText.slice(0, 2000) : ''")
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let lower = text.to_lowercase();
    if [
        "something went wrong",
        "try again later",
        "unusual traffic",
        "verify you are human",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return Ok(Some(
            "Gemini refused the request (\"Something went wrong\") — the Google account cannot open Gemini. Sign in again, or enable Gemini Apps Activity for the account"
                .to_string(),
        ));
    }
    let url = page.url();
    let on_app = url.contains("/app/") || url.ends_with("/app") || url.contains("/app?");
    let marketing = lower.contains("chat with gemini") || !on_app;
    if marketing {
        // The quota RPC lands ~1s after the bounce; give it a
        // moment before blaming the session (oracle 12 × 400 ms).
        for _ in 0..12 {
            if let Some(quota) = gemini_quota(page) {
                return Ok(Some(quota));
            }
            std::thread::sleep(poll_interval);
        }
        return Ok(Some(
            "Gemini did not open a chat session — open dashboard/providers/gemini-web, click Login via Browser and sign in to Google again (the account may also need Gemini Apps Activity enabled)"
                .to_string(),
        ));
    }
    Ok(None)
}

fn gemini_wait_composer(page: &mut CdpPage, options: &GeminiDomOptions) -> TransportResult<()> {
    let deadline = Instant::now() + options.composer_timeout;
    while Instant::now() < deadline {
        let composer = page
            .evaluate("document.querySelectorAll('.ql-editor, [contenteditable=\"true\"]').length")
            .ok()
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        if composer > 0 {
            return Ok(());
        }
        if let Some(blocker) = gemini_app_blocker(page, options.poll_interval)? {
            return Err(err(500, blocker));
        }
        std::thread::sleep(options.poll_interval);
    }
    if let Some(quota) = gemini_quota(page) {
        return Err(err(500, quota));
    }
    Err(err(
        500,
        format!(
            "Gemini composer did not appear within {}s (final URL: {})",
            options.composer_timeout.as_secs(),
            page.url()
        ),
    ))
}

struct GeminiReplyState {
    count: u64,
    last_text: String,
    generating: bool,
}

fn gemini_read_reply(page: &mut CdpPage) -> GeminiReplyState {
    // Page navigating mid-poll reads as "no change yet" (oracle).
    let value = page
        .evaluate(GEMINI_READ_REPLY_STATE)
        .unwrap_or(Value::Null);
    GeminiReplyState {
        count: value.get("count").and_then(Value::as_u64).unwrap_or(0),
        last_text: value
            .get("lastText")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        generating: value
            .get("generating")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

/// Oracle `waitForGeminiReply` (domCapture.js): deltas only once
/// the thinking overlay clears; done after 5 stable polls,
/// force-done after 20 regardless.
fn gemini_wait_reply(
    page: &mut CdpPage,
    base: &GeminiReplyState,
    options: &GeminiDomOptions,
) -> TransportResult<(String, Vec<String>)> {
    const STABLE_POLLS_DONE: u32 = 5;
    const STABLE_POLLS_FORCE: u32 = 20;
    let started = Instant::now();
    let mut emitted = String::new();
    let mut deltas: Vec<String> = Vec::new();
    let mut last: Option<String> = None;
    let mut stable = 0u32;
    let mut got_first = false;
    loop {
        let elapsed = started.elapsed();
        if elapsed > options.reply_timeout {
            return Err(err(500, "Gemini reply timed out"));
        }
        if !got_first && elapsed > options.first_token_timeout {
            return Err(err(500, "no first token from Gemini"));
        }
        std::thread::sleep(options.poll_interval);
        let state = gemini_read_reply(page);
        let text = state.last_text;
        let is_new = state.count > base.count || (!text.is_empty() && text != base.last_text);
        if !is_new || text.is_empty() {
            continue;
        }
        got_first = true;
        if last.as_deref() != Some(text.as_str()) {
            last = Some(text.clone());
            stable = 0;
        } else {
            stable += 1;
        }
        if !state.generating && text != emitted {
            let delta = text
                .strip_prefix(emitted.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| text.clone());
            if !delta.is_empty() {
                emitted = text.clone();
                deltas.push(delta);
            }
        }
        if stable >= STABLE_POLLS_FORCE {
            return Ok((if emitted.is_empty() { text } else { emitted }, deltas));
        }
        if !state.generating && stable >= STABLE_POLLS_DONE && text == emitted {
            return Ok((emitted, deltas));
        }
    }
}

/// One selectable UI mode (oracle modeSelection.js descriptors).
struct UiMode {
    toggle_selector: &'static str,
    indicator_selector: &'static str,
    pattern_source: String,
    pattern_flags: String,
}

/// Click the toggle, then READ BACK
/// the active-mode indicator — a click landing is never itself
/// success. Returns the failure reason when unconfirmed.
fn gemini_select_ui_mode(
    page: &mut CdpPage,
    mode: &UiMode,
    poll_interval: Duration,
) -> Result<(), &'static str> {
    let wait_for = |page: &mut CdpPage, selector: &str| -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let found = page
                .evaluate(&format!(
                    "!!document.querySelector({})",
                    serde_json::to_string(selector).unwrap_or_default()
                ))
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if found {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(poll_interval);
        }
    };
    if !wait_for(page, mode.toggle_selector) {
        return Err("control_not_found");
    }
    let _ = page.evaluate(&format!(
        "(() => {{ const el = document.querySelector({}); if (el) el.click(); return !!el; }})()",
        serde_json::to_string(mode.toggle_selector).unwrap_or_default()
    ));
    if !wait_for(page, mode.indicator_selector) {
        return Err("indicator_not_found");
    }
    let text = page
        .evaluate(&format!(
            "(() => {{ const el = document.querySelector({}); return el ? (el.textContent || el.innerText || '') : ''; }})()",
            serde_json::to_string(mode.indicator_selector).unwrap_or_default()
        ))
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    // The flash descriptor's JS pattern carries a negative
    // lookahead (`\bflash\b(?!.*\blite\b)`) the regex
    // crate cannot compile; translate it to a positive match
    // plus a lite-absence check. Other descriptors compile as-is.
    let (source, forbid_lite) = match mode.pattern_source.split_once("(?!") {
        Some((head, _)) => (head.to_string(), mode.pattern_source.contains("lite")),
        None => (mode.pattern_source.clone(), false),
    };
    let regex = regex::RegexBuilder::new(&source)
        .case_insensitive(mode.pattern_flags.contains('i'))
        .build();
    let lite = regex::RegexBuilder::new(r"\blite\b")
        .case_insensitive(true)
        .build()
        .is_ok_and(|re| re.is_match(&text));
    match regex {
        Ok(re) if re.is_match(&text) && !(forbid_lite && lite) => Ok(()),
        _ => Err("indicator_mismatch"),
    }
}

fn gemini_open_page(
    cdp_endpoint: &str,
    cookie_pairs: &[(String, String)],
    options: &GeminiDomOptions,
) -> TransportResult<CdpPage> {
    let page_url = options
        .page_url
        .clone()
        .unwrap_or_else(|| GEMINI_WEB_URL.to_string());
    let mut page = CdpPage::connect(cdp_endpoint)?;
    let (domain, secure) = cookie_target(&page_url, ".google.com");
    page.set_cookies(cookie_pairs, &domain, secure)?;
    page.add_script_on_new_document(GEMINI_QUOTA_HOOK)?;
    page.navigate(&page_url);
    gemini_wait_composer(&mut page, options)?;
    Ok(page)
}

fn gemini_send_prompt(
    page: &mut CdpPage,
    prompt: &str,
    options: &GeminiDomOptions,
) -> TransportResult<()> {
    // Focus the composer (oracle inputEl.click()).
    let _ = page.evaluate(
        "(() => { const el = document.querySelector('.ql-editor, [contenteditable=\"true\"]'); if (el) { el.focus(); el.click(); } return !!el; })()",
    );
    page.insert_text(prompt)?;
    std::thread::sleep(options.send_pause);
    page.press_enter()
}

/// gemini-web chat turn (oracle `GeminiWebExecutor.execute`,
/// buffered: `ChatOutcome.deltas` carries the DOM delta sequence
/// for SSE re-emission). `model: None` uses the account default
/// with no mode-selection attempt; an explicit model must be a
/// selectable advertised mode, verified by indicator read-back
/// or rejected 400 `unsupported_control_for_provider` (message
/// text carries the code, oracle error-object shape).
struct GeminiPrepared {
    cookie_pairs: Vec<(String, String)>,
    prompt: String,
    explicit_model: Option<String>,
    mode: Option<crate::gemini_web_mode_selection::ModelModeDescriptor>,
    wants_extended_thinking: bool,
}

fn gemini_prepare(
    cookie_header: &str,
    model: Option<&str>,
    body: &Value,
) -> TransportResult<GeminiPrepared> {
    if let Some(rejected) = tools_rejected(body, "Gemini Web") {
        return Err(rejected);
    }
    let cookie_pairs = normalize_dom_cookie(cookie_header, Some("__Secure-1PSID"));
    if cookie_pairs.is_empty() {
        return Err(err(401, "Missing Gemini cookies"));
    }
    let messages = body.get("messages").cloned().unwrap_or_else(|| json!([]));
    let prompt = crate::executors_gemini_web::build_gemini_prompt(messages.clone())
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let has_user = messages
        .as_array()
        .map(|items| {
            items.iter().any(|m| {
                m.get("role").and_then(Value::as_str) == Some("user")
                    && m.get("content")
                        .and_then(Value::as_str)
                        .is_some_and(|c| !c.trim().is_empty())
            })
        })
        .unwrap_or(false);
    if prompt.is_empty() || !has_user {
        return Err(err(400, "No user message found"));
    }
    // Validate the requested mode before touching the browser
    // (oracle validates on-page; same 400/message, earlier).
    let explicit_model = model.map(str::trim).filter(|m| !m.is_empty());
    let mode = match explicit_model {
        None => None,
        Some(model_id) => match resolve_gemini_model_mode(model_id) {
            GeminiModelMode::Descriptor(descriptor) => Some(descriptor),
            _ => {
                return Err(err(
                    400,
                    describe_mode_selection_failure(&json!(model_id), "unknown_model")
                        .unwrap_or_else(|_| "unknown gemini-web model".to_string()),
                ));
            }
        },
    };
    let wants_extended_thinking = crate::gemini_web_capabilities::requests_thinking_budget(
        body.get("reasoning_effort").unwrap_or(&Value::Null),
    );
    Ok(GeminiPrepared {
        cookie_pairs,
        prompt,
        explicit_model: explicit_model.map(str::to_string),
        mode,
        wants_extended_thinking,
    })
}

/// Cheap gemini-web request validation (tools / cookie / user
/// message / known model mode) with oracle statuses, for callers
/// that must validate before acquiring a pooled browser so a
/// browser-less host does not mask 400/401 behind 503.
pub fn gemini_web_precheck(
    cookie_header: &str,
    model: Option<&str>,
    body: &Value,
) -> TransportResult<()> {
    gemini_prepare(cookie_header, model, body).map(|_| ())
}

pub fn gemini_web_chat(
    cdp_endpoint: &str,
    cookie_header: &str,
    model: Option<&str>,
    body: &Value,
    options: &GeminiDomOptions,
) -> TransportResult<ChatOutcome> {
    let GeminiPrepared {
        cookie_pairs,
        prompt,
        explicit_model,
        mode,
        wants_extended_thinking,
    } = gemini_prepare(cookie_header, model, body)?;
    let mut page = gemini_open_page(cdp_endpoint, &cookie_pairs, options)?;
    if let (Some(model_id), Some(descriptor)) = (explicit_model.as_deref(), mode)
        && !descriptor.is_default
    {
        let ui_mode = UiMode {
            toggle_selector: descriptor.toggle_selector.unwrap_or_default(),
            indicator_selector: descriptor.active_indicator_selector.unwrap_or_default(),
            pattern_source: descriptor
                .expected_indicator_pattern
                .map(|p| p.source.to_string())
                .unwrap_or_default(),
            pattern_flags: descriptor
                .expected_indicator_pattern
                .map(|p| p.flags.to_string())
                .unwrap_or_default(),
        };
        if let Err(reason) = gemini_select_ui_mode(&mut page, &ui_mode, options.poll_interval) {
            return Err(err(
                400,
                describe_mode_selection_failure(&json!(model_id), reason)
                    .unwrap_or_else(|_| "gemini-web mode selection failed".to_string()),
            ));
        }
    }
    if wants_extended_thinking {
        // Oracle GEMINI_WEB_EXTENDED_THINKING_MODE descriptor.
        let ui_mode = UiMode {
            toggle_selector: "[data-test-id=\"deep-think-toggle\"], button[aria-label*=\"extended thinking\" i], button[aria-label*=\"deep think\" i]",
            indicator_selector: "[data-test-id=\"deep-think-toggle\"][aria-pressed=\"true\"], [data-test-id=\"deep-think-toggle\"].is-active",
            pattern_source: "thinking|deep think".to_string(),
            pattern_flags: "i".to_string(),
        };
        if let Err(reason) = gemini_select_ui_mode(&mut page, &ui_mode, options.poll_interval) {
            return Err(err(
                400,
                describe_mode_selection_failure(&json!("Extended Thinking"), reason)
                    .unwrap_or_else(|_| "gemini-web extended thinking unavailable".to_string()),
            ));
        }
    }
    // Base state before Enter (oracle reads after; see module doc).
    let base = gemini_read_reply(&mut page);
    gemini_send_prompt(&mut page, &prompt, options)?;
    let (content, deltas) = gemini_wait_reply(&mut page, &base, options)?;
    let _ = explicit_model.as_deref().unwrap_or(GEMINI_DEFAULT_MODEL);
    Ok(outcome(content, deltas))
}

/// Oracle `fetchImageAsBase64` (imageGen.js): data: decode,
/// canvas re-encode for blob:/same-origin, fetch fallback.
fn gemini_fetch_image_script(src: &str) -> String {
    format!(
        r#"(async (url) => {{
    if (url.startsWith("data:")) {{
      const r = await fetch(url);
      const blob = await r.blob();
      return {{ ok: true, mime: blob.type || "image/png", b64: url.slice(url.indexOf(",") + 1) }};
    }}
    try {{
      const img = await new Promise((resolve, reject) => {{
        const el = new Image();
        el.onload = () => resolve(el);
        el.onerror = () => reject(new Error("img load failed"));
        el.src = url;
      }});
      const canvas = document.createElement("canvas");
      canvas.width = img.naturalWidth;
      canvas.height = img.naturalHeight;
      canvas.getContext("2d").drawImage(img, 0, 0);
      const dataUrl = canvas.toDataURL("image/png");
      return {{ ok: true, mime: "image/png", b64: dataUrl.slice(dataUrl.indexOf(",") + 1) }};
    }} catch (e) {{}}
    try {{
      const response = await fetch(url);
      if (!response.ok) return {{ ok: false, err: "status " + response.status }};
      const blob = await response.blob();
      const buf = new Uint8Array(await blob.arrayBuffer());
      let s = "";
      for (let i = 0; i < buf.length; i += 0x8000) {{
        s += String.fromCharCode(...buf.subarray(i, i + 0x8000));
      }}
      return {{ ok: true, mime: blob.type || "image/png", b64: btoa(s) }};
    }} catch (e) {{
      return {{ ok: false, err: String(e) }};
    }}
  }})({})"#,
        serde_json::to_string(src).unwrap_or_default()
    )
}

/// gemini-web image generation (oracle `generateMedia` +
/// `waitForGeminiImage`): one fresh page per image.
pub fn gemini_web_image(
    cdp_endpoint: &str,
    cookie_header: &str,
    prompt: &str,
    size: Option<&str>,
    n: u32,
    options: &GeminiDomOptions,
) -> TransportResult<Vec<DomMedia>> {
    if prompt.trim().is_empty() {
        return Err(err(400, "prompt is required for image generation"));
    }
    let cookie_pairs = normalize_dom_cookie(cookie_header, Some("__Secure-1PSID"));
    if cookie_pairs.is_empty() {
        return Err(err(401, "Missing Gemini cookies"));
    }
    let image_prompt = crate::gemini_web::build_image_prompt(
        &json!(prompt),
        &size.map(|s| json!(s)).unwrap_or(Value::Null),
    );
    let mut results = Vec::new();
    for _ in 0..n.max(1) {
        let mut page = gemini_open_page(cdp_endpoint, &cookie_pairs, options)?;
        gemini_send_prompt(&mut page, &image_prompt, options)?;
        // Oracle waitForGeminiImage: 1s poll (scaled by
        // poll_interval/400ms), 120s timeout, 30s first activity,
        // ready = img edge >= 100 and not generating.
        let poll = options.poll_interval * 5 / 2;
        let started = Instant::now();
        let mut saw_activity = false;
        let media = loop {
            if started.elapsed() > options.image_timeout {
                return Err(err(500, "Gemini image generation timed out"));
            }
            std::thread::sleep(poll);
            let state = page
                .evaluate(GEMINI_READ_IMAGE_STATE)
                .unwrap_or(Value::Null);
            let count = state.get("count").and_then(Value::as_u64).unwrap_or(0);
            let generating = state
                .get("generating")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if count > 0 || generating {
                saw_activity = true;
            }
            if !saw_activity && started.elapsed() > options.first_token_timeout {
                return Err(err(500, "no first sign of activity from Gemini"));
            }
            let ready: Vec<Value> = state
                .get("images")
                .and_then(Value::as_array)
                .map(|images| {
                    images
                        .iter()
                        .filter(|i| i.get("w").and_then(Value::as_u64).unwrap_or(0) >= 100)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            if !ready.is_empty() && !generating {
                let image = ready[ready.len() - 1].clone();
                let src = image
                    .get("src")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let fetched = page.evaluate(&gemini_fetch_image_script(&src))?;
                if fetched.get("ok").and_then(Value::as_bool) != Some(true) {
                    return Err(upstream(format!(
                        "failed to download generated image: {}",
                        fetched
                            .get("err")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                    )));
                }
                break DomMedia {
                    b64: fetched
                        .get("b64")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    mime: fetched
                        .get("mime")
                        .and_then(Value::as_str)
                        .unwrap_or("image/png")
                        .to_string(),
                    width: image.get("w").and_then(Value::as_u64),
                    height: image.get("h").and_then(Value::as_u64),
                };
            }
        };
        results.push(media);
    }
    Ok(results)
}

// ---------------------------------------------------------------------------
// muse-web (executors/muse-web.js + muse-web/{dom,session}.js)
// ---------------------------------------------------------------------------

pub const MUSE_WEB_URL: &str = "https://muse.ai";
const MUSE_NEW_THREAD_URL: &str = "https://muse.ai/thread/new";
const MUSE_DEFAULT_MODEL: &str = "muse-chat";

#[derive(Debug, Clone)]
pub struct MuseDomOptions {
    /// Thread page URL override seam (fixture pages); default
    /// `https://muse.ai/thread/new`.
    pub page_url: Option<String>,
    /// Chat poll interval (oracle 300 ms; media poll is 2×).
    pub poll_interval: Duration,
    pub page_ready_timeout: Duration,
    pub chat_timeout: Duration,
    pub first_token_timeout: Duration,
    pub image_timeout: Duration,
    pub video_timeout: Duration,
    /// Text-only-reply grace before asking the agent to attach
    /// (oracle MEDIA_GRACE image 8 s / video 90 s); `None` =
    /// oracle per-kind values.
    pub media_grace: Option<Duration>,
}

impl Default for MuseDomOptions {
    fn default() -> Self {
        Self {
            page_url: None,
            poll_interval: Duration::from_millis(300),
            page_ready_timeout: Duration::from_secs(45),
            chat_timeout: Duration::from_secs(300),
            first_token_timeout: Duration::from_secs(45),
            image_timeout: Duration::from_secs(240),
            video_timeout: Duration::from_secs(600),
            media_grace: None,
        }
    }
}

fn q(selector: &str) -> String {
    serde_json::to_string(selector).unwrap_or_default()
}

// muse-web/dom.js selectors + scripts (verbatim shapes).
const MUSE_INPUT: &str = "textarea";
const MUSE_AGENT_BUBBLE: &str = "div[class*=\"hatch-agent-bubble-bg\"]";
const MUSE_ATTACHMENT: &str = "[data-testid^=\"hatch-chat-attachment-presentation-\"]";
const MUSE_STOP_BUTTON: &str = "button[aria-label*=\"Stop\" i]";
const MUSE_APPROVAL_CARD: &str = "[data-testid=\"hatch-inline-approval-card\"]";
const MUSE_LOGIN_HINTS: [&str; 4] = [
    "log in",
    "sign in",
    "create an account",
    "use another account",
];
const MUSE_QUOTA_HINTS: [&str; 4] = [
    "out of credits",
    "usage limit",
    "limit reached",
    "token limit",
];
const MUSE_STALL_HINTS: [&str; 2] = ["Still sending", "Connecting..."];

fn muse_page_state_script() -> String {
    format!(
        r#"(() => {{
  const body = document.body ? document.body.innerText : '';
  const hydration = document.querySelector('[data-hatch-shell-hydration-state]');
  return {{
    ready: document.readyState === 'complete' && !!document.querySelector({input})
           && (!hydration || hydration.getAttribute('data-hatch-shell-hydration-state') === 'hydrated')
           && !body.includes('Connecting...'),
    hasInput: !!document.querySelector({input}),
    path: location.pathname,
    head: body.slice(0, 800),
  }};
}})()"#,
        input = q(MUSE_INPUT)
    )
}

fn muse_chat_state_script() -> String {
    format!(
        r#"(() => {{
  const scrollers = [...document.querySelectorAll('*')].filter(e => {{
    const s = getComputedStyle(e);
    return (s.overflowY === 'auto' || s.overflowY === 'scroll') && e.scrollHeight > e.clientHeight + 50;
  }});
  scrollers.forEach(e => {{ e.scrollTop = e.scrollHeight; }});
  const bubbles = [...document.querySelectorAll({bubble})];
  const last = bubbles.length ? (bubbles[bubbles.length - 1].innerText || '').trim() : '';
  const atts = [...document.querySelectorAll({attachment})].map(a => {{
    const v = a.querySelector('video'), i = a.querySelector('img');
    const m = v || i;
    return {{
      tid: a.getAttribute('data-testid') || '',
      kind: v ? 'video' : (i ? 'image' : 'unknown'),
      src: m ? (m.currentSrc || m.src || '') : '',
      w: m ? (m.videoWidth || m.naturalWidth || 0) : 0,
      h: m ? (m.videoHeight || m.naturalHeight || 0) : 0,
    }};
  }});
  const tail = document.body ? document.body.innerText.slice(-600) : '';
  return {{ agentCount: bubbles.length, lastText: last,
            generating: !!document.querySelector({stop}),
            approval: !!document.querySelector({approval}),
            attachments: atts, tail }};
}})()"#,
        bubble = q(MUSE_AGENT_BUBBLE),
        attachment = q(MUSE_ATTACHMENT),
        stop = q(MUSE_STOP_BUTTON),
        approval = q(MUSE_APPROVAL_CARD),
    )
}

fn muse_deny_approvals_script() -> String {
    format!(
        r#"(() => {{
  const denied = [];
  for (const card of document.querySelectorAll({approval})) {{
    const btn = [...card.querySelectorAll('button,[role=button]')]
      .find(b => /^(deny|decline|reject|don.t allow)$/i.test((b.innerText || '').trim()));
    if (btn && !btn.disabled) {{
      btn.click();
      denied.push(card.getAttribute('aria-label') || 'approval request');
    }}
  }}
  return denied;
}})()"#,
        approval = q(MUSE_APPROVAL_CARD)
    )
}

fn muse_last_bubble_media_script() -> String {
    format!(
        r#"(() => {{
  const bubbles = [...document.querySelectorAll({bubble})];
  const b = bubbles.length ? bubbles[bubbles.length - 1] : null;
  if (!b) return {{ links: [], html: '' }};
  const urls = [];
  const push = (u) => {{ if (u && !urls.includes(u)) urls.push(u); }};
  b.querySelectorAll('video, source').forEach(m => push(m.currentSrc || m.src || ''));
  b.querySelectorAll('a[href]').forEach(a => push(a.href || ''));
  b.querySelectorAll('img').forEach(m => push(m.currentSrc || m.src || ''));
  const text = b.innerText || '';
  const re = /https?:\/\/[^\s)<>"']+/g;
  let mm; while ((mm = re.exec(text))) push(mm[0]);
  return {{ links: urls, html: (b.outerHTML || '').slice(0, 2000) }};
}})()"#,
        bubble = q(MUSE_AGENT_BUBBLE)
    )
}

const MUSE_CLICK_SEND: &str = r#"(() => {
  const btn = [...document.querySelectorAll('button,[role=button]')]
    .filter(b => b.offsetParent !== null)
    .find(b => /send|发送/i.test((b.getAttribute('aria-label') || '') + ' ' + (b.getAttribute('data-testid') || '')));
  if (!btn) return 'missing';
  if (btn.disabled) return 'disabled';
  btn.click();
  return 'clicked';
})()"#;

#[derive(Debug, Clone, Default)]
struct MuseChatState {
    agent_count: u64,
    last_text: String,
    generating: bool,
    approval: bool,
    attachments: Vec<Value>,
    tail: String,
}

/// Quota only counts when a finished
/// agent reply itself says so (429).
fn muse_read_chat_state(page: &mut CdpPage) -> TransportResult<MuseChatState> {
    let value = page.evaluate(&muse_chat_state_script())?;
    let state = MuseChatState {
        agent_count: value.get("agentCount").and_then(Value::as_u64).unwrap_or(0),
        last_text: value
            .get("lastText")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        generating: value
            .get("generating")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        approval: value
            .get("approval")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        attachments: value
            .get("attachments")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        tail: value
            .get("tail")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    };
    let tail_lower = state.tail.to_lowercase();
    if let Some(hit) = MUSE_QUOTA_HINTS
        .iter()
        .find(|hint| tail_lower.contains(**hint))
        && !state.generating
        && state.last_text.to_lowercase().contains(hit)
    {
        let index = tail_lower.find(hit).unwrap_or(0);
        let start = index.saturating_sub(120);
        let end = (index + hit.len() + 120).min(state.tail.len());
        let snippet = state.tail[start..end]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        return Err(err(
            429,
            format!("muse.ai reports the account is out of quota: …{snippet}…"),
        ));
    }
    Ok(state)
}

/// Oracle `waitForThreadReady` (401 login redirect, 504 timeout).
fn muse_wait_ready(page: &mut CdpPage, options: &MuseDomOptions) -> TransportResult<()> {
    let deadline = Instant::now() + options.page_ready_timeout;
    let mut head = String::new();
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(250).min(options.poll_interval));
        // A busy page can leave evaluate unanswered while it
        // loads; poll again (oracle).
        if let Ok(state) = page.evaluate(&muse_page_state_script()) {
            if state.get("ready").and_then(Value::as_bool) == Some(true) {
                return Ok(());
            }
            head = state
                .get("head")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
        }
    }
    let lower = head.to_lowercase();
    if MUSE_LOGIN_HINTS.iter().any(|hint| lower.contains(hint)) {
        return Err(err(
            401,
            "muse.ai redirected to login; cookies are no longer valid",
        ));
    }
    Err(err(504, "muse.ai page did not become ready"))
}

/// Fill, click send (5 s), Enter fallback.
fn muse_send_prompt(
    page: &mut CdpPage,
    prompt: &str,
    options: &MuseDomOptions,
) -> TransportResult<()> {
    let script = crate::muse_web::fill_input_script(&json!(prompt)).map_err(upstream)?;
    let filled = page.evaluate(&script)?;
    if filled.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(upstream(format!(
            "cannot fill muse.ai chat input: {}",
            filled
                .get("err")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
        )));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if page
            .evaluate(MUSE_CLICK_SEND)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .as_deref()
            == Some("clicked")
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100).min(options.poll_interval));
    }
    page.press_enter()?;
    std::thread::sleep(Duration::from_millis(500));
    let empty = page
        .evaluate(&format!(
            "!(document.querySelector({}) || {{ value: '' }}).value",
            q(MUSE_INPUT)
        ))
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !empty {
        return Err(upstream("send button not found and Enter did not submit"));
    }
    Ok(())
}

/// Oracle `attachImages` over pre-resolved `(b64, mime)` images
/// (resolution — data URI / http fetch — happens in the async
/// wrapper; every-ref-failed is an upstream error there).
fn muse_attach_images(page: &mut CdpPage, images: &[(String, String)]) -> TransportResult<usize> {
    let mut attached = 0usize;
    for (index, (b64, mime)) in images.iter().take(8).enumerate() {
        let ext = mime
            .split('/')
            .nth(1)
            .unwrap_or("png")
            .replace("jpeg", "jpg");
        let script = crate::muse_web::attach_file_script(
            &json!(b64),
            &json!(mime),
            &json!(format!("input_{index}.{ext}")),
        )
        .map_err(upstream)?;
        let result = page.evaluate(&script)?;
        if result.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(upstream(format!(
                "failed to attach image: {}",
                result
                    .get("err")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
            )));
        }
        attached += 1;
    }
    if attached > 0 {
        std::thread::sleep(Duration::from_secs(1));
    }
    Ok(attached)
}

/// Stability-based completion (4 stable polls
/// not generating, 12 regardless), approval cards denied,
/// stall detection, deltas collected for SSE re-emission.
fn muse_poll_chat(
    page: &mut CdpPage,
    base: &MuseChatState,
    options: &MuseDomOptions,
) -> TransportResult<(String, Vec<String>)> {
    const STABLE_POLLS_DONE: u32 = 4;
    const STABLE_POLLS_FORCE: u32 = 12;
    const STALL_AFTER: Duration = Duration::from_secs(15);
    let started = Instant::now();
    let mut emitted = String::new();
    let mut deltas: Vec<String> = Vec::new();
    let mut last: Option<String> = None;
    let mut stable = 0u32;
    let mut got_first = false;
    loop {
        let elapsed = started.elapsed();
        if elapsed > options.chat_timeout {
            return Err(err(504, "assistant reply timed out"));
        }
        if !got_first && elapsed > options.first_token_timeout {
            return Err(err(504, "no first token from assistant"));
        }
        std::thread::sleep(options.poll_interval);
        let state = muse_read_chat_state(page)?;
        if state.approval {
            let _ = page.evaluate(&muse_deny_approvals_script());
            continue;
        }
        let text = state.last_text;
        let is_new =
            state.agent_count > base.agent_count || (!text.is_empty() && text != base.last_text);
        if !is_new || text.is_empty() {
            if elapsed > STALL_AFTER
                && MUSE_STALL_HINTS
                    .iter()
                    .any(|hint| state.tail.contains(hint))
            {
                return Err(err(504, "upstream workspace is stuck connecting"));
            }
            continue;
        }
        got_first = true;
        if last.as_deref() != Some(text.as_str()) {
            let delta = text
                .strip_prefix(emitted.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| text.clone());
            if !delta.is_empty() {
                emitted = text.clone();
                deltas.push(delta);
            }
            last = Some(text);
            stable = 0;
        } else {
            stable += 1;
            if (!state.generating && stable >= STABLE_POLLS_DONE) || stable >= STABLE_POLLS_FORCE {
                return Ok((emitted, deltas));
            }
        }
    }
}

pub fn muse_build_media_prompt(
    prompt: &str,
    kind: &str,
    size: Option<&str>,
    duration: Option<f64>,
    has_image: bool,
) -> String {
    let mut hints: Vec<String> = Vec::new();
    if let Some(size) = size.filter(|s| !s.is_empty()) {
        hints.push(format!("aspect ratio {size}"));
    }
    if let Some(duration) = duration.filter(|d| *d != 0.0) {
        let rendered = if duration.fract() == 0.0 {
            format!("{}", duration as i64)
        } else {
            format!("{duration}")
        };
        hints.push(format!("{rendered} seconds long"));
    }
    let verb = if kind == "image" {
        "Generate an image"
    } else if has_image {
        "Animate the attached image into a video"
    } else {
        "Generate a video"
    };
    let suffix = if hints.is_empty() {
        String::new()
    } else {
        format!(" ({})", hints.join(", "))
    };
    format!("{verb}{suffix}: {prompt}")
}

/// Best media URL from a reply bubble.
pub fn muse_pick_media_url(links: &[String], kind: &str) -> Option<String> {
    const VIDEO_EXT: [&str; 4] = [".mp4", ".webm", ".mov", ".m4v"];
    const IMAGE_EXT: [&str; 6] = [".png", ".jpg", ".jpeg", ".webp", ".gif", ".avif"];
    const MEDIA_HOSTS: [&str; 9] = [
        "videodelivery.net",
        "cloudflarestream.com",
        "cloudflarestorage.com",
        "amazonaws.com",
        "storage.googleapis.com",
        "blob.core.windows.net",
        "musecdn",
        "cdn.muse",
        "muse-cdn",
    ];
    const MEDIA_PATHS: [&str; 6] = [
        "/media/",
        "/download",
        "/dl/",
        "/video",
        "/attachment",
        "/files/",
    ];
    let exts: &[&str] = if kind == "video" {
        &VIDEO_EXT
    } else {
        &IMAGE_EXT
    };
    let score = |url: &str| -> u8 {
        let lower = url.to_lowercase();
        let path = lower
            .split('?')
            .next()
            .unwrap_or_default()
            .split('#')
            .next()
            .unwrap_or_default();
        if url.starts_with("blob:") || exts.iter().any(|ext| path.ends_with(ext)) {
            3
        } else if MEDIA_HOSTS.iter().any(|host| lower.contains(host)) {
            2
        } else if MEDIA_PATHS.iter().any(|seg| lower.contains(seg)) {
            1
        } else {
            0
        }
    };
    let mut candidates: Vec<&String> = links
        .iter()
        .filter(|url| {
            !url.is_empty() && !url.starts_with("mailto:") && !url.starts_with("javascript:")
        })
        .collect();
    // JS Array.sort is stable; sort_by_key with Reverse is too.
    candidates.sort_by_key(|url| std::cmp::Reverse(score(url)));
    candidates
        .first()
        .filter(|url| score(url) > 0)
        .map(|url| (*url).clone())
}

/// Inline attachment, then ask-to-attach
/// follow-up, then media link in the reply bubble. Soft timeout
/// while visibly generating (2.5× overrun).
fn muse_wait_media(
    page: &mut CdpPage,
    base: &MuseChatState,
    kind: &str,
    timeout: Duration,
    options: &MuseDomOptions,
) -> TransportResult<Value> {
    let base_atts = base.attachments.len();
    let mut base_count = base.agent_count;
    let grace = options.media_grace.unwrap_or(if kind == "video" {
        Duration::from_secs(90)
    } else {
        Duration::from_secs(8)
    });
    let started = Instant::now();
    let mut text_done_at: Option<Instant> = None;
    let mut denied = false;
    let mut asked_to_attach = false;
    let mut busy = false;
    loop {
        let elapsed = started.elapsed();
        if elapsed >= timeout && !(busy && elapsed < timeout.mul_f64(2.5)) {
            break;
        }
        std::thread::sleep(options.poll_interval * 2);
        let state = muse_read_chat_state(page)?;
        if state.approval {
            let _ = page.evaluate(&muse_deny_approvals_script());
            denied = true;
            text_done_at = None;
            continue;
        }
        let new_atts: Vec<Value> = state.attachments.iter().skip(base_atts).cloned().collect();
        let fresh: Vec<&Value> = new_atts
            .iter()
            .filter(|att| {
                att.get("src")
                    .and_then(Value::as_str)
                    .is_some_and(|src| !src.is_empty())
                    && att.get("kind").and_then(Value::as_str) == Some(kind)
            })
            .collect();
        if let Some(att) = fresh.last() {
            return Ok((*att).clone());
        }
        busy = state.generating
            || new_atts.iter().any(|att| {
                att.get("tid")
                    .and_then(Value::as_str)
                    .is_some_and(|tid| tid.contains(kind))
            });
        if new_atts.iter().any(|att| {
            att.get("tid")
                .and_then(Value::as_str)
                .is_some_and(|tid| tid.contains(kind))
        }) {
            text_done_at = None;
            continue;
        }
        let text = &state.last_text;
        if state.agent_count > base_count && !text.is_empty() && !state.generating {
            match text_done_at {
                None => text_done_at = Some(Instant::now()),
                Some(since) if since.elapsed() >= grace => {
                    if !asked_to_attach {
                        muse_send_prompt(
                            page,
                            &format!(
                                "Please attach the final {kind} file here in the chat{}",
                                if denied {
                                    " instead of uploading it."
                                } else {
                                    ", as a single attachment."
                                }
                            ),
                            options,
                        )?;
                        asked_to_attach = true;
                        text_done_at = None;
                        base_count = state.agent_count;
                        continue;
                    }
                    let probe = page
                        .evaluate(&muse_last_bubble_media_script())
                        .unwrap_or(Value::Null);
                    let links: Vec<String> = probe
                        .get("links")
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|item| item.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    if let Some(url) = muse_pick_media_url(&links, kind) {
                        return Ok(json!({ "src": url, "kind": kind }));
                    }
                    return Err(upstream(format!(
                        "muse.ai replied with text only: {}",
                        text.chars().take(200).collect::<String>()
                    )));
                }
                _ => {}
            }
        } else {
            text_done_at = None;
        }
    }
    Err(err(504, format!("{kind} generation timed out")))
}

fn muse_open_thread(
    cdp_endpoint: &str,
    cookie_pairs: &[(String, String)],
    options: &MuseDomOptions,
) -> TransportResult<CdpPage> {
    let page_url = options
        .page_url
        .clone()
        .unwrap_or_else(|| MUSE_NEW_THREAD_URL.to_string());
    let mut page = CdpPage::connect(cdp_endpoint)?;
    let (domain, secure) = cookie_target(&page_url, ".muse.ai");
    page.set_cookies(cookie_pairs, &domain, secure)?;
    page.navigate(&page_url);
    muse_wait_ready(&mut page, options)?;
    Ok(page)
}

/// Synchronous muse chat core over an already-renewed cookie
/// header (the async wrapper renews; direct callers may too).
pub fn muse_web_chat_dom(
    cdp_endpoint: &str,
    cookie_header: &str,
    prompt: &str,
    images: &[(String, String)],
    options: &MuseDomOptions,
) -> TransportResult<ChatOutcome> {
    let cookie_pairs = normalize_dom_cookie(cookie_header, None);
    if cookie_pairs.is_empty() {
        return Err(err(401, "Missing muse.ai cookies"));
    }
    let mut page = muse_open_thread(cdp_endpoint, &cookie_pairs, options)?;
    let base = muse_read_chat_state(&mut page)?;
    muse_attach_images(&mut page, images)?;
    muse_send_prompt(&mut page, prompt, options)?;
    let (content, deltas) = muse_poll_chat(&mut page, &base, options)?;
    Ok(outcome(content, deltas))
}

/// Synchronous muse media core over an already-renewed cookie
/// header; one fresh thread per artifact.
#[allow(clippy::too_many_arguments)]
pub fn muse_web_media_dom(
    cdp_endpoint: &str,
    cookie_header: &str,
    kind: &str,
    prompt: &str,
    size: Option<&str>,
    duration: Option<f64>,
    images: &[(String, String)],
    options: &MuseDomOptions,
) -> TransportResult<DomMedia> {
    if prompt.trim().is_empty() {
        return Err(upstream("prompt is required for media generation"));
    }
    let cookie_pairs = normalize_dom_cookie(cookie_header, None);
    if cookie_pairs.is_empty() {
        return Err(err(401, "Missing muse.ai cookies"));
    }
    let media_prompt = muse_build_media_prompt(prompt, kind, size, duration, !images.is_empty());
    let timeout = if kind == "video" {
        options.video_timeout
    } else {
        options.image_timeout
    };
    let mut page = muse_open_thread(cdp_endpoint, &cookie_pairs, options)?;
    let base = muse_read_chat_state(&mut page)?;
    muse_attach_images(&mut page, images)?;
    muse_send_prompt(&mut page, &media_prompt, options)?;
    let att = muse_wait_media(&mut page, &base, kind, timeout, options)?;
    let src = att
        .get("src")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let script = crate::muse_web::fetch_as_base64_script(&json!(src)).map_err(upstream)?;
    let fetched = page.evaluate(&script)?;
    if fetched.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(upstream(format!(
            "failed to download generated {kind}: {}",
            fetched
                .get("err")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
        )));
    }
    Ok(DomMedia {
        b64: fetched
            .get("b64")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        mime: fetched
            .get("mime")
            .and_then(Value::as_str)
            .filter(|mime| !mime.is_empty())
            .unwrap_or(if kind == "video" {
                "video/mp4"
            } else {
                "image/png"
            })
            .to_string(),
        width: att.get("w").and_then(Value::as_u64).filter(|w| *w > 0),
        height: att.get("h").and_then(Value::as_u64).filter(|h| *h > 0),
    })
}

/// Resolve chat image refs: data URI
/// or http(s) fetch with an image mime; failures drop the ref,
/// all-failed is an upstream error.
async fn muse_resolve_images(refs: &[String]) -> TransportResult<Vec<(String, String)>> {
    use base64::Engine as _;
    let mut resolved = Vec::new();
    let mut failed = 0usize;
    for reference in refs.iter().take(8) {
        let one = async {
            if let Some(rest) = reference.strip_prefix("data:") {
                let (mime, b64) = rest.split_once(";base64,")?;
                if mime.starts_with("image/") {
                    return Some((b64.to_string(), mime.to_string()));
                }
                return None;
            }
            if reference.starts_with("http://") || reference.starts_with("https://") {
                // Caller-supplied URL (any API-key holder's image_url):
                // resolve-validate-pin per redirect hop, never a plain
                // fetch — loopback/private/metadata targets and DNS
                // rebinding must not be reachable through chat input.
                let response = openproxy_core::ssrf_guard::send_pinned_public(
                    "GET",
                    reference,
                    &[
                        (
                            "User-Agent",
                            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/150.0.0.0 Safari/537.36",
                        ),
                        ("Accept", "image/*"),
                    ],
                    None,
                    Duration::from_secs(60),
                )
                .await
                .ok()?;
                if !response.status().is_success() {
                    return None;
                }
                let mime = response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .map(|value| value.split(';').next().unwrap_or_default().trim().to_string())
                    .filter(|mime| !mime.is_empty())
                    .unwrap_or_else(|| "image/png".to_string());
                if !mime.starts_with("image/") {
                    return None;
                }
                let bytes = read_body_capped(response, MAX_UPSTREAM_BODY_BYTES).await.ok()?;
                if bytes.len() > 20 * 1024 * 1024 {
                    return None;
                }
                return Some((
                    base64::engine::general_purpose::STANDARD.encode(&bytes),
                    mime,
                ));
            }
            None
        }
        .await;
        match one {
            Some(image) => resolved.push(image),
            None => failed += 1,
        }
    }
    if resolved.is_empty() && failed > 0 {
        return Err(upstream(format!(
            "could not download any input image ({failed} failed — check the URLs)"
        )));
    }
    Ok(resolved)
}

/// Muse chat result: buffered outcome + rotated cookie header
/// the caller must persist (oracle session renewal side effect).
#[derive(Debug, Clone)]
pub struct MuseChatResult {
    pub outcome: ChatOutcome,
    pub cookie_header: String,
}

/// muse-web chat turn:
/// validate, flatten, renew session over HTTP, then DOM-drive a
/// fresh thread on the pooled browser. `session_base_override`
/// is the `/api/session` base seam (fixture/mock); production
/// passes the connection's `providerSpecificData.baseUrl` or
/// `None`.
fn muse_prepare(cookie_header: &str, body: &Value) -> TransportResult<(String, Vec<String>)> {
    if let Some(rejected) = tools_rejected(body, "Muse Web") {
        return Err(rejected);
    }
    let messages = body.get("messages").cloned().unwrap_or_else(|| json!([]));
    let flattened = crate::muse_web_prompt::flatten_messages(&messages).map_err(upstream)?;
    let prompt = flattened
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if prompt.is_empty() {
        return Err(err(400, "No user message found"));
    }
    if normalize_dom_cookie(cookie_header, None).is_empty() {
        return Err(err(401, "Missing muse.ai cookies"));
    }
    let image_refs: Vec<String> = flattened
        .get("images")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    Ok((prompt, image_refs))
}

/// Cheap muse-web request validation (tools / user message /
/// cookie) with oracle statuses, for callers that must validate
/// before acquiring a pooled browser.
pub fn muse_web_precheck(cookie_header: &str, body: &Value) -> TransportResult<()> {
    muse_prepare(cookie_header, body).map(|_| ())
}

pub async fn muse_web_chat(
    cdp_endpoint: &str,
    cookie_header: &str,
    model: Option<&str>,
    body: &Value,
    session_base_override: Option<&str>,
    options: &MuseDomOptions,
) -> TransportResult<MuseChatResult> {
    let _ = model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or(MUSE_DEFAULT_MODEL);
    let (prompt, image_refs) = muse_prepare(cookie_header, body)?;
    let images = muse_resolve_images(&image_refs).await?;
    let session =
        crate::precise_web::muse_renew_session(cookie_header, true, session_base_override).await?;
    let endpoint = cdp_endpoint.to_string();
    let renewed = session.cookie_header.clone();
    let options = options.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        muse_web_chat_dom(&endpoint, &renewed, &prompt, &images, &options)
    })
    .await
    .map_err(|e| err(500, format!("muse-web DOM task failed: {e}")))??;
    Ok(MuseChatResult {
        outcome,
        cookie_header: session.cookie_header,
    })
}

/// Muse media result: artifacts + final rotated cookie header.
#[derive(Debug, Clone)]
pub struct MuseMediaResult {
    pub media: Vec<DomMedia>,
    pub cookie_header: String,
}

/// muse-web image/video generation:
/// renew + fresh thread per artifact.
#[allow(clippy::too_many_arguments)]
pub async fn muse_web_media(
    cdp_endpoint: &str,
    cookie_header: &str,
    kind: &str,
    prompt: &str,
    size: Option<&str>,
    duration: Option<f64>,
    n: u32,
    input_images: &[String],
    session_base_override: Option<&str>,
    options: &MuseDomOptions,
) -> TransportResult<MuseMediaResult> {
    if prompt.trim().is_empty() {
        return Err(upstream("prompt is required for media generation"));
    }
    if normalize_dom_cookie(cookie_header, None).is_empty() {
        return Err(err(401, "Missing muse.ai cookies"));
    }
    let images = muse_resolve_images(input_images).await?;
    let mut cookie = cookie_header.to_string();
    let mut media = Vec::new();
    for _ in 0..n.max(1) {
        let session =
            crate::precise_web::muse_renew_session(&cookie, true, session_base_override).await?;
        cookie = session.cookie_header;
        let endpoint = cdp_endpoint.to_string();
        let renewed = cookie.clone();
        let kind = kind.to_string();
        let prompt = prompt.to_string();
        let size = size.map(str::to_string);
        let images = images.clone();
        let options = options.clone();
        let artifact = tokio::task::spawn_blocking(move || {
            muse_web_media_dom(
                &endpoint,
                &renewed,
                &kind,
                &prompt,
                size.as_deref(),
                duration,
                &images,
                &options,
            )
        })
        .await
        .map_err(|e| err(500, format!("muse-web DOM task failed: {e}")))??;
        media.push(artifact);
    }
    Ok(MuseMediaResult {
        media,
        cookie_header: cookie,
    })
}

// ---------------------------------------------------------------------------
// chatgpt-web images (executors/chatgpt-web/imageGenHttp.js)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ChatGptImageOptions {
    /// Base override seam (loopback mocks); default
    /// `https://chatgpt.com`. A non-override download URL must
    /// be https on a public host (SSRF guard, veoaifree
    /// precedent); the oracle fetches it unguarded.
    pub base_url: Option<String>,
    pub poll_initial: Duration,
    pub poll_interval: Duration,
    pub poll_timeout: Duration,
    pub user_agent: Option<String>,
}

impl Default for ChatGptImageOptions {
    fn default() -> Self {
        Self {
            base_url: None,
            poll_initial: Duration::from_secs(5),
            poll_interval: Duration::from_secs(5),
            poll_timeout: Duration::from_secs(240),
            user_agent: None,
        }
    }
}

/// File-service / file_000… / sediment ids.
pub fn chatgpt_collect_image_ids(
    text: &str,
    file_ids: &mut Vec<String>,
    sediment_ids: &mut Vec<String>,
) {
    fn collect(text: &str, pattern: &str, out: &mut Vec<String>) {
        if let Ok(regex) = regex::Regex::new(pattern) {
            for capture in regex.captures_iter(text) {
                if let Some(id) = capture.get(1).or_else(|| capture.get(0)) {
                    let id = id.as_str().to_string();
                    if !id.is_empty() && !out.contains(&id) {
                        out.push(id);
                    }
                }
            }
        }
    }
    collect(text, r"file-service://([A-Za-z0-9_-]+)", file_ids);
    collect(text, r"\b(file_00000000[a-f0-9]{24})\b", file_ids);
    collect(text, r"sediment://([A-Za-z0-9_-]+)", sediment_ids);
}

struct ChatGptImageCtx {
    base: String,
    access_token: String,
    cookie: String,
    user_agent: String,
    sentinel: Vec<(String, String)>,
    allow_private_download: bool,
}

impl ChatGptImageCtx {
    fn auth_headers(&self) -> Vec<(String, String)> {
        let mut headers = self.sentinel.clone();
        headers.push((
            "Authorization".to_string(),
            format!("Bearer {}", self.access_token),
        ));
        headers.push(("User-Agent".to_string(), self.user_agent.clone()));
        if !self.cookie.is_empty() {
            headers.push(("Cookie".to_string(), self.cookie.clone()));
        }
        headers
    }
}

fn chatgpt_image_client(timeout: Duration) -> TransportResult<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|e| upstream(e.to_string()))
}

async fn chatgpt_image_download(ctx: &ChatGptImageCtx, url: &str) -> Option<DomMedia> {
    use base64::Engine as _;
    // Upstream-returned URL: https-only plus resolve-validate-pin
    // per redirect hop. The previous literal-host check
    // (`is_private_address`) missed DNS rebinding, redirect-to-
    // private, CGNAT/mapped/hex spellings, and `*.localhost`.
    // `allow_private_download` is the loopback-fixture seam
    // (base_url override) and keeps the plain client.
    let response = if ctx.allow_private_download {
        let http = chatgpt_image_client(Duration::from_secs(90)).ok()?;
        http.get(url).send().await.ok()?
    } else {
        let parsed = url::Url::parse(url).ok()?;
        if parsed.scheme() != "https" {
            return None;
        }
        openproxy_core::ssrf_guard::send_pinned_public(
            "GET",
            url,
            &[],
            None,
            Duration::from_secs(90),
        )
        .await
        .ok()?
    };
    if !response.status().is_success() {
        return None;
    }
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_string()
        })
        .filter(|mime| !mime.is_empty())
        .unwrap_or_else(|| "image/png".to_string());
    let bytes = read_body_capped(response, MAX_UPSTREAM_MEDIA_BYTES)
        .await
        .ok()?;
    if bytes.is_empty() || bytes.len() > 100 * 1024 * 1024 {
        return None;
    }
    Some(DomMedia {
        b64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        mime,
        width: None,
        height: None,
    })
}

/// Boxed non-inlined boundary (round 39 binary trim, same pattern
/// as the server crate's `precise_chat_attempt`): as a plain
/// `async fn` awaited through the public image entry points, its
/// `poll` state machine was cloned into 5 codegen units of the
/// server crate (255,436 B total in the retained release rlib).
/// The wrapper leaves one copy reached through the vtable;
/// behavior is unchanged apart from one allocation per image,
/// on a path that already does upstream HTTP polling.
#[inline(never)]
fn chatgpt_image_one<'a>(
    ctx: &'a ChatGptImageCtx,
    prompt: &'a str,
    size: Option<&'a str>,
    options: &'a ChatGptImageOptions,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = TransportResult<DomMedia>> + Send + 'a>> {
    Box::pin(chatgpt_image_one_inner(ctx, prompt, size, options))
}

async fn chatgpt_image_one_inner(
    ctx: &ChatGptImageCtx,
    prompt: &str,
    size: Option<&str>,
    options: &ChatGptImageOptions,
) -> TransportResult<DomMedia> {
    let http = chatgpt_image_client(Duration::from_secs(105))?;
    let headers = ctx.auth_headers();
    let post = |url: String, accept: &'static str, extra: Vec<(String, String)>, body: Value| {
        let http = http.clone();
        let headers = headers.clone();
        async move {
            let mut request = http
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Accept", accept)
                .json(&body);
            for (name, value) in headers.into_iter().chain(extra) {
                request = request.header(name, value);
            }
            request.send().await
        }
    };
    // prepare (picture_v2 partial query)
    let prepare = post(
        format!("{}/backend-api/f/conversation/prepare", ctx.base),
        "application/json",
        Vec::new(),
        json!({
            "action": "next",
            "fork_from_shared_post": false,
            "parent_message_id": crate::entropy::random_uuid(),
            "model": "auto",
            "client_prepare_state": "success",
            "timezone_offset_min": 0,
            "timezone": "UTC",
            "conversation_mode": { "kind": "primary_assistant" },
            "system_hints": ["picture_v2"],
            "partial_query": {
                "id": crate::entropy::random_uuid(),
                "author": { "role": "user" },
                "content": { "content_type": "text", "parts": [prompt] },
            },
            "supports_buffering": true,
            "supported_encodings": ["v1"],
            "client_contextual_info": { "app_name": "chatgpt.com" },
        }),
    )
    .await
    .map_err(|e| upstream(e.to_string()))?;
    let prepare_status = prepare.status().as_u16();
    if prepare_status != 200 {
        return Err(err(
            prepare_status,
            format!("ChatGPT prepare failed (HTTP {prepare_status})"),
        ));
    }
    let prepare_json: Value = read_json_capped(prepare, MAX_UPSTREAM_BODY_BYTES)
        .await
        .unwrap_or(Value::Null);
    let conduit_token = prepare_json
        .get("conduit_token")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let text = match size.filter(|s| !s.is_empty()) {
        Some(size) => format!("{prompt} (aspect ratio {size})"),
        None => prompt.to_string(),
    };
    let conversation = post(
        format!("{}/backend-api/f/conversation", ctx.base),
        "text/event-stream",
        vec![
            ("X-Conduit-Token".to_string(), conduit_token),
            (
                "X-Oai-Turn-Trace-Id".to_string(),
                crate::entropy::random_uuid(),
            ),
        ],
        json!({
            "action": "next",
            "messages": [{
                "id": crate::entropy::random_uuid(),
                "author": { "role": "user" },
                "create_time": crate::entropy::now_ms() as f64 / 1000.0,
                "content": { "content_type": "text", "parts": [text] },
                "metadata": {
                    "developer_mode_connector_ids": [],
                    "selected_github_repos": [],
                    "selected_all_github_repos": false,
                    "system_hints": ["picture_v2"],
                    "serialization_metadata": { "custom_symbol_offsets": [] },
                },
            }],
            "parent_message_id": crate::entropy::random_uuid(),
            "model": "auto",
            "client_prepare_state": "sent",
            "timezone_offset_min": 0,
            "timezone": "UTC",
            "conversation_mode": { "kind": "primary_assistant" },
            "enable_message_followups": true,
            "system_hints": ["picture_v2"],
            "supports_buffering": true,
            "supported_encodings": ["v1"],
            "client_contextual_info": {
                "is_dark_mode": false,
                "time_since_loaded": 1200,
                "page_height": 1072,
                "page_width": 1724,
                "pixel_ratio": 1.2,
                "screen_height": 1440,
                "screen_width": 2560,
                "app_name": "chatgpt.com",
            },
            "paragen_cot_summary_display_override": "allow",
            "force_parallel_switch": "auto",
        }),
    )
    .await
    .map_err(|e| upstream(e.to_string()))?;
    let conversation_status = conversation.status().as_u16();
    if conversation_status != 200 {
        return Err(err(
            conversation_status,
            format!("ChatGPT conversation failed (HTTP {conversation_status})"),
        ));
    }
    // Buffered SSE read with the oracle's 16 MiB truncation cap:
    // stop reading at the cap instead of buffering the full body.
    let sse_bytes = read_body_prefix(conversation, 16 * 1024 * 1024)
        .await
        .map_err(|e| upstream(e.to_string()))?;
    let sse_text = String::from_utf8_lossy(&sse_bytes).into_owned();
    let conversation_id = regex::Regex::new(r#""conversation_id"\s*:\s*"([0-9a-f-]{36})""#)
        .ok()
        .and_then(|regex| regex.captures(&sse_text))
        .and_then(|capture| capture.get(1))
        .map(|m| m.as_str().to_string())
        .unwrap_or_default();
    let mut file_ids: Vec<String> = Vec::new();
    let mut sediment_ids: Vec<String> = Vec::new();
    chatgpt_collect_image_ids(&sse_text, &mut file_ids, &mut sediment_ids);
    if conversation_id.is_empty() && file_ids.is_empty() && sediment_ids.is_empty() {
        return Err(upstream(
            "ChatGPT image conversation produced no conversation id",
        ));
    }

    if file_ids.is_empty() && sediment_ids.is_empty() {
        // Poll the conversation document (oracle pollConversationImages).
        tokio::time::sleep(options.poll_initial).await;
        let started = Instant::now();
        loop {
            if started.elapsed() > options.poll_timeout {
                return Err(err(504, "ChatGPT image generation timed out"));
            }
            let mut request = http
                .get(format!(
                    "{}/backend-api/conversation/{conversation_id}",
                    ctx.base
                ))
                .header("Accept", "application/json");
            for (name, value) in ctx.auth_headers() {
                request = request.header(name, value);
            }
            if let Ok(response) = request.send().await
                && response.status().is_success()
            {
                if response
                    .headers()
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<usize>().ok())
                    .is_some_and(|len| len > 32 * 1024 * 1024)
                {
                    return Err(upstream(
                        "ChatGPT conversation document is unexpectedly large",
                    ));
                }
                let text = match read_text_capped(response, MAX_UPSTREAM_BODY_BYTES).await {
                    Ok(text) => text,
                    Err(e) if e.is_too_large() => {
                        return Err(upstream(
                            "ChatGPT conversation document is unexpectedly large",
                        ));
                    }
                    Err(_) => String::new(),
                };
                chatgpt_collect_image_ids(&text, &mut file_ids, &mut sediment_ids);
                file_ids.retain(|id| id != "file_upload");
                if !file_ids.is_empty() || !sediment_ids.is_empty() {
                    break;
                }
                let lower = text.to_lowercase();
                let content_policy = [
                    "content policy",
                    "violates",
                    "violated",
                    "violation",
                    "can't create",
                    "cannot create",
                    "i can't generate",
                    "i cannot generate",
                    "not able to create",
                    "unable to create",
                    "safety",
                ]
                .iter()
                .any(|needle| lower.contains(needle));
                if content_policy && text.contains("\"is_error\":true")
                    || content_policy && text.contains("\"is_error\": true")
                {
                    return Err(err(
                        400,
                        "ChatGPT refused the image request (content policy)",
                    ));
                }
                if text.contains("ChatGPTAgentToolRateLimitException")
                    || lower.contains("free plan limit for image generation")
                {
                    return Err(err(
                        429,
                        "ChatGPT account has hit its image generation quota — add another account or wait for the reset",
                    ));
                }
            }
            tokio::time::sleep(options.poll_interval).await;
        }
    }

    // Resolve one generated id into bytes (oracle
    // downloadGeneratedImage: files first, then sediment).
    let resolve = |url: String| {
        let http = http.clone();
        let headers = ctx.auth_headers();
        async move {
            let mut request = http.get(&url).header("Accept", "application/json");
            for (name, value) in headers {
                request = request.header(name, value);
            }
            let response = request.send().await.ok()?;
            if !response.status().is_success() {
                return None;
            }
            let body: Value = read_json_capped(response, MAX_UPSTREAM_BODY_BYTES)
                .await
                .ok()?;
            body.get("download_url")
                .or_else(|| body.get("url"))
                .and_then(Value::as_str)
                .filter(|url| !url.is_empty())
                .map(str::to_string)
        }
    };
    for file_id in &file_ids {
        if let Some(url) =
            resolve(format!("{}/backend-api/files/{file_id}/download", ctx.base)).await
            && let Some(media) = chatgpt_image_download(ctx, &url).await
        {
            return Ok(media);
        }
    }
    for sediment_id in &sediment_ids {
        if let Some(url) = resolve(format!(
            "{}/backend-api/conversation/{conversation_id}/attachment/{sediment_id}/download",
            ctx.base
        ))
        .await
            && let Some(media) = chatgpt_image_download(ctx, &url).await
        {
            return Ok(media);
        }
    }
    Err(upstream(
        "ChatGPT image generation produced no downloadable file",
    ))
}

/// chatgpt-web image generation over plain HTTP (oracle
/// `generateChatGptWebImageHttp`; under Turnstile enforcement
/// `chatgpt_sentinel_headers` reports a precise 501 and the
/// dispatcher retries via `chatgpt_web_image_browser`).
pub async fn chatgpt_web_image(
    access_token: &str,
    cookie: &str,
    prompt: &str,
    size: Option<&str>,
    n: u32,
    options: &ChatGptImageOptions,
) -> TransportResult<Vec<DomMedia>> {
    if prompt.trim().is_empty() {
        return Err(err(400, "prompt is required for image generation"));
    }
    if access_token.is_empty() {
        return Err(err(401, "ChatGPT session has no access token"));
    }
    let base = options
        .base_url
        .clone()
        .unwrap_or_else(|| crate::precise_web::CHATGPT_WEB_BASE.to_string())
        .trim_end_matches('/')
        .to_string();
    let user_agent = options
        .user_agent
        .clone()
        .unwrap_or_else(|| crate::precise_web::CHATGPT_WEB_UA.to_string());
    let mut results = Vec::new();
    for _ in 0..n.max(1) {
        // Oracle mints sentinel headers per image.
        let sentinel =
            crate::precise_web::chatgpt_sentinel_headers(&base, access_token, &user_agent).await?;
        let ctx = ChatGptImageCtx {
            base: base.clone(),
            access_token: access_token.to_string(),
            cookie: cookie.to_string(),
            user_agent: user_agent.clone(),
            sentinel,
            allow_private_download: options.base_url.is_some(),
        };
        results.push(chatgpt_image_one(&ctx, prompt, size, options).await?);
    }
    Ok(results)
}

// ---------------------------------------------------------------------------
// chatgpt-web browser fallback (executors/chatgpt-web/{adapter,
// browserSession,firstParty}.js) — the oracle's Turnstile path.
//
// Oracle evidence: `sentinel.js` does NOT solve Turnstile and its
// `TurnstileRequiredError` is never thrown by
// `fetchSentinelHeaders` (turnstile demand is "informational");
// `chatgpt-web.js` `#executeHttp` returns null only on an error
// with `code === "TURNSTILE_REQUIRED"` or /Turnstile/i, and
// `execute` then runs `executeChatGptWebCleanRoom`: a pooled
// logged-in page where ChatGPT's OWN first-party module executes
// Sentinel/Turnstile/PoW in-page (`firstParty.js`
// `storeConversationHeaders`: `finalizeRequirements(false,"none")`
// → `Promise.all([proofManager.getEnforcementToken(requirements,
// {forceSync:true}), turnstileManager.getEnforcementToken(
// requirements)])` → `buildSentinelHeaders(requirements,
// turnstile, proof, null, null, null)`, or the newer
// `resolveIntegrity(prepare)`), and the conversation POST itself
// runs in-page via `requestClient.safePost("/f/conversation",
// {additionalHeaders, skipJsonTransform:true})`. The Turnstile
// token never leaves the page and the HTTP turn is NOT retried
// with an extracted token — this port mirrors that exactly.
//
// Image generation is the one place the oracle does extract
// headers to the host (`imageGen.js` `sentinelHeaders(page)` +
// `pageAccessToken(page)` return values), so
// `chatgpt_web_image_browser` obtains sentinel headers + access
// token in-page and then runs the existing picture_v2 HTTP flow
// with them (documented divergence: oracle fetches prepare/
// conversation in-page; endpoints and headers are identical).
//
// Attachments are ported: data-URL sources resolve
// host-side (oracle attachments.js caps + image sniff), register
// in-page via safePost("/files"), upload host-side PUT to the
// validated oaiusercontent URL, process in-page, then join the
// conversation draft as multimodal parts + metadata.attachments.
// Nothing
// here is verified against live chatgpt.com — the path is proven
// against a loopback fixture page + fixture first-party asset
// whose turnstile manager mints a fixture token, asserting the
// token header reaches the mock conversation endpoint. When no
// browser/cookie session exists the caller keeps the precise
// Turnstile 501 (`precise_web::CHATGPT_TURNSTILE_REQUIRED_MESSAGE`);
// a token is never fabricated.
// ---------------------------------------------------------------------------

pub const CHATGPT_WEB_PAGE_URL: &str = "https://chatgpt.com/?temporary-chat=true";
const CHATGPT_TURN_STATE_KEY: &str = "__openproxyChatGptTurnV1";
const CHATGPT_MAX_ASSET_BYTES: usize = 24 * 1024 * 1024;
const CHATGPT_MAX_DISCOVERY_ASSETS: usize = 512;

#[derive(Debug, Clone)]
pub struct ChatGptBrowserOptions {
    /// Page URL override seam (fixture pages); default
    /// `https://chatgpt.com/?temporary-chat=true` (oracle
    /// `CHATGPT_WEB_PAGE_URL`). A non-chatgpt.com origin is only
    /// accepted through this explicit override.
    pub page_url: Option<String>,
    /// Discovery/turn poll interval (oracle 250 ms discovery).
    pub poll_interval: Duration,
    /// Page-ready wait (oracle `page.goto` 30 s).
    pub ready_timeout: Duration,
    /// First-party module discovery budget (oracle 15 s).
    pub discovery_timeout: Duration,
    /// Whole-turn budget (oracle `DEFAULT_TURN_TIMEOUT_MS` 180 s).
    pub turn_timeout: Duration,
    /// Account MCP connector hints (`plugin:<app_id>`, oracle
    /// `resolveChatGptWebPluginHints` output).
    pub plugin_hints: Vec<String>,
}

impl Default for ChatGptBrowserOptions {
    fn default() -> Self {
        Self {
            page_url: None,
            poll_interval: Duration::from_millis(250),
            ready_timeout: Duration::from_secs(30),
            discovery_timeout: Duration::from_secs(15),
            turn_timeout: Duration::from_secs(180),
            plugin_hints: Vec::new(),
        }
    }
}

/// Oracle `statusForAdapterError` (chatgpt-web.js): credential
/// shapes 401, quota/rate-limit 429 (so account fallback rotates),
/// request/model/tools 400, everything else 502.
fn chatgpt_browser_status(message: &str) -> u16 {
    let lower = message.to_lowercase();
    if lower.contains("storage state")
        || lower.contains("credentials")
        || lower.contains("connection id")
        || lower.contains("browser session is unavailable")
        || lower.contains("has no access token")
    {
        return 401;
    }
    if lower.contains("status 429")
        || lower.contains("http 429")
        || lower.contains("rate limit")
        || lower.contains("rate-limit")
        || lower.contains("quota")
        || lower.contains("limit reached")
        || lower.contains("limit exceeded")
    {
        return 429;
    }
    if [
        "request",
        "messages",
        "prompt",
        "model",
        "tools",
        "text content",
        "reasoning effort",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return 400;
    }
    502
}

fn chatgpt_page_origin(page_url: &str) -> TransportResult<String> {
    url::Url::parse(page_url)
        .map(|url| url.origin().ascii_serialization())
        .map_err(|_| err(400, "ChatGPT Web browser session requires a valid URL"))
}

/// Open the logged-in first-party page on a pooled-browser CDP
/// endpoint (oracle `createDefaultSession` +
/// `PlaywrightChatGptWebBrowserSession.start`): seed the stored
/// cookie credential, navigate, wait for domcontentloaded, and
/// enforce the expected origin. Synchronous (CDP); async callers
/// run it on a blocking thread, like the gemini/muse DOM paths.
fn chatgpt_open_page(
    cdp_endpoint: &str,
    cookie_header: &str,
    options: &ChatGptBrowserOptions,
) -> TransportResult<(CdpPage, String)> {
    let page_url = options
        .page_url
        .clone()
        .unwrap_or_else(|| CHATGPT_WEB_PAGE_URL.to_string());
    let origin = chatgpt_page_origin(&page_url)?;
    let cookie_pairs =
        normalize_dom_cookie(cookie_header, Some("__Secure-next-auth.session-token"));
    if cookie_pairs.is_empty() {
        return Err(err(
            401,
            "ChatGPT Web browser session requires a stored cookie credential (storage state)",
        ));
    }
    let mut page = CdpPage::connect(cdp_endpoint)?;
    let (domain, secure) = cookie_target(&page_url, ".chatgpt.com");
    page.set_cookies(&cookie_pairs, &domain, secure)?;
    page.navigate(&page_url);
    let deadline = Instant::now() + options.ready_timeout;
    loop {
        let state = page
            .evaluate("(() => ({ href: location.href, ready: document.readyState }))()")
            .unwrap_or(Value::Null);
        let href = state.get("href").and_then(Value::as_str).unwrap_or("");
        let ready = state.get("ready").and_then(Value::as_str).unwrap_or("");
        if chatgpt_page_origin(href).is_ok_and(|o| o == origin)
            && matches!(ready, "interactive" | "complete")
        {
            return Ok((page, origin));
        }
        if Instant::now() >= deadline {
            return Err(upstream(
                "ChatGPT Web browser session requires the first-party chatgpt.com origin",
            ));
        }
        std::thread::sleep(options.poll_interval);
    }
}

/// Plain host-side fetch of a first-party
/// asset (no cookies), 20 s, 24 MiB cap. Runs on a current-thread
/// runtime; callers are already on a blocking thread.
fn chatgpt_fetch_asset_source(
    runtime: &tokio::runtime::Runtime,
    asset_url: &str,
) -> Option<String> {
    let asset_url = asset_url.to_string();
    runtime.block_on(async move {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .ok()?;
        let response = http.get(&asset_url).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        if response
            .content_length()
            .is_some_and(|len| len > CHATGPT_MAX_ASSET_BYTES as u64)
        {
            return None;
        }
        let bytes = read_body_capped(response, MAX_UPSTREAM_BODY_BYTES)
            .await
            .ok()?;
        if bytes.len() > CHATGPT_MAX_ASSET_BYTES {
            return None;
        }
        Some(String::from_utf8_lossy(&bytes).into_owned())
    })
}

/// Candidate asset URLs from the loaded page (oracle
/// `collectPageAssetCandidates` + `collectChatGptWebFirstParty
/// AssetCandidates`); the fixture-origin seam keeps the same
/// asset-path rule against the fixture origin.
fn chatgpt_collect_candidates(page: &mut CdpPage, origin: &str) -> Vec<String> {
    let collected = page
        .evaluate(
            "(() => ({ modulePreloadUrls: Array.from(document.querySelectorAll('link[rel=\"modulepreload\"][href]'), (link) => link.href), resourceUrls: performance.getEntriesByType(\"resource\").map((entry) => entry.name) }))()",
        )
        .unwrap_or(Value::Null);
    let strings = |key: &str| -> Vec<String> {
        collected
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let resource_urls = strings("resourceUrls");
    let preload_urls = strings("modulePreloadUrls");
    if origin == "https://chatgpt.com" {
        return crate::chatgpt_web_first_party::collect_asset_candidates(
            &resource_urls,
            &preload_urls,
        );
    }
    let mut out: Vec<String> = Vec::new();
    for candidate in resource_urls.into_iter().chain(preload_urls) {
        let Ok(parsed) = url::Url::parse(&candidate) else {
            continue;
        };
        if parsed.origin().ascii_serialization() == origin
            && crate::chatgpt_web_first_party::is_first_party_asset_path(parsed.path())
            && !out.contains(&candidate)
        {
            out.push(candidate);
        }
    }
    out
}

/// `./name.js` references inside an asset, resolved against it
/// (fixture-origin counterpart of
/// `extract_asset_references`, which pins chatgpt.com).
fn chatgpt_fixture_asset_references(
    source: &str,
    parent_asset_url: &str,
    origin: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    for quote in ['"', '\''] {
        let mut rest = source;
        while let Some(start) = rest.find(&format!("{quote}./")) {
            let tail = &rest[start + 3..];
            let Some(end) = tail.find(quote) else { break };
            let name = &tail[..end];
            if name.ends_with(".js")
                && let Ok(joined) = url::Url::parse(parent_asset_url)
                    .and_then(|base| base.join(&format!("./{name}")))
            {
                let candidate = joined.to_string();
                if joined.origin().ascii_serialization() == origin
                    && crate::chatgpt_web_first_party::is_first_party_asset_path(joined.path())
                    && !out.contains(&candidate)
                {
                    out.push(candidate);
                }
            }
            rest = &tail[end..];
        }
    }
    out
}

/// Oracle `discoverFirstPartyModule` + `inspectFirstPartyAsset`:
/// poll page candidates, fetch each asset host-side, full contract
/// first, else accumulate the partial contract (incl.
/// `resolveIntegrity`) across assets and follow `./name.js`
/// references, bounded by the discovery deadline / 512 assets.
fn chatgpt_discover_bridge(
    page: &mut CdpPage,
    origin: &str,
    options: &ChatGptBrowserOptions,
) -> TransportResult<(String, Value)> {
    use std::collections::{HashSet, VecDeque};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| upstream(e.to_string()))?;
    let deadline = Instant::now() + options.discovery_timeout;
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut partial = serde_json::Map::new();
    let mut symbol_asset_urls: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    loop {
        for candidate in chatgpt_collect_candidates(page, origin) {
            if !visited.contains(&candidate) && !queue.contains(&candidate) {
                queue.push_back(candidate);
            }
        }
        while let Some(asset_url) = queue.pop_front() {
            if visited.len() >= CHATGPT_MAX_DISCOVERY_ASSETS {
                break;
            }
            if !visited.insert(asset_url.clone()) {
                continue;
            }
            let Some(source) = chatgpt_fetch_asset_source(&runtime, &asset_url) else {
                continue;
            };
            if let Ok(contract) = crate::chatgpt_web_first_party::parse_module_contract(&source) {
                return Ok((asset_url, contract));
            }
            let found = crate::chatgpt_web_first_party::parse_partial_module_contract(&source);
            if let Value::Object(members) = found {
                for (key, value) in members {
                    if !partial.contains_key(&key) {
                        symbol_asset_urls.insert(key.clone(), asset_url.clone());
                        partial.insert(key, value);
                    }
                }
            }
            let has = |key: &str| {
                partial
                    .get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            };
            if has("requestClient")
                && ((has("resolveIntegrity") && has("resolveIntegrityModule"))
                    || (has("finalizeRequirements")
                        && has("proofManager")
                        && has("buildSentinelHeaders")))
            {
                let get = |key: &str| {
                    partial
                        .get(key)
                        .cloned()
                        .unwrap_or_else(|| Value::String(String::new()))
                };
                let mut contract = serde_json::Map::new();
                contract.insert("finalizeRequirements".into(), get("finalizeRequirements"));
                contract.insert("proofManager".into(), get("proofManager"));
                contract.insert(
                    "turnstileManager".into(),
                    if has("turnstileManager") {
                        get("turnstileManager")
                    } else {
                        get("proofManager")
                    },
                );
                contract.insert("requestClient".into(), get("requestClient"));
                contract.insert("buildSentinelHeaders".into(), get("buildSentinelHeaders"));
                if has("resolveIntegrity") {
                    contract.insert("resolveIntegrity".into(), get("resolveIntegrity"));
                    contract.insert(
                        "resolveIntegrityModule".into(),
                        get("resolveIntegrityModule"),
                    );
                }
                let primary = symbol_asset_urls
                    .get("finalizeRequirements")
                    .cloned()
                    .unwrap_or(asset_url);
                return Ok((primary, Value::Object(contract)));
            }
            let references = if origin == "https://chatgpt.com" {
                crate::chatgpt_web_first_party::extract_asset_references(&source, &asset_url)
            } else {
                chatgpt_fixture_asset_references(&source, &asset_url, origin)
            };
            for reference in references {
                if !visited.contains(&reference) && !queue.contains(&reference) {
                    queue.push_back(reference);
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(upstream(
                "ChatGPT Web first-party request module was not loaded",
            ));
        }
        std::thread::sleep(options.poll_interval);
    }
}

/// No-op when the bridge is
/// already installed, else discover + inject the bridge module as
/// a blob script, capturing CSP violations for the diagnostic.
fn chatgpt_ensure_bridge(
    page: &mut CdpPage,
    origin: &str,
    options: &ChatGptBrowserOptions,
) -> TransportResult<()> {
    let key = crate::chatgpt_web_first_party::FIRST_PARTY_BRIDGE_KEY;
    let ready = page
        .evaluate(&format!(
            "(() => typeof globalThis[{key:?}] === \"object\" && globalThis[{key:?}] !== null)()"
        ))
        .unwrap_or(Value::Null);
    if ready.as_bool() == Some(true) {
        return Ok(());
    }
    let (asset_url, contract) = chatgpt_discover_bridge(page, origin, options)?;
    let module_source = crate::chatgpt_web_first_party::build_bridge_module_source_for_origin(
        &asset_url, &contract, origin,
    )
    .map_err(upstream)?;
    // Oracle in-page loader, returning {ok,error} instead of
    // throwing so the CSP/pageerror detail survives the CDP
    // boundary. Module
    // scripts can fire `load` before the imported graph settles
    // over CDP, so poll briefly for the bridge key.
    let script = format!(
        r#"(() => new Promise((resolve) => {{
  const root = globalThis;
  const bridgeKey = {key:?};
  if (typeof root[bridgeKey] === "object" && root[bridgeKey] !== null) {{ resolve({{ ok: true }}); return; }}
  let cspDetail = "";
  const pageErrors = [];
  const violationListener = new AbortController();
  document.addEventListener("securitypolicyviolation", (event) => {{
    if (!cspDetail) cspDetail = `${{event.violatedDirective}} blocked ${{event.blockedURI}}`;
  }}, {{ signal: violationListener.signal }});
  const onError = (event) => {{ pageErrors.push(String(event.message || event.error || "page error")); }};
  const onRejection = (event) => {{ pageErrors.push(String(event.reason?.message || event.reason || "unhandled rejection")); }};
  window.addEventListener("error", onError);
  window.addEventListener("unhandledrejection", onRejection);
  const finish = (result) => {{
    violationListener.abort();
    window.removeEventListener("error", onError);
    window.removeEventListener("unhandledrejection", onRejection);
    resolve(result);
  }};
  const blobUrl = URL.createObjectURL(new Blob([{source:?}], {{ type: "text/javascript" }}));
  const script = document.createElement("script");
  script.type = "module";
  script.src = blobUrl;
  script.onload = () => {{
    URL.revokeObjectURL(blobUrl);
    const started = Date.now();
    const poll = () => {{
      if (typeof root[bridgeKey] === "object" && root[bridgeKey] !== null) finish({{ ok: true }});
      else if (Date.now() - started > 5000) finish({{ ok: false, error: pageErrors[0] || "ChatGPT Web first-party bridge did not initialize" }});
      else setTimeout(poll, 50);
    }};
    poll();
  }};
  script.onerror = () => {{
    URL.revokeObjectURL(blobUrl);
    finish({{ ok: false, error: cspDetail ? `csp: ${{cspDetail}}` : (pageErrors[0] || "no in-page reason") }});
  }};
  document.head.appendChild(script);
}}))()"#,
        key = key,
        source = module_source,
    );
    let result = page.evaluate(&script)?;
    if result.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    let in_page = result
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut signals = Vec::new();
    if let Some(detail) = in_page.strip_prefix("csp: ") {
        signals.push(crate::chatgpt_web_first_party::BridgeSignal {
            kind: "csp".to_string(),
            detail: detail.to_string(),
        });
    } else if !in_page.is_empty() && in_page != "no in-page reason" {
        signals.push(crate::chatgpt_web_first_party::BridgeSignal {
            kind: "pageerror".to_string(),
            detail: in_page,
        });
    }
    Err(upstream(
        crate::chatgpt_web_first_party::describe_bridge_load_failure(&signals),
    ))
}

/// In-page turn script: oracle `storeConversationDraft` (no
/// attachments) + `storeConversationHeaders` +
/// `submitConversationRequest` + `readConversationResponse`,
/// started without awaiting so the host polls state (CDP evaluate
/// has a hard read timeout; the oracle Playwright evaluate does
/// not). The Turnstile token is minted and consumed entirely
/// in-page.
fn chatgpt_browser_turn_script(
    prompt: &str,
    mode: &Value,
    plugin_hints: &[String],
    registered: &[Value],
) -> String {
    format!(
        r#"(() => {{
  const stateKey = {state_key:?};
  const bridgeKey = {bridge_key:?};
  const prompt = {prompt:?};
  const mode = {mode};
  const pluginHints = {plugin_hints};
  const registered = {registered};
  const state = {{ done: false, result: "", error: "" }};
  window[stateKey] = state;
  (async () => {{
    try {{ state.result = await run(); }}
    catch (error) {{ state.error = error instanceof Error ? error.message : String(error); }}
    finally {{ state.done = true; }}
  }})();
  return true;
  async function run() {{
    const bridge = globalThis[bridgeKey];
    const legacyReady = [
      bridge?.finalizeRequirements,
      bridge?.proofManager?.getEnforcementToken,
      bridge?.turnstileManager?.getEnforcementToken,
      bridge?.buildSentinelHeaders,
    ].every((member) => typeof member === "function");
    const resolverReady =
      typeof bridge?.resolveIntegrity === "function" &&
      typeof bridge?.requestClient?.safePost === "function";
    if (!legacyReady && !resolverReady) {{
      throw new Error("ChatGPT Web first-party challenge bridge is incomplete");
    }}
    const systemHints = [
      ...(mode.reason ? ["reason"] : []),
      ...pluginHints,
    ];
    const images = registered.filter((item) => item.kind === "image");
    const attachments = registered.map((item) => ({{
      id: item.fileId,
      size: item.size,
      name: item.name,
      mime_type: item.mimeType,
      ...(item.kind === "image"
        ? {{ width: item.width, height: item.height }}
        : {{ non_library_my_files_injest_upload: true }}),
      source: "local",
      is_big_paste: false,
    }}));
    const content = images.length
      ? {{
          content_type: "multimodal_text",
          parts: [
            ...images.map((item) => ({{
              content_type: "image_asset_pointer",
              asset_pointer: `sediment://${{item.fileId}}`,
              size_bytes: item.size,
              width: item.width,
              height: item.height,
            }})),
            prompt,
          ],
        }}
      : {{ content_type: "text", parts: [prompt] }};
    const body = {{
      action: "next",
      messages: [{{
        id: crypto.randomUUID(),
        author: {{ role: "user" }},
        create_time: Date.now() / 1000,
        content,
        metadata: {{
          ...(systemHints.length ? {{ system_hints: systemHints }} : {{}}),
          ...(attachments.length ? {{ attachments }} : {{}}),
          serialization_metadata: {{ custom_symbol_offsets: [] }},
        }},
      }}],
      parent_message_id: "client-created-root",
      model: mode.model,
      timezone_offset_min: new Date().getTimezoneOffset(),
      timezone: Intl.DateTimeFormat().resolvedOptions().timeZone,
      history_and_training_disabled: true,
      conversation_mode: {{ kind: "primary_assistant" }},
      system_hints: systemHints,
      supports_buffering: true,
      supported_encodings: ["v1"],
    }};
    let additionalHeaders;
    if (resolverReady) {{
      const integrity = await bridge.resolveIntegrity(async (proof) =>
        bridge.requestClient.safePost("/sentinel/chat-requirements/prepare", {{
          requestBody: {{ p: proof }},
        }})
      );
      additionalHeaders = integrity?.headers ?? {{}};
    }} else {{
      const requirements = await bridge.finalizeRequirements(false, "none");
      const [proof, turnstile] = await Promise.all([
        bridge.proofManager.getEnforcementToken(requirements, {{ forceSync: true }}),
        bridge.turnstileManager.getEnforcementToken(requirements),
      ]);
      additionalHeaders = bridge.buildSentinelHeaders(
        requirements, turnstile, proof, null, null, null
      );
    }}
    const response = await bridge.requestClient.safePost("/f/conversation", {{
      requestBody: body,
      additionalHeaders,
      skipJsonTransform: true,
    }});
    if (!(response instanceof Response)) {{
      throw new Error("ChatGPT Web conversation returned an invalid response");
    }}
    if (!response.ok) {{
      const status = response.status;
      let detail = "";
      try {{
        const payload = await response.json();
        const nested =
          payload.detail && typeof payload.detail === "object" ? payload.detail
          : payload.error && typeof payload.error === "object" ? payload.error
          : payload;
        const candidate = nested.code ?? nested.message ?? nested.type;
        if (typeof candidate === "string") detail = candidate.slice(0, 160);
      }} catch {{ await response.body?.cancel().catch(() => {{}}); }}
      throw new Error(
        `ChatGPT Web conversation failed with status ${{status}}${{detail ? ` (${{detail}})` : ""}}`
      );
    }}
    const reader = response.body?.getReader();
    if (!reader) throw new Error("ChatGPT Web conversation returned an empty stream");
    const decoder = new TextDecoder();
    const chunks = [];
    let total = 0;
    try {{
      for (;;) {{
        const {{ done, value }} = await reader.read();
        if (done) break;
        if (!value) continue;
        total += value.byteLength;
        if (total > 16 * 1024 * 1024) {{
          await reader.cancel().catch(() => {{}});
          throw new Error("ChatGPT Web conversation response exceeded the size limit");
        }}
        chunks.push(decoder.decode(value, {{ stream: true }}));
      }}
      chunks.push(decoder.decode());
    }} finally {{
      try {{ reader.releaseLock(); }} catch {{}}
    }}
    return chunks.join("");
  }}
}})()"#,
        state_key = CHATGPT_TURN_STATE_KEY,
        bridge_key = crate::chatgpt_web_first_party::FIRST_PARTY_BRIDGE_KEY,
        prompt = prompt,
        mode = serde_json::to_string(mode).unwrap_or_else(|_| "{}".to_string()),
        plugin_hints = serde_json::to_string(plugin_hints).unwrap_or_else(|_| "[]".to_string()),
        registered = serde_json::to_string(registered).unwrap_or_else(|_| "[]".to_string()),
    )
}

/// Oracle `attachments.js` caps (`MAX_CHATGPT_WEB_*`).
const CHATGPT_MAX_ATTACHMENTS: usize = 10;
const CHATGPT_MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const CHATGPT_MAX_FILE_BYTES: usize = 50 * 1024 * 1024;
const CHATGPT_MAX_TOTAL_ATTACHMENT_BYTES: usize = 50 * 1024 * 1024;
/// Oracle `imageSniff.js` limits.
const CHATGPT_MAX_IMAGE_DECODE_EDGE: u32 = 11264;
const CHATGPT_MAX_IMAGE_PIXELS: u64 = 40 * 1000 * 1000;
/// Oracle `firstParty.js` abort-store key (request scope cleanup).
const CHATGPT_ABORT_KEY: &str = "__ninerouterChatGptAbortV1";

/// One resolved attachment (oracle `resolveChatGptWebAttachments`
/// output row: `{kind, name, mimeType, size, data, width?, height?}`).
#[derive(Debug, Clone)]
struct ChatGptResolvedAttachment {
    kind: String,
    name: String,
    mime_type: String,
    data: Vec<u8>,
    width: Option<u32>,
    height: Option<u32>,
}

fn attachment_err(message: impl Into<String>) -> TransportError {
    // Oracle ChatGptWebAttachmentError carries status 400.
    err(400, message)
}

/// Oracle `decodeDataUrl` (attachments.js): strict base64 data URL.
fn chatgpt_decode_data_url(reference: &str) -> TransportResult<(Vec<u8>, String)> {
    use base64::Engine as _;
    let comma = reference
        .find(',')
        .ok_or_else(|| attachment_err("Attachment data URL is malformed"))?;
    let header = &reference[5..comma];
    let is_base64 = header
        .split(';')
        .any(|part| part.eq_ignore_ascii_case("base64"));
    if !is_base64 {
        return Err(attachment_err("Attachment data URL must be base64 encoded"));
    }
    let mime = header
        .split(';')
        .next()
        .filter(|m| !m.is_empty())
        .unwrap_or("application/octet-stream")
        .to_lowercase();
    let raw = &reference[comma + 1..];
    if raw.len() > CHATGPT_MAX_FILE_BYTES * 2 {
        return Err(attachment_err("Attachment is too large"));
    }
    let normalized: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let valid_charset = normalized
        .trim_end_matches('=')
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/')
        && normalized.len() - normalized.trim_end_matches('=').len() <= 2;
    if normalized.is_empty() || !normalized.len().is_multiple_of(4) || !valid_charset {
        return Err(attachment_err("Attachment contains invalid base64 data"));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&normalized)
        .map_err(|_| attachment_err("Attachment contains invalid base64 data"))?;
    // Oracle round-trip check (rejects non-canonical encodings).
    let round_trip = base64::engine::general_purpose::STANDARD.encode(&bytes);
    if bytes.is_empty() || round_trip.trim_end_matches('=') != normalized.trim_end_matches('=') {
        return Err(attachment_err("Attachment contains invalid base64 data"));
    }
    Ok((bytes, mime))
}

/// Image format + dimensions sniff (oracle `imageSniff.js`:
/// PNG / JPEG / GIF / WebP only).
fn chatgpt_sniff_image(bytes: &[u8]) -> Option<(&'static str, u32, u32)> {
    let be32 = |o: usize| -> Option<u32> {
        bytes
            .get(o..o + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    };
    let le16 = |o: usize| -> Option<u32> {
        bytes
            .get(o..o + 2)
            .map(|b| u32::from(u16::from_le_bytes([b[0], b[1]])))
    };
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.get(12..16) == Some(b"IHDR") {
        return Some(("png", be32(16)?, be32(20)?));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(("gif", le16(6)?, le16(8)?));
    }
    if bytes.len() >= 30 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        match &bytes[12..16] {
            b"VP8 " => {
                let w = u32::from(u16::from_le_bytes([bytes[26], bytes[27]])) & 0x3fff;
                let h = u32::from(u16::from_le_bytes([bytes[28], bytes[29]])) & 0x3fff;
                return Some(("webp", w, h));
            }
            b"VP8L" if bytes.len() >= 25 && bytes[20] == 0x2f => {
                let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
                return Some(("webp", (bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1));
            }
            b"VP8X" if bytes.len() >= 30 => {
                let w =
                    u32::from(bytes[24]) | u32::from(bytes[25]) << 8 | u32::from(bytes[26]) << 16;
                let h =
                    u32::from(bytes[27]) | u32::from(bytes[28]) << 8 | u32::from(bytes[29]) << 16;
                return Some(("webp", w + 1, h + 1));
            }
            _ => return None,
        }
    }
    if bytes.starts_with(b"\xff\xd8") {
        // JPEG marker scan for a Start-Of-Frame segment.
        let mut i = 2usize;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xff {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
                i += 2;
                continue;
            }
            let len = usize::from(u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]));
            if len < 2 || i + 2 + len > bytes.len() {
                return None;
            }
            // SOF0..SOF15 except DHT (c4), JPG (c8), DAC (cc).
            if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
                let h = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
                let w = u32::from(u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]));
                return Some(("jpeg", w, h));
            }
            i += 2 + len;
        }
    }
    None
}

/// Oracle `resolveChatGptWebAttachments` (attachments.js): data-URL
/// sources only, per-kind + total caps, image sniff validation.
fn chatgpt_resolve_attachments(
    sources: &[Value],
) -> TransportResult<Vec<ChatGptResolvedAttachment>> {
    if sources.len() > CHATGPT_MAX_ATTACHMENTS {
        return Err(attachment_err(format!(
            "ChatGPT Web accepts at most {CHATGPT_MAX_ATTACHMENTS} attachments per request"
        )));
    }
    let mut resolved = Vec::new();
    let mut total = 0usize;
    for source in sources {
        let kind = source.get("kind").and_then(Value::as_str).unwrap_or("");
        let cap = if kind == "image" {
            CHATGPT_MAX_IMAGE_BYTES
        } else {
            CHATGPT_MAX_FILE_BYTES
        };
        let reference = source.get("ref").and_then(Value::as_str).unwrap_or("");
        if !reference.to_lowercase().starts_with("data:") {
            return Err(attachment_err("ChatGPT Web attachments must be data URLs"));
        }
        let (bytes, loaded_mime) = chatgpt_decode_data_url(reference)?;
        if bytes.is_empty() {
            return Err(attachment_err("Attachment is empty"));
        }
        if bytes.len() > cap {
            return Err(attachment_err("Attachment is too large"));
        }
        total += bytes.len();
        if total > CHATGPT_MAX_TOTAL_ATTACHMENT_BYTES {
            return Err(attachment_err(
                "Combined ChatGPT Web attachments are too large",
            ));
        }
        let name = source
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let declared = source
            .get("mimeType")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| loaded_mime.clone());
        if kind == "image" {
            // Oracle validateImage.
            let Some((format, width, height)) = chatgpt_sniff_image(&bytes) else {
                return Err(attachment_err(
                    "Image attachment is undecodable or unsupported",
                ));
            };
            if width == 0 || height == 0 {
                return Err(attachment_err(
                    "Image attachment is undecodable or unsupported",
                ));
            }
            let detected = if format == "jpeg" {
                "image/jpeg".to_string()
            } else {
                format!("image/{format}")
            };
            if declared.starts_with("image/") && declared != detected {
                let jpeg_alias = declared == "image/jpg" && detected == "image/jpeg";
                if !jpeg_alias {
                    return Err(attachment_err(
                        "Image attachment type does not match its data",
                    ));
                }
            }
            if width.max(height) > CHATGPT_MAX_IMAGE_DECODE_EDGE
                || u64::from(width) * u64::from(height) > CHATGPT_MAX_IMAGE_PIXELS
            {
                return Err(attachment_err("Image attachment dimensions are too large"));
            }
            resolved.push(ChatGptResolvedAttachment {
                kind: "image".to_string(),
                name,
                mime_type: detected,
                data: bytes,
                width: Some(width),
                height: Some(height),
            });
        } else {
            resolved.push(ChatGptResolvedAttachment {
                kind: "file".to_string(),
                name,
                mime_type: declared,
                data: bytes,
                width: None,
                height: None,
            });
        }
    }
    Ok(resolved)
}

/// Https on `*.oaiusercontent.com` only.
/// Fixture seam: when the operator overrode the page to a loopback
/// fixture origin, an upload URL on a loopback origin is accepted
/// so tests can prove the PUT without live hosts. The production
/// chatgpt.com origin keeps the strict oracle rule.
fn chatgpt_require_upload_url(value: &str, page_origin: &str) -> TransportResult<String> {
    let invalid = || err(502, "ChatGPT Web returned an invalid upload destination");
    let url = url::Url::parse(value).map_err(|_| invalid())?;
    let host = url.host_str().unwrap_or_default().to_lowercase();
    if url.scheme() == "https"
        && (host == "oaiusercontent.com" || host.ends_with(".oaiusercontent.com"))
    {
        return Ok(url.to_string());
    }
    let loopback = |u: &url::Url| matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "::1"));
    if url::Url::parse(page_origin).is_ok_and(|o| loopback(&o)) && loopback(&url) {
        return Ok(url.to_string());
    }
    Err(invalid())
}

/// Host-side PUT of the bytes
/// to the registered Azure blob URL. Runs on a current-thread
/// runtime; callers are already on a blocking thread.
fn chatgpt_upload_attachment(
    upload_url: &str,
    attachment: &ChatGptResolvedAttachment,
) -> TransportResult<()> {
    let upload_url = upload_url.to_string();
    let mime = attachment.mime_type.clone();
    let data = attachment.data.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| err(502, format!("ChatGPT Web attachment upload failed: {e}")))?;
    runtime.block_on(async move {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| err(502, format!("ChatGPT Web attachment upload failed: {e}")))?;
        let response = http
            .put(&upload_url)
            .header(reqwest::header::ACCEPT, "application/json, text/plain, */*")
            .header(reqwest::header::CONTENT_TYPE, mime)
            .header("x-ms-blob-type", "BlockBlob")
            .header("x-ms-version", "2020-04-08")
            .body(data)
            .send()
            .await
            .map_err(|e| err(502, format!("ChatGPT Web attachment upload failed: {e}")))?;
        if !response.status().is_success() {
            return Err(err(
                502,
                format!(
                    "ChatGPT Web attachment upload failed with status {}",
                    response.status().as_u16()
                ),
            ));
        }
        Ok(())
    })
}

/// Poll the shared in-page turn state until a phase script finishes
/// (register / process / conversation all report through it).
fn chatgpt_poll_phase(
    page: &mut CdpPage,
    options: &ChatGptBrowserOptions,
    what: &str,
) -> TransportResult<String> {
    let deadline = Instant::now() + options.turn_timeout;
    loop {
        let state = page
            .evaluate(&format!(
                "(() => {{ const s = window[{CHATGPT_TURN_STATE_KEY:?}]; return s ? {{ done: s.done, result: s.result, error: s.error }} : {{ done: true, result: \"\", error: \"ChatGPT Web browser turn state is unavailable\" }}; }})()"
            ))
            .unwrap_or(Value::Null);
        if state.get("done").and_then(Value::as_bool) == Some(true) {
            let error = state.get("error").and_then(Value::as_str).unwrap_or("");
            if !error.is_empty() {
                return Err(err(chatgpt_browser_status(error), error.to_string()));
            }
            return Ok(state
                .get("result")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string());
        }
        if Instant::now() >= deadline {
            return Err(err(504, format!("ChatGPT Web browser {what} timed out")));
        }
        std::thread::sleep(options.poll_interval);
    }
}

/// In-page registration phase: oracle `registerAttachments`
/// (`safePost("/files", ...)` per attachment, abort scope created
/// here exactly as the oracle creates it). Result state carries
/// `[{fileId, uploadUrl}]` JSON.
fn chatgpt_register_script(request_id: &str, attachments: &[ChatGptResolvedAttachment]) -> String {
    let metadata: Vec<Value> = attachments
        .iter()
        .map(|a| {
            json!({
                "kind": a.kind,
                "mimeType": a.mime_type,
                "name": a.name,
                "size": a.data.len(),
            })
        })
        .collect();
    format!(
        r#"(() => {{
  const stateKey = {state_key:?};
  const bridgeKey = {bridge_key:?};
  const abortKey = {abort_key:?};
  const requestId = {request_id:?};
  const metadata = {metadata};
  const state = {{ done: false, result: "", error: "" }};
  window[stateKey] = state;
  (async () => {{
    try {{ state.result = JSON.stringify(await run()); }}
    catch (error) {{ state.error = error instanceof Error ? error.message : String(error); }}
    finally {{ state.done = true; }}
  }})();
  return true;
  async function run() {{
    const root = globalThis;
    const bridge = root[bridgeKey];
    if (typeof bridge?.requestClient?.safePost !== "function") {{
      throw new Error("ChatGPT Web first-party request client is unavailable");
    }}
    const abortStore = (root[abortKey] ??= {{}});
    const controller = new AbortController();
    abortStore[requestId] = controller;
    const registered = [];
    for (const attachment of metadata) {{
      const useCase = attachment.kind === "image" ? "multimodal" : "my_files";
      const response = await bridge.requestClient.safePost("/files", {{
        requestBody: {{
          file_name: attachment.name,
          file_size: attachment.size,
          use_case: useCase,
          timezone_offset_min: new Date().getTimezoneOffset(),
          reset_rate_limits: false,
          supports_direct_azure_multipart: true,
          mime_type: attachment.mimeType,
          entry_surface: "chat_composer",
          selection_method: "file_picker",
          client_resolved_mime_type: attachment.mimeType,
          mime_resolution_source: "filename_extension",
          store_in_library: false,
        }},
        signal: controller.signal,
      }});
      let payload = response;
      if (response instanceof Response) {{
        if (!response.ok) {{
          const status = response.status;
          await response.body?.cancel().catch(() => {{}});
          throw new Error(`ChatGPT Web file registration failed with status ${{status}}`);
        }}
        payload = await response.json();
      }}
      if (
        !payload ||
        typeof payload !== "object" ||
        typeof payload.file_id !== "string" ||
        typeof payload.upload_url !== "string"
      ) {{
        throw new Error("ChatGPT Web file registration returned an invalid response");
      }}
      registered.push({{ fileId: payload.file_id, uploadUrl: payload.upload_url }});
    }}
    return registered;
  }}
}})()"#,
        state_key = CHATGPT_TURN_STATE_KEY,
        bridge_key = crate::chatgpt_web_first_party::FIRST_PARTY_BRIDGE_KEY,
        abort_key = CHATGPT_ABORT_KEY,
        request_id = request_id,
        metadata = serde_json::to_string(&metadata).unwrap_or_else(|_| "[]".to_string()),
    )
}

/// In-page processing phase: oracle `processRegisteredAttachments`
/// (`safePost("/files/process_upload_stream", ...)` per file).
fn chatgpt_process_script(request_id: &str, registered: &[Value]) -> String {
    format!(
        r#"(() => {{
  const stateKey = {state_key:?};
  const bridgeKey = {bridge_key:?};
  const abortKey = {abort_key:?};
  const requestId = {request_id:?};
  const registered = {registered};
  const state = {{ done: false, result: "", error: "" }};
  window[stateKey] = state;
  (async () => {{
    try {{ await run(); }}
    catch (error) {{ state.error = error instanceof Error ? error.message : String(error); }}
    finally {{ state.done = true; }}
  }})();
  return true;
  async function run() {{
    const root = globalThis;
    const bridge = root[bridgeKey];
    if (typeof bridge?.requestClient?.safePost !== "function") {{
      throw new Error("ChatGPT Web first-party request client is unavailable");
    }}
    const controller = root[abortKey]?.[requestId];
    if (!controller) throw new Error("ChatGPT Web request cancellation scope is unavailable");
    for (const item of registered) {{
      const useCase = item.kind === "image" ? "multimodal" : "my_files";
      const processResponse = await bridge.requestClient.safePost(
        "/files/process_upload_stream",
        {{
          requestBody: {{
            file_id: item.fileId,
            use_case: useCase,
            index_for_retrieval: item.kind !== "image",
            file_name: item.name,
            entry_surface: "chat_composer",
            metadata: {{
              store_in_library: false,
              is_temporary_chat: true,
              library_eligibility_reason: "eligible",
              is_project_thread: false,
            }},
          }},
          signal: controller.signal,
          skipJsonTransform: true,
        }}
      );
      if (processResponse instanceof Response) {{
        const status = processResponse.status;
        const ok = processResponse.ok;
        await processResponse.text();
        if (!ok) {{
          throw new Error(`ChatGPT Web file processing failed with status ${{status}}`);
        }}
      }}
    }}
  }}
}})()"#,
        state_key = CHATGPT_TURN_STATE_KEY,
        bridge_key = crate::chatgpt_web_first_party::FIRST_PARTY_BRIDGE_KEY,
        abort_key = CHATGPT_ABORT_KEY,
        request_id = request_id,
        registered = serde_json::to_string(registered).unwrap_or_else(|_| "[]".to_string()),
    )
}

/// One chatgpt-web browser turn (oracle `runChatGptWebBrowserTurn`
/// over `executeChatGptWebFirstPartyTurn`):
/// the page's own module solves Sentinel/Turnstile/PoW and posts
/// `/f/conversation` in-page; the direct-conversation SSE is
/// parsed by the ported `parseChatGptWebDirectConversation`.
/// Synchronous (CDP + asset fetch); run on a blocking thread.
pub fn chatgpt_web_chat_browser(
    cdp_endpoint: &str,
    cookie_header: &str,
    prompt: &str,
    selection: &Value,
    options: &ChatGptBrowserOptions,
) -> TransportResult<ChatOutcome> {
    chatgpt_web_chat_browser_attachments(
        cdp_endpoint,
        cookie_header,
        prompt,
        selection,
        &[],
        options,
    )
}

fn chatgpt_web_chat_browser_attachments(
    cdp_endpoint: &str,
    cookie_header: &str,
    prompt: &str,
    selection: &Value,
    attachments: &[ChatGptResolvedAttachment],
    options: &ChatGptBrowserOptions,
) -> TransportResult<ChatOutcome> {
    if prompt.trim().is_empty() {
        return Err(err(
            400,
            "ChatGPT Web browser turn requires a non-empty prompt",
        ));
    }
    let mode = crate::chatgpt_web_first_party::direct_model(selection)
        .map_err(|message| err(chatgpt_browser_status(&message), message))?;
    let (mut page, origin) = chatgpt_open_page(cdp_endpoint, cookie_header, options)?;
    chatgpt_ensure_bridge(&mut page, &origin, options)?;
    // Oracle executeChatGptWebFirstPartyTurn: register in-page ->
    // upload host-side -> process in-page -> draft/headers/submit,
    // with request-scope cleanup in a finally.
    let request_id = crate::entropy::random_uuid();
    let turn = (|| -> TransportResult<String> {
        let mut registered: Vec<Value> = Vec::new();
        if !attachments.is_empty() {
            page.evaluate(&chatgpt_register_script(&request_id, attachments))?;
            let registrations_json = chatgpt_poll_phase(&mut page, options, "file registration")?;
            let registrations: Vec<Value> =
                serde_json::from_str(&registrations_json).map_err(|_| {
                    err(
                        502,
                        "ChatGPT Web file registration returned an invalid response",
                    )
                })?;
            if registrations.len() != attachments.len() {
                return Err(err(
                    502,
                    "ChatGPT Web file registration returned an invalid response",
                ));
            }
            for (registration, attachment) in registrations.iter().zip(attachments) {
                let file_id = registration
                    .get("fileId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let upload_url = chatgpt_require_upload_url(
                    registration
                        .get("uploadUrl")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                    &origin,
                )?;
                chatgpt_upload_attachment(&upload_url, attachment)?;
                // Oracle browserConversationAttachments shape.
                registered.push(json!({
                    "fileId": file_id,
                    "kind": attachment.kind,
                    "mimeType": attachment.mime_type,
                    "name": attachment.name,
                    "size": attachment.data.len(),
                    "width": attachment.width,
                    "height": attachment.height,
                }));
            }
            page.evaluate(&chatgpt_process_script(&request_id, &registered))?;
            chatgpt_poll_phase(&mut page, options, "file processing")?;
        }
        page.evaluate(&chatgpt_browser_turn_script(
            prompt,
            &mode,
            &options.plugin_hints,
            &registered,
        ))?;
        chatgpt_poll_phase(&mut page, options, "turn")
    })();
    if !attachments.is_empty() {
        // Oracle cleanupRequest (best effort).
        let _ = page.evaluate(&format!(
            "(() => {{ const root = globalThis; delete root[{CHATGPT_ABORT_KEY:?}]?.[{request_id:?}]; return true; }})()"
        ));
    }
    let sse_text = turn?;
    let parsed = crate::chatgpt_web_browser_session::parse_chat_gpt_web_direct_conversation(
        Value::String(sse_text),
    )
    .map_err(|message| err(chatgpt_browser_status(&message), message))?;
    let text = parsed
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let conversation_id = parsed
        .get("conversationId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    Ok(ChatOutcome {
        content: text.clone(),
        deltas: vec![text],
        finish_reason: "stop".to_string(),
        session_id: conversation_id,
        ..Default::default()
    })
}

/// Browser turn from an OpenAI-shaped request (oracle
/// `executeChatGptWebCleanRoom`): `prepareChatGptWebBrowserRequest`
/// resolves prompt + model selection (unsupported models are the
/// oracle's 400) and attachment sources, then the browser turn
/// runs it (register/upload/process for attachment turns).
pub fn chatgpt_web_chat_browser_request(
    cdp_endpoint: &str,
    cookie_header: &str,
    model: &str,
    body: &Value,
    options: &ChatGptBrowserOptions,
) -> TransportResult<ChatOutcome> {
    let prepared = crate::chatgpt_web_adapter::prepare_chat_gpt_web_browser_request(
        Value::String(model.to_string()),
        body.clone(),
    )
    .map_err(|message| err(chatgpt_browser_status(&message), message))?;
    let sources = prepared
        .get("attachments")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // Oracle resolveChatGptWebAttachments runs before any page work;
    // its 400s surface without touching the browser.
    let attachments = chatgpt_resolve_attachments(&sources)?;
    let prompt = prepared
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let selection = prepared.get("selection").cloned().unwrap_or(Value::Null);
    chatgpt_web_chat_browser_attachments(
        cdp_endpoint,
        cookie_header,
        &prompt,
        &selection,
        &attachments,
        options,
    )
}

/// Oracle `imageGen.js` `sentinelHeaders(page)` +
/// `pageAccessToken(page)`: the page's own challenge solver mints
/// the sentinel headers (Turnstile token included) and the
/// session access token, both returned to the host — the only
/// oracle flow where they leave the page. Synchronous; run on a
/// blocking thread.
pub fn chatgpt_browser_sentinel_headers(
    cdp_endpoint: &str,
    cookie_header: &str,
    options: &ChatGptBrowserOptions,
) -> TransportResult<(Vec<(String, String)>, String)> {
    let (mut page, origin) = chatgpt_open_page(cdp_endpoint, cookie_header, options)?;
    chatgpt_ensure_bridge(&mut page, &origin, options)?;
    let key = crate::chatgpt_web_first_party::FIRST_PARTY_BRIDGE_KEY;
    let result = page.evaluate(&format!(
        r#"(async () => {{
  const bridge = globalThis[{key:?}];
  const legacyReady = [
    bridge?.finalizeRequirements,
    bridge?.proofManager?.getEnforcementToken,
    bridge?.turnstileManager?.getEnforcementToken,
    bridge?.buildSentinelHeaders,
  ].every((member) => typeof member === "function");
  const resolverReady =
    typeof bridge?.resolveIntegrity === "function" &&
    typeof bridge?.requestClient?.safePost === "function";
  if (!legacyReady && !resolverReady) {{
    throw new Error("ChatGPT Web first-party challenge bridge is incomplete");
  }}
  let headers;
  if (resolverReady) {{
    const integrity = await bridge.resolveIntegrity(async (proof) =>
      bridge.requestClient.safePost("/sentinel/chat-requirements/prepare", {{
        requestBody: {{ p: proof }},
      }})
    );
    headers = {{ ...(integrity?.headers ?? {{}}) }};
  }} else {{
    const requirements = await bridge.finalizeRequirements(false, "none");
    const [proof, turnstile] = await Promise.all([
      bridge.proofManager.getEnforcementToken(requirements, {{ forceSync: true }}),
      bridge.turnstileManager.getEnforcementToken(requirements),
    ]);
    headers = bridge.buildSentinelHeaders(requirements, turnstile, proof, null, null, null);
  }}
  const response = await fetch("/api/auth/session", {{ credentials: "include" }});
  if (!response.ok) throw new Error("ChatGPT Web browser session is unavailable");
  const session = await response.json();
  if (typeof session?.accessToken !== "string" || !session.accessToken) {{
    throw new Error("ChatGPT Web browser session has no access token");
  }}
  return {{ headers, accessToken: session.accessToken }};
}})()"#
    ))?;
    let headers: Vec<(String, String)> = result
        .get("headers")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(name, value)| {
                    value
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .map(|v| (name.clone(), v.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    if headers.is_empty() {
        return Err(upstream(
            "ChatGPT Web first-party challenge bridge returned no sentinel headers",
        ));
    }
    let access_token = result
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| err(401, "ChatGPT Web browser session has no access token"))?
        .to_string();
    Ok((headers, access_token))
}

/// chatgpt-web image generation via the browser fallback (oracle
/// `generateChatGptWebImage` header acquisition + the existing
/// picture_v2 HTTP flow): per image, mint sentinel headers +
/// access token in-page, then prepare/conversation/poll/download
/// over HTTP with exactly those headers.
pub async fn chatgpt_web_image_browser(
    cdp_endpoint: &str,
    cookie_header: &str,
    prompt: &str,
    size: Option<&str>,
    n: u32,
    browser_options: &ChatGptBrowserOptions,
    image_options: &ChatGptImageOptions,
) -> TransportResult<Vec<DomMedia>> {
    if prompt.trim().is_empty() {
        return Err(err(400, "prompt is required for image generation"));
    }
    let base = image_options
        .base_url
        .clone()
        .unwrap_or_else(|| crate::precise_web::CHATGPT_WEB_BASE.to_string())
        .trim_end_matches('/')
        .to_string();
    let user_agent = image_options
        .user_agent
        .clone()
        .unwrap_or_else(|| crate::precise_web::CHATGPT_WEB_UA.to_string());
    let mut results = Vec::new();
    for _ in 0..n.max(1) {
        let endpoint = cdp_endpoint.to_string();
        let cookie_owned = cookie_header.to_string();
        let options_owned = browser_options.clone();
        let (sentinel, access_token) = tokio::task::spawn_blocking(move || {
            chatgpt_browser_sentinel_headers(&endpoint, &cookie_owned, &options_owned)
        })
        .await
        .map_err(|e| err(500, e.to_string()))??;
        let ctx = ChatGptImageCtx {
            base: base.clone(),
            access_token,
            cookie: cookie_header.to_string(),
            user_agent: user_agent.clone(),
            sentinel,
            allow_private_download: image_options.base_url.is_some(),
        };
        results.push(chatgpt_image_one(&ctx, prompt, size, image_options).await?);
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser_pool::{BrowserPoolConfig, CdpBrowserPool, discover_browser_binary};
    use crate::precise_media::mock::{Mock, Route};
    use std::path::{Path, PathBuf};

    #[tokio::test]
    async fn user_and_upstream_image_urls_cannot_reach_private_targets() {
        // Regression: muse-web chat image_url refs were fetched with
        // a plain client (any API-key holder could aim the server at
        // loopback/metadata), and the ChatGPT artifact download only
        // checked the literal host (rebinding/redirects open).
        for url in [
            "http://127.0.0.1:9/x.png",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::ffff:127.0.0.1]/x.png",
            "http://localhost:4623/x.png",
        ] {
            assert!(
                muse_resolve_images(&[url.to_string()]).await.is_err(),
                "muse image fetch must refuse {url}"
            );
        }
        let ctx = ChatGptImageCtx {
            base: "https://chatgpt.com".to_string(),
            access_token: String::new(),
            cookie: String::new(),
            user_agent: String::new(),
            sentinel: Vec::new(),
            allow_private_download: false,
        };
        for url in [
            "https://127.0.0.1/x.png",
            "https://[::ffff:7f00:1]/x.png",
            "https://foo.localhost/x.png",
            "http://93.184.216.34/x.png", // https-only
        ] {
            assert!(
                chatgpt_image_download(&ctx, url).await.is_none(),
                "chatgpt image download must refuse {url}"
            );
        }
    }

    #[test]
    fn cookie_normalize_variants() {
        assert_eq!(
            normalize_dom_cookie("Cookie: a=1; Path=/; b=2; Secure", None),
            vec![
                ("a".to_string(), "1".to_string()),
                ("b".to_string(), "2".to_string())
            ]
        );
        assert_eq!(
            normalize_dom_cookie("baretoken", Some("__Secure-1PSID")),
            vec![("__Secure-1PSID".to_string(), "baretoken".to_string())]
        );
        assert_eq!(
            normalize_dom_cookie(
                r#"[{"name":"hatch_sess","value":"x"},{"name":"","value":"y"}]"#,
                None
            ),
            vec![("hatch_sess".to_string(), "x".to_string())]
        );
        assert!(normalize_dom_cookie("[not json", None).is_empty());
        assert!(normalize_dom_cookie("", Some("__Secure-1PSID")).is_empty());
    }

    #[test]
    fn muse_prompt_and_media_url() {
        assert_eq!(
            muse_build_media_prompt("a cat", "image", Some("16:9"), None, false),
            "Generate an image (aspect ratio 16:9): a cat"
        );
        assert_eq!(
            muse_build_media_prompt("waves", "video", None, Some(5.0), true),
            "Animate the attached image into a video (5 seconds long): waves"
        );
        let links = vec![
            "https://example.com/page".to_string(),
            "https://cdn.muse.ai/x".to_string(),
            "https://example.com/clip.mp4?sig=1".to_string(),
        ];
        assert_eq!(
            muse_pick_media_url(&links, "video").as_deref(),
            Some("https://example.com/clip.mp4?sig=1")
        );
        assert_eq!(muse_pick_media_url(&links[..1], "image"), None);
    }

    #[test]
    fn chatgpt_collect_ids() {
        let mut files = Vec::new();
        let mut sediments = Vec::new();
        chatgpt_collect_image_ids(
            "file-service://abc-1 sediment://sed9 file_00000000abcdef0123456789abcdef01 file-service://abc-1",
            &mut files,
            &mut sediments,
        );
        assert_eq!(
            files,
            vec!["abc-1", "file_00000000abcdef0123456789abcdef01"]
        );
        assert_eq!(sediments, vec!["sed9"]);
    }

    #[test]
    fn validation_before_browser() {
        // No browser is touched for these: endpoint is a dead
        // loopback port and validation must answer first.
        let dead = "http://127.0.0.1:1";
        let options = GeminiDomOptions::default();
        let body = json!({"messages": [{"role": "user", "content": "hi"}],
                          "tools": [{"type": "function"}]});
        let err = gemini_web_chat(dead, "a=1", None, &body, &options).unwrap_err();
        assert_eq!(err.status, 400);
        assert!(
            err.message
                .contains("does not support OpenAI function tools")
        );
        let body = json!({"messages": [{"role": "user", "content": "hi"}]});
        let err = gemini_web_chat(dead, "", None, &body, &options).unwrap_err();
        assert_eq!(
            (err.status, err.message.as_str()),
            (401, "Missing Gemini cookies")
        );
        let err = gemini_web_chat(dead, "a=1", Some("test-model"), &body, &options).unwrap_err();
        assert_eq!(err.status, 400);
        assert!(
            err.message.contains("unsupported_control_for_provider"),
            "{}",
            err.message
        );
        let err = gemini_web_image(dead, "", "a cat", None, 1, &options).unwrap_err();
        assert_eq!(err.status, 401);
    }

    #[tokio::test]
    async fn muse_and_chatgpt_validation_before_network() {
        let body = json!({"messages": [{"role": "user", "content": "hi"}],
                          "functions": [{"name": "f"}]});
        let err = muse_web_chat(
            "http://127.0.0.1:1",
            "hatch_sess=x",
            None,
            &body,
            None,
            &MuseDomOptions::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, 400);
        assert!(err.message.contains("legacy function tools"));
        let body = json!({"messages": [{"role": "user", "content": "hi"}]});
        let err = muse_web_chat(
            "http://127.0.0.1:1",
            "",
            None,
            &body,
            None,
            &MuseDomOptions::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, 401);
        let err = chatgpt_web_image("", "c=1", "a cat", None, 1, &ChatGptImageOptions::default())
            .await
            .unwrap_err();
        assert_eq!(err.status, 401);
    }

    // -- fixture pages (oracle DOM shapes) -------------------------------

    fn scan_cache(root: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if depth == 0 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                scan_cache(&path, depth - 1, out);
            } else if matches!(
                path.file_name().and_then(|n| n.to_str()),
                Some("chrome" | "chromium" | "chrome-headless-shell" | "headless_shell")
            ) {
                out.push(path);
            }
        }
    }

    /// Pooled-browser fixture endpoint, or `None` (skip) when no
    /// browser binary exists on this host.
    fn fixture_pool() -> Option<std::sync::Arc<CdpBrowserPool>> {
        let mut browser_bin = discover_browser_binary(None);
        if browser_bin.is_none() {
            // Workspace browser cache (browser_pool test precedent).
            let cache = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../..")
                .join("openproxy-work/browser-cache/browsers");
            let mut found = Vec::new();
            scan_cache(&cache, 5, &mut found);
            found.sort_by_key(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.contains("headless"))
            });
            browser_bin = found.into_iter().next();
        }
        let browser_bin = browser_bin?;
        Some(CdpBrowserPool::new_cdp(BrowserPoolConfig {
            max_sessions: 2,
            launch_timeout: Duration::from_secs(30),
            browser_bin: Some(browser_bin),
            ..BrowserPoolConfig::default()
        }))
    }

    const GEMINI_FIXTURE: &str = r#"<!doctype html><html><body>
<button data-test-id="bard-mode-menu-button"><span class="mode-title">Pro</span></button>
<div class="ql-editor" contenteditable="true"></div>
<div id="chat"></div>
<script>
document.querySelector('[data-test-id="bard-mode-menu-button"]').addEventListener('click', () => {
  document.querySelector('.mode-title').textContent = 'Flash';
});
const editor = document.querySelector('.ql-editor');
editor.addEventListener('keydown', (e) => {
  if (e.key !== 'Enter') return;
  e.preventDefault();
  const prompt = editor.innerText;
  editor.innerText = '';
  const bubble = document.createElement('model-response');
  document.getElementById('chat').appendChild(bubble);
  if (prompt.startsWith('Generate an image')) {
    const overlay = document.createElement('div');
    overlay.setAttribute('data-test-id', 'thinking-overlay-content');
    overlay.textContent = 'Creating your image';
    document.body.appendChild(overlay);
    setTimeout(() => {
      const canvas = document.createElement('canvas');
      canvas.width = 200; canvas.height = 100;
      const ctx = canvas.getContext('2d');
      ctx.fillStyle = '#3366cc'; ctx.fillRect(0, 0, 200, 100);
      const img = document.createElement('img');
      img.src = canvas.toDataURL('image/png');
      bubble.appendChild(img);
      overlay.remove();
    }, 300);
    return;
  }
  const overlay = document.createElement('div');
  overlay.setAttribute('data-test-id', 'thinking-overlay-content');
  overlay.textContent = 'Thinking';
  document.body.appendChild(overlay);
  bubble.innerText = 'Searching the web';
  setTimeout(() => { bubble.innerText = 'Hello'; overlay.remove(); }, 250);
  setTimeout(() => {
    bubble.innerText = 'Hello from Gemini fixture cookie:' +
      (document.cookie.includes('fixture_psid=abc') ? 'yes' : 'no');
  }, 500);
});
</script></body></html>"#;

    fn fast_gemini(page_url: String) -> GeminiDomOptions {
        GeminiDomOptions {
            page_url: Some(page_url),
            poll_interval: Duration::from_millis(50),
            composer_timeout: Duration::from_secs(10),
            reply_timeout: Duration::from_secs(15),
            first_token_timeout: Duration::from_secs(10),
            image_timeout: Duration::from_secs(15),
            send_pause: Duration::from_millis(10),
        }
    }

    #[test]
    fn gemini_fixture_chat_mode_and_image() {
        let Some(pool) = fixture_pool() else {
            eprintln!("skipping gemini fixture test: no browser binary");
            return;
        };
        let mock = Mock::start(vec![
            Route::new("/app", GEMINI_FIXTURE.as_bytes().to_vec()).content_type("text/html"),
        ]);
        let mut lease = pool.acquire("gemini-web:fixture").unwrap();
        let endpoint = lease.session().cdp_http_url.clone();
        let options = fast_gemini(format!("{}/app", mock.base));
        // Explicit non-default model: toggle click flips the
        // indicator to Flash, read-back confirms.
        let body = json!({"messages": [
            {"role": "system", "content": "Be brief."},
            {"role": "user", "content": "Say hello"}
        ]});
        let outcome = gemini_web_chat(
            &endpoint,
            "fixture_psid=abc; other=1",
            Some("gemini-3.7-flash"),
            &body,
            &options,
        )
        .unwrap();
        assert_eq!(
            outcome.content, "Hello from Gemini fixture cookie:yes",
            "deltas: {:?}",
            outcome.deltas
        );
        assert_eq!(outcome.deltas.concat(), outcome.content);
        assert!(
            !outcome.content.contains("Searching"),
            "interim status must not leak: {:?}",
            outcome.deltas
        );
        // Image generation through the same fixture page.
        let media = gemini_web_image(
            &endpoint,
            "fixture_psid=abc",
            "a blue square",
            Some("16:9"),
            1,
            &options,
        )
        .unwrap();
        assert_eq!(media.len(), 1);
        assert_eq!(media[0].mime, "image/png");
        assert_eq!((media[0].width, media[0].height), (Some(200), Some(100)));
        assert!(media[0].b64.len() > 100);
        drop(lease);
        pool.shutdown();
    }

    #[test]
    fn gemini_fixture_quota_blocker() {
        let Some(pool) = fixture_pool() else {
            eprintln!("skipping gemini quota fixture test: no browser binary");
            return;
        };
        let page = r#"<!doctype html><html><body><h1>Chat with Gemini</h1>
<script>fetch('/BardChatUi/data/batchexecute', {method: 'POST'}).catch(() => {});</script>
</body></html>"#;
        let mock = Mock::start(vec![
            Route::new(
                "/BardChatUi/data/batchexecute",
                b"[[\"used all of your requests for this feature\"]]".to_vec(),
            )
            .content_type("text/plain"),
            Route::new("/app", page.as_bytes().to_vec()).content_type("text/html"),
        ]);
        let mut lease = pool.acquire("gemini-web:quota").unwrap();
        let endpoint = lease.session().cdp_http_url.clone();
        let options = fast_gemini(format!("{}/app", mock.base));
        let body = json!({"messages": [{"role": "user", "content": "hi"}]});
        let err =
            gemini_web_chat(&endpoint, "fixture_psid=abc", None, &body, &options).unwrap_err();
        assert!(err.message.contains("out of quota"), "{}", err.message);
        drop(lease);
        pool.shutdown();
    }

    const MUSE_FIXTURE: &str = r#"<!doctype html><html><body>
<div id="chat"></div>
<textarea></textarea>
<button aria-label="Send message">Send</button>
<script>
const ta = document.querySelector('textarea');
const chat = document.getElementById('chat');
function bubble(text) {
  const b = document.createElement('div');
  b.className = 'hatch-agent-bubble-bg';
  b.innerText = text;
  chat.appendChild(b);
  return b;
}
document.querySelector('button[aria-label="Send message"]').addEventListener('click', () => {
  const prompt = ta.value;
  ta.value = '';
  if (prompt.includes('Please attach the final')) {
    const b = bubble('Here it is: ');
    const a = document.createElement('a');
    a.href = '/media/pic.png';
    a.textContent = 'pic.png';
    b.appendChild(a);
    return;
  }
  if (prompt.startsWith('Generate an image') && prompt.includes('TEXTONLY')) {
    bubble('Your image is ready in the workspace.');
    return;
  }
  if (prompt.startsWith('Generate an image')) {
    const att = document.createElement('div');
    att.setAttribute('data-testid', 'hatch-chat-attachment-presentation-image-1');
    const canvas = document.createElement('canvas');
    canvas.width = 120; canvas.height = 80;
    canvas.getContext('2d').fillRect(0, 0, 120, 80);
    const img = document.createElement('img');
    img.src = canvas.toDataURL('image/png');
    att.appendChild(img);
    chat.appendChild(att);
    bubble('Done');
    return;
  }
  if (prompt.startsWith('Generate a video')) {
    const att = document.createElement('div');
    att.setAttribute('data-testid', 'hatch-chat-attachment-presentation-video-1');
    const video = document.createElement('video');
    const blob = new Blob(['fake-mp4-bytes'], {type: 'video/mp4'});
    video.src = URL.createObjectURL(blob);
    att.appendChild(video);
    chat.appendChild(att);
    bubble('Done');
    return;
  }
  // Chat: approval card first; Deny unblocks the reply.
  const card = document.createElement('div');
  card.setAttribute('data-testid', 'hatch-inline-approval-card');
  const deny = document.createElement('button');
  deny.textContent = 'Deny';
  deny.addEventListener('click', () => {
    card.remove();
    const stop = document.createElement('button');
    stop.setAttribute('aria-label', 'Stop generating');
    document.body.appendChild(stop);
    const b = bubble('Hello');
    setTimeout(() => {
      b.innerText = 'Hello from Muse fixture cookie:' +
        (document.cookie.includes('hatch_sess=fixture') ? 'yes' : 'no');
      stop.remove();
    }, 300);
  });
  card.appendChild(deny);
  chat.appendChild(card);
});
</script></body></html>"#;

    fn fast_muse(page_url: String) -> MuseDomOptions {
        MuseDomOptions {
            page_url: Some(page_url),
            poll_interval: Duration::from_millis(50),
            page_ready_timeout: Duration::from_secs(10),
            chat_timeout: Duration::from_secs(15),
            first_token_timeout: Duration::from_secs(10),
            image_timeout: Duration::from_secs(15),
            video_timeout: Duration::from_secs(15),
            media_grace: Some(Duration::from_millis(300)),
        }
    }

    fn muse_mock() -> Mock {
        // 1x1 transparent PNG.
        let png: Vec<u8> = vec![
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        Mock::start(vec![
            Route::new("/api/session", br#"{"status":"assigned"}"#.to_vec())
                .header("set-cookie", "hatch_gw=rotated; Path=/".to_string()),
            Route::new("/media/pic.png", png).content_type("image/png"),
            Route::new("/thread/new", MUSE_FIXTURE.as_bytes().to_vec()).content_type("text/html"),
        ])
    }

    #[tokio::test]
    async fn muse_fixture_chat_approval_and_renewal() {
        let Some(pool) = fixture_pool() else {
            eprintln!("skipping muse fixture test: no browser binary");
            return;
        };
        let mock = muse_mock();
        let mut lease = pool.acquire("muse-web:fixture").unwrap();
        let endpoint = lease.session().cdp_http_url.clone();
        let options = fast_muse(format!("{}/thread/new", mock.base));
        let body = json!({"messages": [{"role": "user", "content": "Say hello"}]});
        let result = muse_web_chat(
            &endpoint,
            "hatch_sess=fixture; hatch_gw=old",
            None,
            &body,
            Some(&mock.base),
            &options,
        )
        .await
        .unwrap();
        assert_eq!(
            result.outcome.content, "Hello from Muse fixture cookie:yes",
            "deltas: {:?}",
            result.outcome.deltas
        );
        assert_eq!(result.outcome.deltas.concat(), result.outcome.content);
        assert!(
            result.cookie_header.contains("hatch_gw=rotated"),
            "rotated cookie returned for persistence: {}",
            result.cookie_header
        );
        assert!(mock.saw("/api/session"));
        drop(lease);
        pool.shutdown();
    }

    #[tokio::test]
    async fn muse_fixture_image_video_and_link_fallback() {
        let Some(pool) = fixture_pool() else {
            eprintln!("skipping muse media fixture test: no browser binary");
            return;
        };
        let mock = muse_mock();
        let mut lease = pool.acquire("muse-web:media").unwrap();
        let endpoint = lease.session().cdp_http_url.clone();
        let options = fast_muse(format!("{}/thread/new", mock.base));
        let image = muse_web_media(
            &endpoint,
            "hatch_sess=fixture",
            "image",
            "a square",
            Some("16:9"),
            None,
            1,
            &[],
            Some(&mock.base),
            &options,
        )
        .await
        .unwrap();
        assert_eq!(image.media[0].mime, "image/png");
        assert_eq!(
            (image.media[0].width, image.media[0].height),
            (Some(120), Some(80))
        );
        let video = muse_web_media(
            &endpoint,
            "hatch_sess=fixture",
            "video",
            "waves",
            None,
            Some(5.0),
            1,
            &[],
            Some(&mock.base),
            &options,
        )
        .await
        .unwrap();
        assert_eq!(video.media[0].mime, "video/mp4");
        assert!(!video.media[0].b64.is_empty());
        // Text-only reply → ask-to-attach → media link in bubble.
        let linked = muse_web_media(
            &endpoint,
            "hatch_sess=fixture",
            "image",
            "TEXTONLY square",
            None,
            None,
            1,
            &[],
            Some(&mock.base),
            &options,
        )
        .await
        .unwrap();
        assert_eq!(linked.media[0].mime, "image/png");
        assert!(mock.saw("/media/pic.png"));
        drop(lease);
        pool.shutdown();
    }

    #[tokio::test]
    async fn chatgpt_image_http_loopback() {
        let download = Mock::start(vec![
            Route::new("/dl/img.png", b"\x89PNG-fake".to_vec()).content_type("image/png"),
        ]);
        let conv_id = "123e4567-e89b-12d3-a456-426614174000";
        let sse = format!(
            "data: {{\"conversation_id\":\"{conv_id}\",\"asset\":\"sediment://sed1\"}}\n\n"
        );
        let mock = Mock::start(vec![
            Route::new(
                "/backend-api/sentinel/chat-requirements/prepare",
                br#"{"prepare_token":"prep1"}"#.to_vec(),
            ),
            Route::new(
                "/backend-api/sentinel/chat-requirements",
                br#"{"token":"req1","proofofwork":{"required":true,"seed":"seed","difficulty":"f"}}"#
                    .to_vec(),
            ),
            Route::new(
                "/backend-api/f/conversation/prepare",
                br#"{"conduit_token":"cond1"}"#.to_vec(),
            ),
            Route::new("/backend-api/f/conversation", sse.into_bytes())
                .content_type("text/event-stream"),
            Route::new(
                "/attachment/sed1/download",
                format!(r#"{{"download_url":"{}/dl/img.png"}}"#, download.base).into_bytes(),
            ),
        ]);
        let options = ChatGptImageOptions {
            base_url: Some(mock.base.clone()),
            poll_initial: Duration::from_millis(1),
            poll_interval: Duration::from_millis(1),
            ..Default::default()
        };
        let media = chatgpt_web_image("access1", "session=abc", "a cat", Some("16:9"), 1, &options)
            .await
            .unwrap();
        assert_eq!(media.len(), 1);
        assert_eq!(media[0].mime, "image/png");
        assert!(!media[0].b64.is_empty());
        assert!(mock.saw("picture_v2"));
        assert!(mock.saw("cond1"));
        assert!(download.saw("/dl/img.png"));
    }

    #[tokio::test]
    async fn chatgpt_image_http_poll_quota() {
        let conv_id = "123e4567-e89b-12d3-a456-426614174000";
        let sse = format!("data: {{\"conversation_id\":\"{conv_id}\"}}\n\n");
        let mock = Mock::start(vec![
            Route::new(
                "/backend-api/sentinel/chat-requirements/prepare",
                br#"{"prepare_token":"prep1"}"#.to_vec(),
            ),
            Route::new(
                "/backend-api/sentinel/chat-requirements",
                br#"{"token":"req1"}"#.to_vec(),
            ),
            Route::new(
                "/backend-api/f/conversation/prepare",
                br#"{"conduit_token":"cond1"}"#.to_vec(),
            ),
            Route::new("/backend-api/f/conversation", sse.into_bytes())
                .content_type("text/event-stream"),
            Route::new(
                "/backend-api/conversation/",
                br#"{"error":"ChatGPTAgentToolRateLimitException"}"#.to_vec(),
            ),
        ]);
        let options = ChatGptImageOptions {
            base_url: Some(mock.base.clone()),
            poll_initial: Duration::from_millis(1),
            poll_interval: Duration::from_millis(1),
            poll_timeout: Duration::from_secs(5),
            ..Default::default()
        };
        let err = chatgpt_web_image("access1", "session=abc", "a cat", None, 1, &options)
            .await
            .unwrap_err();
        assert_eq!(err.status, 429);
    }
    #[test]
    fn chatgpt_attachment_resolve_and_upload_url() {
        let png_1x1 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII=";
        let sources = vec![
            json!({"kind": "image", "ref": format!("data:image/png;base64,{png_1x1}"),
                   "name": "image-1.png", "mimeType": "image/png"}),
            json!({"kind": "file", "ref": "data:text/plain;base64,aGVsbG8=",
                   "name": "a.txt", "mimeType": "text/plain"}),
        ];
        let resolved = chatgpt_resolve_attachments(&sources).unwrap();
        assert_eq!(resolved.len(), 2);
        assert_eq!((resolved[0].width, resolved[0].height), (Some(1), Some(1)));
        assert_eq!(resolved[0].mime_type, "image/png");
        assert_eq!(resolved[1].data, b"hello");
        // Oracle 400s: remote ref, mime mismatch, bad base64, undecodable.
        for (source, needle) in [
            (
                json!({"kind": "image", "ref": "https://x/y.png", "name": "y.png"}),
                "must be data URLs",
            ),
            (
                json!({"kind": "image", "ref": format!("data:image/jpeg;base64,{png_1x1}"),
                    "name": "y.jpg", "mimeType": "image/jpeg"}),
                "does not match",
            ),
            (
                json!({"kind": "file", "ref": "data:text/plain;base64,%%%", "name": "a.txt"}),
                "invalid base64",
            ),
            (
                json!({"kind": "image", "ref": "data:image/png;base64,aGVsbG8=", "name": "y.png"}),
                "undecodable",
            ),
        ] {
            let err = chatgpt_resolve_attachments(&[source]).unwrap_err();
            assert_eq!(err.status, 400, "{needle}");
            assert!(err.message.contains(needle), "{} vs {needle}", err.message);
        }
        // Sniff: GIF + WebP VP8X dimensions.
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&[3, 0, 2, 0]);
        assert_eq!(chatgpt_sniff_image(&gif), Some(("gif", 3, 2)));
        let mut webp = b"RIFF\0\0\0\0WEBPVP8X\0\0\0\0\0\0\0\0".to_vec();
        webp.extend_from_slice(&[9, 0, 0, 4, 0, 0]);
        assert_eq!(chatgpt_sniff_image(&webp), Some(("webp", 10, 5)));
        // Upload destination: oracle https oaiusercontent only in prod.
        assert!(
            chatgpt_require_upload_url(
                "https://files.oaiusercontent.com/blob?sig=x",
                "https://chatgpt.com"
            )
            .is_ok()
        );
        for bad in [
            "https://evil.example/blob",
            "http://files.oaiusercontent.com/blob",
            "https://oaiusercontent.com.evil.example/blob",
            "http://127.0.0.1:9/blob",
        ] {
            assert_eq!(
                chatgpt_require_upload_url(bad, "https://chatgpt.com")
                    .unwrap_err()
                    .status,
                502,
                "{bad}"
            );
        }
        // Loopback fixture seam only under a loopback page origin.
        assert!(
            chatgpt_require_upload_url("http://127.0.0.1:9/blob", "http://127.0.0.1:8").is_ok()
        );
    }

    // -- chatgpt-web Turnstile browser fallback fixture -------------
    //
    // Loopback page mimicking chatgpt.com's shape for the oracle
    // clean-room path: a modulepreload first-party asset whose
    // contract markers parse, whose turnstile manager mints a
    // FIXTURE token in-page, and a mock /backend-api asserting the
    // sentinel headers (Turnstile included) are presented. This
    // proves discovery → bridge injection → in-page challenge →
    // in-page conversation → direct-SSE parse; it does not prove
    // anything about live chatgpt.com.

    const CHATGPT_FIXTURE_PAGE: &str = r#"<!doctype html><html><head>
<link rel="modulepreload" href="/cdn/assets/fixture123.js">
</head><body><h1>ChatGPT fixture</h1></body></html>"#;

    fn fast_chatgpt_browser(page_url: String) -> ChatGptBrowserOptions {
        ChatGptBrowserOptions {
            page_url: Some(page_url),
            poll_interval: Duration::from_millis(50),
            ready_timeout: Duration::from_secs(10),
            discovery_timeout: Duration::from_secs(10),
            turn_timeout: Duration::from_secs(20),
            plugin_hints: Vec::new(),
        }
    }

    fn chatgpt_fixture_mock(download_base: &str) -> Mock {
        let conv_id = "123e4567-e89b-12d3-a456-426614174000";
        let sse = format!(
            "event: delta_encoding\ndata: \"v1\"\n\n\
             data: {{\"conversation_id\":\"{conv_id}\",\"turn_exchange_id\":\"turn1\",\"asset\":\"sediment://sed1\"}}\n\n\
             event: delta\ndata: {{\"p\":\"\",\"o\":\"add\",\"v\":{{\"message\":{{\"author\":{{\"role\":\"assistant\"}},\"content\":{{\"content_type\":\"text\",\"parts\":[\"Hello from ChatGPT browser fixture\"]}},\"status\":\"finished_successfully\",\"end_turn\":true}}}}}}\n\n\
             data: [DONE]\n\n"
        );
        Mock::start(vec![
            Route::new(
                "/cdn/assets/fixture123.js",
                crate::chatgpt_web_first_party::turnstile_bridge_tests::FIXTURE_ASSET
                    .as_bytes()
                    .to_vec(),
            )
            .content_type("text/javascript"),
            Route::new(
                "/api/auth/session",
                br#"{"accessToken":"fixture-access"}"#.to_vec(),
            ),
            Route::new(
                "/backend-api/f/conversation/prepare",
                br#"{"conduit_token":"cond1"}"#.to_vec(),
            ),
            Route::new("/backend-api/f/conversation", sse.into_bytes())
                .content_type("text/event-stream"),
            Route::new("/backend-api/files/process_upload_stream", b"{}".to_vec()),
            Route::new(
                "/backend-api/files",
                format!(
                    r#"{{"file_id":"file-fixture-1","upload_url":"{download_base}/upload/blob"}}"#
                )
                .into_bytes(),
            ),
            Route::new(
                "/attachment/sed1/download",
                format!(r#"{{"download_url":"{download_base}/dl/img.png"}}"#).into_bytes(),
            ),
            Route::new("/", CHATGPT_FIXTURE_PAGE.as_bytes().to_vec()).content_type("text/html"),
        ])
    }

    fn mock_saw_lower(mock: &Mock, needle: &str) -> bool {
        mock.requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.to_lowercase().contains(needle))
    }

    #[test]
    fn chatgpt_turnstile_browser_fixture_chat() {
        let Some(pool) = fixture_pool() else {
            eprintln!("skipping chatgpt browser fixture test: no browser binary");
            return;
        };
        let download = Mock::start(vec![
            Route::new("/dl/img.png", b"\x89PNG-fake".to_vec()).content_type("image/png"),
            Route::new("/upload/blob", b"{}".to_vec()),
        ]);
        let mock = chatgpt_fixture_mock(&download.base);
        let mut lease = pool.acquire("chatgpt-web:fixture").unwrap();
        let endpoint = lease.session().cdp_http_url.clone();
        let options = fast_chatgpt_browser(format!("{}/?temporary-chat=true", mock.base));
        let body = json!({"messages": [{"role": "user", "content": "Say hello"}]});
        let outcome = chatgpt_web_chat_browser_request(
            &endpoint,
            "session=fixture",
            "gpt-5-6",
            &body,
            &options,
        )
        .unwrap();
        assert_eq!(outcome.content, "Hello from ChatGPT browser fixture");
        assert_eq!(
            outcome.session_id.as_deref(),
            Some("123e4567-e89b-12d3-a456-426614174000")
        );
        // The in-page Turnstile/proof/requirements tokens reached
        // the conversation endpoint as sentinel headers.
        assert!(mock_saw_lower(
            &mock,
            "openai-sentinel-turnstile-token: turnstile-fixture-token"
        ));
        assert!(mock_saw_lower(
            &mock,
            "openai-sentinel-proof-token: proof-fixture-token"
        ));
        assert!(mock_saw_lower(
            &mock,
            "openai-sentinel-chat-requirements-token: req-fixture"
        ));
        assert!(mock.saw("Say hello"));
        assert!(mock.saw("\"model\":\"gpt-5-6\""));
        // Attachment turn: register in-page -> host PUT
        // -> process in-page -> multimodal draft.
        let png_1x1 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8Xw8AAwMCAO+ip1sAAAAASUVORK5CYII=";
        let body = json!({"messages": [{"role": "user", "content": [
            {"type": "text", "text": "Describe this"},
            {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{png_1x1}")}},
        ]}]});
        let outcome = chatgpt_web_chat_browser_request(
            &endpoint,
            "session=fixture",
            "gpt-5-6",
            &body,
            &options,
        )
        .unwrap();
        assert_eq!(outcome.content, "Hello from ChatGPT browser fixture");
        assert!(mock.saw("\"use_case\":\"multimodal\""));
        assert!(mock.saw("/backend-api/files/process_upload_stream"));
        assert!(mock.saw("multimodal_text"));
        assert!(mock.saw("sediment://file-fixture-1"));
        assert!(mock.saw("\"attachments\":[{\"id\":\"file-fixture-1\""));
        assert!(download.saw("PUT /upload/blob"));
        assert!(mock_saw_lower(&download, "x-ms-blob-type: blockblob"));
        // Remote (non-data-URL) attachment is the oracle 400, pre-page.
        let body = json!({"messages": [{"role": "user", "content": [
            {"type": "text", "text": "Describe this"},
            {"type": "image_url", "image_url": {"url": "https://example.com/x.png"}},
        ]}]});
        let err = chatgpt_web_chat_browser_request(
            &endpoint,
            "session=fixture",
            "gpt-5-6",
            &body,
            &options,
        )
        .unwrap_err();
        assert_eq!(err.status, 400);
        assert!(err.message.contains("must be data URLs"));
        // Unsupported model is the oracle adapter 400, before any page.
        let body = json!({"messages": [{"role": "user", "content": "Say hello"}]});
        let err = chatgpt_web_chat_browser_request(
            &endpoint,
            "session=fixture",
            "gpt-4o",
            &body,
            &options,
        )
        .unwrap_err();
        assert_eq!(err.status, 400);
        // No cookie credential: honest 401, never a fabricated turn.
        let err = chatgpt_web_chat_browser_request(&endpoint, "", "gpt-5-6", &body, &options)
            .unwrap_err();
        assert_eq!(err.status, 401);
        drop(lease);
        pool.shutdown();
    }

    #[tokio::test]
    async fn chatgpt_turnstile_browser_fixture_image() {
        let Some(pool) = fixture_pool() else {
            eprintln!("skipping chatgpt browser image fixture test: no browser binary");
            return;
        };
        let download = Mock::start(vec![
            Route::new("/dl/img.png", b"\x89PNG-fake".to_vec()).content_type("image/png"),
        ]);
        let mock = chatgpt_fixture_mock(&download.base);
        let mut lease = pool.acquire("chatgpt-web:fixture-image").unwrap();
        let endpoint = lease.session().cdp_http_url.clone();
        let browser_options = fast_chatgpt_browser(format!("{}/?temporary-chat=true", mock.base));
        let image_options = ChatGptImageOptions {
            base_url: Some(mock.base.clone()),
            poll_initial: Duration::from_millis(1),
            poll_interval: Duration::from_millis(1),
            ..Default::default()
        };
        let media = chatgpt_web_image_browser(
            &endpoint,
            "session=fixture",
            "a cat",
            Some("16:9"),
            1,
            &browser_options,
            &image_options,
        )
        .await
        .unwrap();
        assert_eq!(media.len(), 1);
        assert_eq!(media[0].mime, "image/png");
        assert!(!media[0].b64.is_empty());
        // Sentinel headers minted in-page (Turnstile included) and
        // the page access token were presented to picture_v2.
        assert!(mock_saw_lower(
            &mock,
            "openai-sentinel-turnstile-token: turnstile-fixture-token"
        ));
        assert!(mock_saw_lower(
            &mock,
            "authorization: bearer fixture-access"
        ));
        assert!(mock.saw("picture_v2"));
        drop(lease);
        pool.shutdown();
    }
}
