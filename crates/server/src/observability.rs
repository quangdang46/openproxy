//! Request-id propagation + access logging (outermost
//! middleware).
//!
//! Before this layer the server had no correlation id at all:
//! a client reporting a failed request could not be matched to
//! anything server-side, and the only log lines were scattered
//! `eprintln!`s with no request context.
//!
//! Behavior:
//! - Inbound `x-request-id` is honored when it is safe to echo
//!   and log (1–128 visible ASCII chars, no spaces/quotes —
//!   anything else could inject fake fields into the log line
//!   or split the response header); otherwise a fresh UUID v4
//!   is generated.
//! - The id is stamped onto the request headers (replacing an
//!   invalid inbound value) and stored as a [`RequestId`]
//!   extension, so handlers that build upstream calls can
//!   propagate it. It is deliberately NOT forced into
//!   provider-specific upstream header sets: several executors
//!   mint their own per-attempt ids (codebuddy, github, …) as
//!   oracle parity, and some providers reject unknown headers.
//! - Every response carries `x-request-id`, including guard
//!   rejections, 404/405s, and static assets — this layer is
//!   added last in `build_router_with_state_and_dir`, i.e. it
//!   wraps the dashboard guard.
//! - Access log: one structured `key=value` line per request
//!   on stderr. Default is failures only (status ≥ 400 — the
//!   requests an operator actually needs to correlate, without
//!   flooding stderr with dashboard asset hits);
//!   `OPENPROXY_ACCESS_LOG=1` logs everything, `=0` disables.
//!   The query string is never logged (`?key=` carries client
//!   API keys); the path passes through
//!   `openproxy_core::redact::redact_secrets` in case a token
//!   rides in a path segment. `duration_ms` is time to
//!   response head — for streamed chat/SSE bodies the stream
//!   continues after this middleware returns.

use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, StatusCode},
    middleware::Next,
    response::Response,
};

/// Correlation id for the current request, available to
/// handlers as an axum extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestId(pub String);

pub const REQUEST_ID_HEADER: &str = "x-request-id";

/// Safe to echo in a header and print unquoted in a log line:
/// bounded length, visible ASCII, no space/quote/backslash
/// (log-field injection) and no controls.
fn valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| (0x21..=0x7e).contains(&b) && b != b'"' && b != b'\\')
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AccessLog {
    Off,
    Failures,
    All,
}

impl AccessLog {
    fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("1") | Some("true") | Some("yes") | Some("all") => AccessLog::All,
            Some("0") | Some("false") | Some("no") | Some("off") => AccessLog::Off,
            _ => AccessLog::Failures,
        }
    }

    fn from_env() -> Self {
        // Read once: the mode is an operator knob set at
        // process start, and per-request env reads would also
        // make tests order-dependent.
        static MODE: std::sync::OnceLock<AccessLog> = std::sync::OnceLock::new();
        *MODE
            .get_or_init(|| AccessLog::parse(std::env::var("OPENPROXY_ACCESS_LOG").ok().as_deref()))
    }

    fn should_log(self, status: StatusCode) -> bool {
        match self {
            AccessLog::Off => false,
            AccessLog::All => true,
            AccessLog::Failures => status.as_u16() >= 400,
        }
    }
}

/// One structured access-log line. Pure for tests; the caller
/// owns the `eprintln!`.
fn format_access_log(
    request_id: &str,
    method: &str,
    path: &str,
    status: StatusCode,
    duration_ms: u128,
) -> String {
    format!(
        "openproxy-server: request_id={} method={} path={} status={} duration_ms={}",
        request_id,
        method,
        openproxy_core::redact::redact_secrets(path),
        status.as_u16(),
        duration_ms
    )
}

pub async fn request_id_middleware(mut req: Request<Body>, next: Next) -> Response {
    let request_id = req
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|v| valid_request_id(v))
        .map(str::to_string)
        .unwrap_or_else(openproxy_db::sqlite_store::new_uuid_v4);

    // Stamp the canonical value downstream: handlers see the
    // same id the client gets back, even when the inbound one
    // was missing/invalid.
    if let Ok(value) = HeaderValue::from_str(&request_id) {
        req.headers_mut().insert(REQUEST_ID_HEADER, value);
    }
    req.extensions_mut().insert(RequestId(request_id.clone()));

    let method = req.method().clone();
    // Path only — never the query string (`?key=` API keys,
    // OAuth `?code=`).
    let path = req.uri().path().to_string();
    let started = std::time::Instant::now();
    let mut resp = next.run(req).await;
    let status = resp.status();

    if let Ok(value) = HeaderValue::from_str(&request_id) {
        resp.headers_mut().insert(REQUEST_ID_HEADER, value);
    }
    if AccessLog::from_env().should_log(status) {
        eprintln!(
            "{}",
            format_access_log(
                &request_id,
                method.as_str(),
                &path,
                status,
                started.elapsed().as_millis()
            )
        );
    }
    resp
}

/// Edge security headers + CORS preflight normalization
/// (round-35 sweep). Layered outermost with the request-id
/// middleware so guard rejections, 404/405s, static assets, SSE
/// streams, and proxied HTML all carry them. Existing handler /
/// upstream values are never overwritten (e.g. an upstream
/// `X-Frame-Options` forwarded by the headroom proxy wins).
///
/// - `X-Content-Type-Options: nosniff` on everything: API JSON,
///   SSE, and media responses must not be sniffed into HTML/JS
///   when a browser navigates to them directly. Handlers set
///   explicit content types everywhere, so nothing legitimate
///   relied on sniffing.
/// - `Referrer-Policy: same-origin` on everything: dashboard
///   URLs (which can carry `?key=` / OAuth codes) never leak to
///   external links; same-origin navigation keeps its referrer.
/// - `X-Frame-Options: SAMEORIGIN` on `text/html` only
///   (dashboard/login/callback shells, mimo login page,
///   headroom dashboard): clickjacking protection that still
///   allows the dashboard's own same-origin iframe. JSON/SSE
///   framing is meaningless and stays header-free, matching the
///   oracle's API surface.
/// - `Content-Security-Policy-Report-Only` on `text/html` only
///   ([`CSP_REPORT_ONLY_POLICY`], round 36): report-only never
///   blocks, so it cannot break the dashboard; violations show
///   in the browser console. API/SSE/media responses get no CSP
///   (a policy on JSON governs nothing and would only bloat
///   every `/v1` response). See `docs/csp-rollout.md` for the
///   audit behind each directive and the path to enforcing.
/// - A second, stricter report-only policy on eligible HTML
///   (round 37, phase-2 preparation): identical except
///   `script-src` drops `'unsafe-inline'` for `'sha256-…'`
///   hashes of the inline scripts actually in the served body
///   ([`csp_phase2_report_only_policy`]). Browsers evaluate
///   every report-only header independently, so this soaks the
///   post-`'unsafe-inline'` policy with zero blocking risk
///   while phase 1 stays the floor. Eligibility is narrow
///   (GET, 200, identity encoding, exact-size body within
///   [`CSP_PHASE2_MAX_HTML_BYTES`], no upstream report-only
///   policy, confidently inventoried scripts); anything else
///   gets phase 1 only, body untouched. Streaming bodies are
///   never buffered (exact-size check, same rule as
///   `conditional_json`).
/// - CORS: an `Access-Control-Allow-Headers: *` preflight answer
///   is widened to `*, Authorization`. The Fetch spec's wildcard
///   never covers `Authorization`, so the oracle's bare `*`
///   (kept pinned in the pure CORS cores) made every
///   cross-origin browser client with a Bearer key fail
///   preflight. The widening happens only here, at the wire
///   edge, and only for the exact wildcard value; origin is
///   never reflected and `Allow-Credentials` is never added
///   (the `/v1` key rides in a header, not a cookie).
///
/// Deliberately absent: HSTS (this listener is plain HTTP;
/// tunnels/reverse proxies terminate TLS and own that header),
/// an *enforcing* CSP (report-only first — see
/// [`CSP_REPORT_ONLY_POLICY`]), COOP/CORP (OAuth popups rely on
/// `window.opener`, cross-origin API embedding is a feature).
/// Report-only CSP for HTML responses (round 36). Designed to
/// fit the shipped Astro/React dashboard as audited in
/// `docs/csp-rollout.md`, so the soak should report ~nothing on
/// first-party pages and any report is a real finding:
///
/// - `script-src`/`style-src` keep `'unsafe-inline'`: every
///   Astro page ships inline bootstrap/theme scripts and an
///   inline `<style>` (5 distinct scripts / 2 distinct styles
///   across the build), React style props and Monaco inject
///   inline styles at runtime, and the server-rendered OAuth /
///   mimo result pages carry inline script+style. Dropping
///   `'unsafe-inline'` from `script-src` is phase 2: since
///   round 37 a second report-only header carries serve-time
///   `'sha256-…'` hashes instead (see
///   [`csp_phase2_report_only_policy`]); this phase-1 policy
///   keeps `'unsafe-inline'` until enforcement. No
///   `'unsafe-eval'`: nothing in `web/src` uses
///   `eval`/`new Function`.
/// - Everything else is `'self'`: scripts/styles/fonts/icons/
///   provider logos are self-hosted (Monaco is bundled, not
///   CDN), fetch + SSE (`/api/usage/stream`,
///   `/api/translator/console-logs/stream`) are same-origin,
///   and the headroom iframe loads the same-origin
///   `/api/headroom/proxy/dashboard` proxy path.
/// - `connect-src` additionally allows
///   `https://raw.githubusercontent.com`: the changelog modal
///   fetches `CHANGELOG.md` from there directly in the browser
///   (`GITHUB_CONFIG.changelogUrl` in
///   `web/src/shared/constants/config.ts`).
/// - `img-src`/`media-src` allow `data:`/`blob:` (media-test
///   results render `b64_json` data URLs and `createObjectURL`
///   blobs; bundled CSS inlines small `data:` images) and
///   `https:` (provider-returned image/video result URLs are
///   rendered directly).
/// - `worker-src 'self' blob:`: Monaco's editor/json workers
///   are same-origin `/_astro/*.worker-*.js` chunks; `blob:`
///   covers worker wrappers that construct from a blob URL.
/// - `object-src 'none'`, `base-uri 'self'`,
///   `form-action 'self'`, `frame-ancestors 'self'` (mirrors
///   `X-Frame-Options: SAMEORIGIN` for CSP-aware browsers).
/// - No `report-uri`/`report-to`: there is no existing report
///   endpoint, and inventing an unauthenticated POST route
///   would expand the guard's public allow-list for telemetry
///   the browser console already surfaces during the soak.
///   The rollout doc describes collecting reports if/when a
///   collector is justified. No `upgrade-insecure-requests`:
///   this listener is plain HTTP on localhost/LAN by design.
pub const CSP_REPORT_ONLY_POLICY: &str = "default-src 'self'; \
    script-src 'self' 'unsafe-inline'; \
    style-src 'self' 'unsafe-inline'; \
    img-src 'self' data: blob: https:; \
    font-src 'self' data:; \
    connect-src 'self' https://raw.githubusercontent.com; \
    worker-src 'self' blob:; \
    media-src 'self' data: blob: https:; \
    frame-src 'self'; \
    frame-ancestors 'self'; \
    object-src 'none'; \
    base-uri 'self'; \
    form-action 'self'";

/// Largest HTML body the phase-2 hash pass will buffer. The
/// shipped dashboard pages are ≤ ~12 KiB and the server-rendered
/// result pages are ~1 KiB; 1 MiB leaves wide headroom for the
/// proxied headroom dashboard while bounding the copy a
/// pathological upstream page can force. Larger (or
/// unknown-length/streaming) HTML gets the phase-1 policy only.
pub const CSP_PHASE2_MAX_HTML_BYTES: u64 = 1024 * 1024;

/// Bounds on the inline-script inventory: beyond these the
/// phase-2 header would bloat (64 hashes ≈ 3.5 KiB of header)
/// or the page is not one of ours, so the pass abstains and
/// phase 1 alone is sent. The audited build has ≤ 4 inline
/// scripts per page, 5 distinct across all 249 pages.
const CSP_PHASE2_MAX_INLINE_SCRIPTS: usize = 512;
const CSP_PHASE2_MAX_DISTINCT_HASHES: usize = 64;

/// Phase-2 report-only policy: [`CSP_REPORT_ONLY_POLICY`] with
/// `script-src 'self' 'unsafe-inline'` replaced by
/// `script-src 'self'` plus one `'sha256-…'` source per inline
/// script in the served body (see [`csp_inline_script_hashes`]).
/// Everything else is byte-identical, including
/// `style-src 'unsafe-inline'` (React style props and Monaco
/// inject inline styles at runtime; style hashes cannot cover
/// those). With no inline scripts the result is
/// `script-src 'self'`, which also reports inline event
/// handlers and `javascript:` URLs — none exist in the audited
/// build, so any such report is a finding.
///
/// Serve-time hashing (over build-time) is deliberate: the
/// server can serve a `web/dist` built separately from the
/// binary, and the OAuth/MiMo result pages interpolate script
/// bodies per response, so only the served bytes are always
/// the right thing to hash. The cost is one SHA-256 over each
/// inline script (≤ ~5 KiB in the audited build) per HTML
/// response; no caching layer is warranted at that size.
pub fn csp_phase2_report_only_policy(script_hashes: &[String]) -> String {
    let mut script_src = String::from("script-src 'self'");
    for hash in script_hashes {
        script_src.push(' ');
        script_src.push_str(hash);
    }
    // The needle is a substring of the phase-1 constant above;
    // the unit tests pin that the replacement happened and that
    // no other directive moved.
    CSP_REPORT_ONLY_POLICY.replacen("script-src 'self' 'unsafe-inline'", &script_src, 1)
}

/// `'sha256-<base64>'` CSP source expressions for every inline
/// script a browser would execute (or treat as an import map /
/// speculation rules, which `script-src` also governs) in
/// `html`, deduplicated and sorted for a deterministic header.
///
/// Returns `None` — abstain from phase 2, send phase 1 only —
/// when the inventory cannot be made confidently: unterminated
/// tag/comment/script, script-data double-escape
/// (`<!-- … <script> … </script>` inside a script, where the
/// browser would not end the element where a plain scan does),
/// non-UTF-8 or NUL-bearing script text (the browser hashes
/// the decoded, replacement-char-substituted text, not these
/// bytes), or an inventory over the caps above. Abstaining is
/// always safe: report-only phase 1 still applies.
///
/// Hash input is the exact script text with CR/CRLF normalized
/// to LF, matching the HTML parser's input-stream
/// normalization before the browser hashes the element's text.
/// External scripts (`src` present; the browser ignores any
/// inline body) and data blocks (`type="application/json"`
/// etc.) are skipped. `<script>` lookalikes inside comments,
/// raw-text elements (`<style>`, `<textarea>`, …), and quoted
/// attribute values are not scripts and are skipped. Known
/// limitation: entity references in attribute values
/// (`type="text&#x2f;javascript"`) are not decoded, so such a
/// script would be missed and *reported* by the phase-2 soak
/// rather than silently allowed — fail-visible, by design.
pub fn csp_inline_script_hashes(html: &[u8]) -> Option<Vec<String>> {
    use sha2::Digest as _;

    // Raw-text / RCDATA elements whose content is never markup:
    // a `<script>` string inside one is text, not an element.
    const RAW_TEXT: &[&str] = &[
        "style", "textarea", "title", "noscript", "xmp", "iframe", "noembed", "noframes",
    ];

    let mut hashes = std::collections::BTreeSet::new();
    let mut inline_scripts = 0usize;
    let mut pos = 0usize;
    while let Some(lt) = find_byte(html, b'<', pos) {
        let rest = &html[lt..];
        if rest.starts_with(b"<!--") {
            // Comment: skip to its close; an unterminated
            // comment swallows the rest of the document.
            pos = lt + 4 + find_subslice(&html[lt + 4..], b"-->")? + 3;
            continue;
        }
        if rest.starts_with(b"<!") || rest.starts_with(b"<?") || rest.starts_with(b"</") {
            // Doctype / bogus comment / end tag: no attributes
            // we care about; skip to the closing bracket.
            pos = find_byte(html, b'>', lt)? + 1;
            continue;
        }
        if !rest.get(1).is_some_and(u8::is_ascii_alphabetic) {
            pos = lt + 1; // a literal '<' in text
            continue;
        }
        let StartTag {
            name,
            attrs,
            content_start,
        } = parse_start_tag(html, lt)?;
        if name == "plaintext" {
            break; // the rest of the document is text
        }
        if RAW_TEXT.contains(&name.as_str()) {
            let (_, after) = find_end_tag(html, content_start, &name)?;
            pos = after;
            continue;
        }
        if name != "script" {
            pos = content_start;
            continue;
        }
        let (content_end, after) = find_end_tag(html, content_start, "script")?;
        pos = after;
        let has_src = attrs.iter().any(|(n, _)| n == "src");
        let script_type = attrs
            .iter()
            .find(|(n, _)| n == "type")
            .map(|(_, v)| v.trim().to_ascii_lowercase());
        if has_src || !is_hashable_script_type(script_type.as_deref()) {
            continue;
        }
        inline_scripts += 1;
        if inline_scripts > CSP_PHASE2_MAX_INLINE_SCRIPTS {
            return None;
        }
        let content = &html[content_start..content_end];
        if content.contains(&0) || std::str::from_utf8(content).is_err() {
            return None;
        }
        // Script-data double-escape: inside `<!-- … <script>`,
        // the browser stays in the script past the first
        // `</script>`; a plain scan would hash a truncated
        // body. Abstain rather than emit a wrong hash.
        if contains_case_insensitive(content, b"<!--")
            && contains_case_insensitive(content, b"<script")
        {
            return None;
        }
        let normalized;
        let hash_input: &[u8] = if content.contains(&b'\r') {
            normalized = normalize_newlines(content);
            &normalized
        } else {
            content
        };
        let digest = sha2::Sha256::digest(hash_input);
        use base64::Engine as _;
        hashes.insert(format!(
            "'sha256-{}'",
            base64::engine::general_purpose::STANDARD.encode(digest)
        ));
        if hashes.len() > CSP_PHASE2_MAX_DISTINCT_HASHES {
            return None;
        }
    }
    Some(hashes.into_iter().collect())
}

/// Union of inline-script hashes across every HTML page in the
/// built web dist (round 38 CSP soak sweep).
///
/// Why the union, not just the served page's own hashes: Astro's
/// ClientRouter soft navigation swaps the document body without a
/// reload, and clones + executes inline scripts from the
/// destination page that the initial document has not run yet
/// (dedup is by script text). Those clones execute under the
/// *initial* document's policy, so a per-page hash list reports
/// on real navigations — the sweep found `index.html` (3 inline
/// scripts) -> `/dashboard` (a fourth, the island loader) would
/// report under phase 2, and enforcement would block hydration.
/// The document policy therefore has to cover every inline script
/// any soft-navigable page may clone: the dist-wide union (5
/// hashes across 249 pages in the audited build). This does not
/// widen trust beyond first-party shipped code — every hash pins
/// an exact script body already served from this dist.
///
/// Computed once at router build from the dist actually being
/// served (no build-time constant to go stale). Bounded like the
/// per-page pass: at most 1024 HTML files, each within
/// [`CSP_PHASE2_MAX_HTML_BYTES`], at most
/// [`CSP_PHASE2_MAX_DISTINCT_HASHES`] distinct hashes. Any miss —
/// unreadable dir/file, a page the scanner abstains on, over a
/// cap — returns an empty vec and phase 2 falls back to the
/// served page's own hashes (report-only: a missing union hash
/// is a console report, never a breakage). A dist rebuilt while
/// the server runs is picked up on restart; per-page hashes are
/// always computed from the served bytes regardless.
pub fn csp_dist_inline_script_hashes(dir: &std::path::Path) -> Vec<String> {
    const MAX_DIST_HTML_FILES: usize = 1024;
    let mut hashes = std::collections::BTreeSet::new();
    let mut files = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            return Vec::new();
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return Vec::new();
            };
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                return Vec::new();
            };
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if !file_type.is_file()
                || !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("html"))
            {
                continue;
            }
            files += 1;
            if files > MAX_DIST_HTML_FILES {
                return Vec::new();
            }
            let Ok(bytes) = std::fs::read(&path) else {
                return Vec::new();
            };
            if bytes.len() as u64 > CSP_PHASE2_MAX_HTML_BYTES {
                return Vec::new();
            }
            let Some(page_hashes) = csp_inline_script_hashes(&bytes) else {
                return Vec::new();
            };
            hashes.extend(page_hashes);
            if hashes.len() > CSP_PHASE2_MAX_DISTINCT_HASHES {
                return Vec::new();
            }
        }
    }
    hashes.into_iter().collect()
}

/// CSP report-only header lines (CRLF-terminated) for the raw
/// OAuth callback listeners, which write HTTP by hand and so
/// bypass [`security_headers_middleware`] (round 38 sweep: the
/// IDE/Zed result pages were the only HTML we serve with no
/// policy at all, contradicting docs/csp-rollout.md). Phase 1
/// always; phase 2 (hashes of the body's inline scripts) only
/// when `phase2` is set — callers pass `status == 200` to mirror
/// the middleware's eligibility. Report-only, so this cannot
/// change callback behavior; the countdown script is hashed from
/// the exact body served.
pub fn csp_report_only_header_lines(body: &str, phase2: bool) -> String {
    let mut lines = format!("Content-Security-Policy-Report-Only: {CSP_REPORT_ONLY_POLICY}\r\n");
    if phase2 {
        if let Some(hashes) = csp_inline_script_hashes(body.as_bytes()) {
            lines.push_str(&format!(
                "Content-Security-Policy-Report-Only: {}\r\n",
                csp_phase2_report_only_policy(&hashes)
            ));
        }
    }
    lines
}

/// Whether a `<script type>` value denotes content `script-src`
/// governs: absent/empty (classic script), `module`,
/// `importmap`, `speculationrules`, or a JavaScript MIME type
/// essence (HTML spec list; parameters after `;` are stripped
/// for the essence comparison).
fn is_hashable_script_type(script_type: Option<&str>) -> bool {
    const JS_MIME_ESSENCES: &[&str] = &[
        "application/ecmascript",
        "application/javascript",
        "application/x-ecmascript",
        "application/x-javascript",
        "text/ecmascript",
        "text/javascript",
        "text/javascript1.0",
        "text/javascript1.1",
        "text/javascript1.2",
        "text/javascript1.3",
        "text/javascript1.4",
        "text/javascript1.5",
        "text/jscript",
        "text/livescript",
        "text/x-ecmascript",
        "text/x-javascript",
    ];
    match script_type {
        None | Some("") => true,
        Some("module" | "importmap" | "speculationrules") => true,
        Some(value) => {
            let essence = value.split(';').next().unwrap_or_default().trim();
            JS_MIME_ESSENCES.contains(&essence)
        }
    }
}

/// A parsed start tag: lowercased name, attributes
/// (lowercased names, first occurrence wins per HTML parsing;
/// values verbatim), and the offset just past `>`.
struct StartTag {
    name: String,
    attrs: Vec<(String, String)>,
    content_start: usize,
}

/// Parse a start tag at `lt` (`<name attr=value …>`). Quoted
/// attribute values may contain `>` and `<script>` lookalikes.
/// `None` on EOF inside the tag or an unterminated quoted
/// value. A `/` before `>` is just skipped: HTML has no
/// self-closing script/raw-text elements, so
/// `<script/>…</script>` still has script content.
fn parse_start_tag(html: &[u8], lt: usize) -> Option<StartTag> {
    let mut i = lt + 1;
    let name_start = i;
    while i < html.len() && !html[i].is_ascii_whitespace() && html[i] != b'>' && html[i] != b'/' {
        i += 1;
    }
    let name = String::from_utf8_lossy(&html[name_start..i]).to_ascii_lowercase();
    let mut attrs: Vec<(String, String)> = Vec::new();
    loop {
        while i < html.len() && (html[i].is_ascii_whitespace() || html[i] == b'/') {
            i += 1;
        }
        if i >= html.len() {
            return None;
        }
        if html[i] == b'>' {
            return Some(StartTag {
                name,
                attrs,
                content_start: i + 1,
            });
        }
        let attr_start = i;
        while i < html.len()
            && !html[i].is_ascii_whitespace()
            && html[i] != b'='
            && html[i] != b'>'
            && html[i] != b'/'
        {
            i += 1;
        }
        let attr_name = String::from_utf8_lossy(&html[attr_start..i]).to_ascii_lowercase();
        while i < html.len() && html[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < html.len() && html[i] == b'=' {
            i += 1;
            while i < html.len() && html[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= html.len() {
                return None;
            }
            if html[i] == b'"' || html[i] == b'\'' {
                let quote = html[i];
                let value_start = i + 1;
                let close = find_byte(html, quote, value_start)?;
                value = String::from_utf8_lossy(&html[value_start..close]).into_owned();
                i = close + 1;
            } else {
                let value_start = i;
                while i < html.len() && !html[i].is_ascii_whitespace() && html[i] != b'>' {
                    i += 1;
                }
                value = String::from_utf8_lossy(&html[value_start..i]).into_owned();
            }
        }
        if !attr_name.is_empty() && !attrs.iter().any(|(n, _)| *n == attr_name) {
            attrs.push((attr_name, value));
        }
    }
}

/// Find `</name` (case-insensitive, followed by whitespace, `/`,
/// or `>`) at or after `from`; returns the content end (offset
/// of `<`) and the offset just past the end tag's `>`. `None`
/// if there is no such end tag, or the end tag carries a quoted
/// attribute (pathological; the `>` scan could land inside the
/// quotes, so abstain).
fn find_end_tag(html: &[u8], from: usize, name: &str) -> Option<(usize, usize)> {
    let mut pos = from;
    while let Some(lt) = find_byte(html, b'<', pos) {
        let rest = &html[lt..];
        let boundary = rest.get(2 + name.len());
        if rest.len() > 2 + name.len()
            && rest[1] == b'/'
            && rest[2..2 + name.len()].eq_ignore_ascii_case(name.as_bytes())
            && boundary.is_some_and(|b| *b == b'>' || *b == b'/' || b.is_ascii_whitespace())
        {
            let gt = find_byte(html, b'>', lt)?;
            if html[lt..gt].contains(&b'"') || html[lt..gt].contains(&b'\'') {
                return None;
            }
            return Some((lt, gt + 1));
        }
        pos = lt + 1;
    }
    None
}

fn find_byte(haystack: &[u8], needle: u8, from: usize) -> Option<usize> {
    haystack[from..]
        .iter()
        .position(|b| *b == needle)
        .map(|offset| from + offset)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn contains_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len()
        && haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

/// CR and CRLF become LF, as in the HTML input stream, so the
/// hash matches the text the browser actually hashes.
fn normalize_newlines(content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len());
    let mut i = 0;
    while i < content.len() {
        if content[i] == b'\r' {
            out.push(b'\n');
            if content.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
        } else {
            out.push(content[i]);
        }
        i += 1;
    }
    out
}

/// `dist_script_hashes` is the dist-wide inline-script hash union
/// ([`csp_dist_inline_script_hashes`], computed once at router
/// build; empty when no dist is served). Phase 2 unions it with
/// the served page's own hashes so ClientRouter soft navigation
/// does not report on cloned inline scripts (see that function).
pub async fn security_headers_middleware(
    State(dist_script_hashes): State<Arc<Vec<String>>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let is_options = req.method() == axum::http::Method::OPTIONS;
    let is_get = req.method() == axum::http::Method::GET;
    let mut resp = next.run(req).await;
    let is_html = resp
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.trim_start()
                .to_ascii_lowercase()
                .starts_with("text/html")
        });
    // Phase-2 (round 37): compute inline-script hashes from the
    // served body and append a second, stricter report-only
    // policy. Eligibility is deliberately narrow; every miss
    // falls back to phase 1 only with the body untouched:
    // - GET 200 HTML only (HEAD has no body to hash, 206/304
    //   are not the full document);
    // - no upstream report-only policy (theirs stays
    //   authoritative, same `or_insert` rule as phase 1) and
    //   no content-encoding (encoded bytes are not the HTML
    //   the browser parses);
    // - exact-size body within the cap, so streaming bodies
    //   are never buffered (same rule as `conditional_json`).
    let phase2_eligible = is_get
        && is_html
        && resp.status() == StatusCode::OK
        && !resp
            .headers()
            .contains_key(axum::http::header::CONTENT_SECURITY_POLICY_REPORT_ONLY)
        && !resp
            .headers()
            .contains_key(axum::http::header::CONTENT_ENCODING)
        && http_body::Body::size_hint(resp.body())
            .exact()
            .is_some_and(|len| len <= CSP_PHASE2_MAX_HTML_BYTES);
    let mut phase2_policy: Option<String> = None;
    let mut body_read_failed = false;
    if phase2_eligible {
        let (parts, body) = resp.into_parts();
        match axum::body::to_bytes(body, CSP_PHASE2_MAX_HTML_BYTES as usize).await {
            Ok(bytes) => {
                phase2_policy = csp_inline_script_hashes(&bytes).map(|page_hashes| {
                    // Union with the dist-wide set (soft-navigation
                    // clones run under this document's policy);
                    // both sides are capped, and the union stays
                    // within the distinct-hash cap or the dist set
                    // is dropped rather than bloating the header.
                    let mut union: std::collections::BTreeSet<String> =
                        page_hashes.iter().cloned().collect();
                    union.extend(dist_script_hashes.iter().cloned());
                    let hashes: Vec<String> = if union.len() <= CSP_PHASE2_MAX_DISTINCT_HASHES {
                        union.into_iter().collect()
                    } else {
                        page_hashes
                    };
                    csp_phase2_report_only_policy(&hashes)
                });
                // Byte-identical body: content-length and any
                // validators the handler set stay correct.
                resp = Response::from_parts(parts, Body::from(bytes));
            }
            Err(_) => {
                // Declared exact-size HTML failed to
                // materialize; the client would have received
                // a truncated body. Surface a plain 500 (with
                // the edge headers below) instead, matching
                // `conditional_json`'s precedent.
                body_read_failed = true;
                resp = Response::new(Body::from("Failed to read response body"));
                *resp.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                resp.headers_mut().insert(
                    axum::http::header::CONTENT_TYPE,
                    HeaderValue::from_static("text/plain; charset=utf-8"),
                );
            }
        }
    }
    // The synthetic 500 above is plain text, not the HTML the
    // handler meant to send; a genuine handler 500 HTML page
    // keeps its phase-1 policy as before.
    let is_html = is_html && !body_read_failed;
    let headers = resp.headers_mut();
    headers
        .entry(axum::http::header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    headers
        .entry(axum::http::header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("same-origin"));
    if is_html {
        headers
            .entry(axum::http::header::X_FRAME_OPTIONS)
            .or_insert(HeaderValue::from_static("SAMEORIGIN"));
        // Report-only: never blocks, so no dashboard behavior
        // can regress. `or_insert` keeps an upstream policy
        // (e.g. headroom's own) authoritative when present.
        headers
            .entry(axum::http::header::CONTENT_SECURITY_POLICY_REPORT_ONLY)
            .or_insert(HeaderValue::from_static(CSP_REPORT_ONLY_POLICY));
        // Second report-only header (phase 2): browsers
        // evaluate each independently, so the stricter
        // hash-based script-src soaks alongside phase 1.
        // Enforcement remains off for both.
        if let Some(policy) = phase2_policy {
            if let Ok(value) = HeaderValue::from_str(&policy) {
                headers.append(
                    axum::http::header::CONTENT_SECURITY_POLICY_REPORT_ONLY,
                    value,
                );
            }
        }
    }
    if is_options
        && headers
            .get(axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS)
            .and_then(|v| v.to_str().ok())
            == Some("*")
    {
        headers.insert(
            axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("*, Authorization"),
        );
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Router};
    use tower::ServiceExt as _;

    #[test]
    fn request_id_validation_rejects_injection() {
        assert!(valid_request_id("550e8400-e29b-41d4-a716-446655440000"));
        assert!(valid_request_id("req_123.abc:def"));
        assert!(!valid_request_id(""));
        assert!(!valid_request_id("has space"));
        assert!(!valid_request_id("a\"b"));
        assert!(!valid_request_id("a\\b"));
        assert!(!valid_request_id("line\nbreak"));
        assert!(!valid_request_id(&"x".repeat(129)));
        assert!(valid_request_id(&"x".repeat(128)));
    }

    #[test]
    fn access_log_modes() {
        assert_eq!(AccessLog::parse(None), AccessLog::Failures);
        assert_eq!(AccessLog::parse(Some("1")), AccessLog::All);
        assert_eq!(AccessLog::parse(Some("off")), AccessLog::Off);
        assert_eq!(AccessLog::parse(Some("banana")), AccessLog::Failures);
        assert!(AccessLog::Failures.should_log(StatusCode::UNAUTHORIZED));
        assert!(!AccessLog::Failures.should_log(StatusCode::OK));
        assert!(AccessLog::All.should_log(StatusCode::OK));
        assert!(!AccessLog::Off.should_log(StatusCode::INTERNAL_SERVER_ERROR));
    }

    #[test]
    fn access_log_line_is_structured_and_redacted() {
        let line = format_access_log(
            "req-1",
            "POST",
            "/v1/chat/completions",
            StatusCode::BAD_GATEWAY,
            42,
        );
        assert_eq!(
            line,
            "openproxy-server: request_id=req-1 method=POST \
             path=/v1/chat/completions status=502 duration_ms=42"
        );
        // A token riding in a path segment never reaches stderr.
        let line = format_access_log(
            "req-2",
            "GET",
            "/api/oauth/callback/sk-abcdefgh12345678",
            StatusCode::OK,
            1,
        );
        assert!(!line.contains("sk-abcdefgh"), "{line}");
        assert!(line.contains("[redacted]"), "{line}");
    }

    fn test_app() -> Router {
        Router::new()
            .route(
                "/echo-id",
                get(|req: Request| async move {
                    let from_ext = req
                        .extensions()
                        .get::<RequestId>()
                        .map(|r| r.0.clone())
                        .unwrap_or_default();
                    let from_header = req
                        .headers()
                        .get(REQUEST_ID_HEADER)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_string();
                    format!("{from_ext}|{from_header}")
                }),
            )
            .route("/fail", get(|| async { StatusCode::UNAUTHORIZED }))
            .layer(axum::middleware::from_fn(request_id_middleware))
    }

    async fn call(app: Router, uri: &str, inbound: Option<&str>) -> (StatusCode, String, String) {
        let mut builder = axum::http::Request::builder().uri(uri);
        if let Some(id) = inbound {
            builder = builder.header(REQUEST_ID_HEADER, id);
        }
        let resp = app
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let echoed = resp
            .headers()
            .get(REQUEST_ID_HEADER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, echoed, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn inbound_id_is_honored_echoed_and_visible_downstream() {
        let (status, echoed, body) = call(test_app(), "/echo-id", Some("client-req-42")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(echoed, "client-req-42");
        assert_eq!(body, "client-req-42|client-req-42");
    }

    #[tokio::test]
    async fn missing_or_invalid_id_is_generated() {
        for inbound in [None, Some("has space"), Some("")] {
            let (_, echoed, body) = call(test_app(), "/echo-id", inbound).await;
            assert!(valid_request_id(&echoed), "echoed={echoed:?}");
            assert_eq!(echoed.len(), 36, "uuid v4 shape: {echoed}");
            assert_eq!(body, format!("{echoed}|{echoed}"));
        }
    }

    #[tokio::test]
    async fn error_and_404_responses_carry_request_id() {
        let (status, echoed, _) = call(test_app(), "/fail", Some("req-err")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(echoed, "req-err");
        // Unmatched route: axum's bare 404 still gets the header.
        let (status, echoed, _) = call(test_app(), "/nope", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(valid_request_id(&echoed));
    }

    #[tokio::test]
    async fn real_router_guard_rejection_carries_request_id() {
        // The layer wraps the dashboard guard in the real
        // router: an unauthenticated /api/* call is rejected
        // by the guard, and the 401 still echoes the id.
        let app = crate::build_router_with_state(None, None);
        let (status, echoed, body) = call(app, "/api/settings", Some("guard-req-1")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(echoed, "guard-req-1");
        assert!(body.contains("Unauthorized"), "{body}");
    }

    #[test]
    fn csp_report_only_policy_shape() {
        // Parse into directive -> sources and pin the shape the
        // rollout doc promises: tight everywhere except the
        // documented inline/https allowances, and nothing that
        // would make a future enforcing flip silently unsafe
        // (wildcards, unsafe-eval, a report endpoint we do not
        // operate).
        let directives: std::collections::HashMap<&str, Vec<&str>> = CSP_REPORT_ONLY_POLICY
            .split(';')
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(|d| {
                let mut parts = d.split_whitespace();
                (parts.next().unwrap(), parts.collect())
            })
            .collect();
        assert_eq!(directives["default-src"], ["'self'"]);
        assert_eq!(directives["script-src"], ["'self'", "'unsafe-inline'"]);
        assert_eq!(directives["style-src"], ["'self'", "'unsafe-inline'"]);
        assert_eq!(
            directives["connect-src"],
            ["'self'", "https://raw.githubusercontent.com"]
        );
        assert_eq!(directives["worker-src"], ["'self'", "blob:"]);
        assert_eq!(directives["frame-src"], ["'self'"]);
        assert_eq!(directives["frame-ancestors"], ["'self'"]);
        assert_eq!(directives["object-src"], ["'none'"]);
        assert_eq!(directives["base-uri"], ["'self'"]);
        assert_eq!(directives["form-action"], ["'self'"]);
        for (name, sources) in &directives {
            for source in sources {
                assert_ne!(*source, "*", "{name} must not wildcard");
                assert_ne!(*source, "'unsafe-eval'", "{name}");
                assert!(
                    !source.starts_with("http://"),
                    "{name} allows cleartext {source}"
                );
            }
        }
        // No report endpoint exists; do not advertise one.
        assert!(!directives.contains_key("report-uri"));
        assert!(!directives.contains_key("report-to"));
        // Header-safe: a valid static header value, one line.
        assert!(HeaderValue::from_static(CSP_REPORT_ONLY_POLICY)
            .to_str()
            .is_ok());
    }

    #[tokio::test]
    async fn csp_report_only_on_html_only_and_upstream_wins() {
        let app = Router::new()
            .route(
                "/page",
                get(|| async {
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                        "<html></html>",
                    )
                }),
            )
            .route(
                "/upstream-page",
                get(|| async {
                    (
                        [
                            (axum::http::header::CONTENT_TYPE, "text/html"),
                            (
                                axum::http::header::CONTENT_SECURITY_POLICY_REPORT_ONLY,
                                "default-src 'none'",
                            ),
                        ],
                        "<html></html>",
                    )
                }),
            )
            .route("/api", get(|| async { axum::Json(serde_json::json!({})) }))
            .layer(axum::middleware::from_fn_with_state(
                Arc::new(Vec::new()),
                security_headers_middleware,
            ));
        let get_headers = |uri: &'static str| {
            let app = app.clone();
            async move {
                app.oneshot(
                    axum::http::Request::builder()
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .headers()
                .clone()
            }
        };
        let headers = get_headers("/page").await;
        assert_eq!(
            headers
                .get(axum::http::header::CONTENT_SECURITY_POLICY_REPORT_ONLY)
                .and_then(|v| v.to_str().ok()),
            Some(CSP_REPORT_ONLY_POLICY)
        );
        // Report-only only: no enforcing header is emitted.
        assert!(headers
            .get(axum::http::header::CONTENT_SECURITY_POLICY)
            .is_none());
        // An upstream/handler policy is never overwritten.
        let headers = get_headers("/upstream-page").await;
        assert_eq!(
            headers
                .get(axum::http::header::CONTENT_SECURITY_POLICY_REPORT_ONLY)
                .and_then(|v| v.to_str().ok()),
            Some("default-src 'none'")
        );
        // API JSON carries no CSP of either kind.
        let headers = get_headers("/api").await;
        assert!(headers
            .get(axum::http::header::CONTENT_SECURITY_POLICY_REPORT_ONLY)
            .is_none());
        assert!(headers
            .get(axum::http::header::CONTENT_SECURITY_POLICY)
            .is_none());
    }

    #[test]
    fn csp_inline_script_hashes_match_known_vectors() {
        // Independently computed SHA-256/base64 vectors: the
        // hash is over the exact script text, nothing else.
        assert_eq!(
            csp_inline_script_hashes(b"<script>alert(1)</script>").unwrap(),
            ["'sha256-bhHHL3z2vDgxUt0W3dWQOrprscmda2Y5pLsLg4GF+pI='"]
        );
        assert_eq!(
            csp_inline_script_hashes(b"<script></script>").unwrap(),
            ["'sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU='"]
        );
        // Whitespace inside the element is part of the text.
        assert_eq!(
            csp_inline_script_hashes(b"<script>console.log(\"hi\")\n</script>").unwrap(),
            ["'sha256-jo7h/rwU2GFOH4v2OEo2Qd4wF/pDrQYA1kPSkbFKQrE='"]
        );
        // CR/CRLF normalize to LF before hashing, as the HTML
        // parser normalizes the input stream: both spellings
        // hash as "a\nb".
        for html in [
            &b"<script>a\r\nb</script>"[..],
            b"<script>a\rb</script>",
            b"<script>a\nb</script>",
        ] {
            assert_eq!(
                csp_inline_script_hashes(html).unwrap(),
                ["'sha256-fhj3NzEbLcOy8mndeDlrA1HxT7Zu+oefdoyyMYGIPHg='"],
                "{html:?}"
            );
        }
        // Duplicates collapse; output is sorted/deterministic.
        let hashes =
            csp_inline_script_hashes(b"<script>alert(1)</script><script>alert(1)</script>")
                .unwrap();
        assert_eq!(hashes.len(), 1);
        // No inline scripts: empty inventory, not abstention.
        assert_eq!(
            csp_inline_script_hashes(b"<html><body>hi</body></html>").unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn csp_inline_script_hashes_classifies_scripts() {
        let hash_of = |html: &[u8]| csp_inline_script_hashes(html).unwrap().len();
        // Executable / governed types are hashed.
        for html in [
            &b"<script>alert(1)</script>"[..],
            b"<script type=\"module\">alert(1)</script>",
            b"<script type=\"importmap\">{}</script>",
            b"<script type=\"speculationrules\">{}</script>",
            b"<script type=\"text/javascript\">alert(1)</script>",
            b"<script type='TEXT/JAVASCRIPT; charset=utf-8'>alert(1)</script>",
            b"<SCRIPT>alert(1)</SCRIPT>",
            b"<script async>alert(1)</script>",
            // HTML has no self-closing script element.
            b"<script/>alert(1)</script>",
        ] {
            assert_eq!(hash_of(html), 1, "{html:?}");
        }
        // External scripts and data blocks are not hashed:
        // 'self' covers the former, the latter never execute.
        for html in [
            &b"<script src=\"/_astro/app.js\"></script>"[..],
            b"<script src=\"/_astro/app.js\">alert(1)</script>",
            b"<script type=\"application/json\">{\"a\":1}</script>",
            b"<script type=\"text/plain\">alert(1)</script>",
        ] {
            assert_eq!(hash_of(html), 0, "{html:?}");
        }
        // Lookalikes in comments, raw-text elements, and quoted
        // attribute values are text, not scripts.
        for html in [
            &b"<!-- <script>alert(1)</script> --><p>hi</p>"[..],
            b"<style>/* <script>alert(1)</script> */</style>",
            b"<textarea><script>alert(1)</script></textarea>",
            b"<div title=\"<script>alert(1)</script>\">hi</div>",
            b"<p>1 < 2 and <scriptx>alert(1)</scriptx></p>",
        ] {
            assert_eq!(hash_of(html), 0, "{html:?}");
        }
    }

    #[test]
    fn csp_inline_script_hashes_abstains_when_unsure() {
        // None = send phase 1 only; never emit a guessed hash.
        for html in [
            // Unterminated script / comment / quoted attribute.
            &b"<script>alert(1)"[..],
            b"<!-- never closed <script>alert(1)</script>",
            b"<script type=\"module>alert(1)</script>",
            // Script-data double-escape: the browser would not
            // end the element at the first </script>.
            b"<script><!--<script>alert(1)</script>--></script>",
            // NUL / non-UTF-8: the browser hashes decoded text
            // with replacement chars, not these bytes.
            b"<script>a\0b</script>",
            b"<script>\xff\xfe</script>",
        ] {
            assert_eq!(csp_inline_script_hashes(html), None, "{html:?}");
        }
        // Inventory caps: 65 distinct scripts abstain.
        let mut page = String::new();
        for i in 0..=CSP_PHASE2_MAX_DISTINCT_HASHES {
            page.push_str(&format!("<script>alert({i})</script>"));
        }
        assert_eq!(csp_inline_script_hashes(page.as_bytes()), None);
    }

    #[test]
    fn csp_phase2_policy_drops_only_script_unsafe_inline() {
        let hashes = csp_inline_script_hashes(b"<script>alert(1)</script>").unwrap();
        let policy = csp_phase2_report_only_policy(&hashes);
        assert!(
            policy.contains(
                "script-src 'self' 'sha256-bhHHL3z2vDgxUt0W3dWQOrprscmda2Y5pLsLg4GF+pI='"
            ),
            "{policy}"
        );
        // style-src keeps 'unsafe-inline' (React/Monaco runtime
        // styles); script-src must not.
        let directives: std::collections::HashMap<&str, Vec<&str>> = policy
            .split(';')
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(|d| {
                let mut parts = d.split_whitespace();
                (parts.next().unwrap(), parts.collect())
            })
            .collect();
        assert!(!directives["script-src"].contains(&"'unsafe-inline'"));
        assert_eq!(directives["style-src"], ["'self'", "'unsafe-inline'"]);
        // Every other directive is byte-identical to phase 1.
        let phase1: std::collections::HashMap<&str, Vec<&str>> = CSP_REPORT_ONLY_POLICY
            .split(';')
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(|d| {
                let mut parts = d.split_whitespace();
                (parts.next().unwrap(), parts.collect())
            })
            .collect();
        assert_eq!(directives.len(), phase1.len());
        for (name, sources) in &phase1 {
            if *name != "script-src" {
                assert_eq!(&directives[name], sources, "{name}");
            }
        }
        assert!(HeaderValue::from_str(&policy).is_ok());
        // No inline scripts: bare 'self', still no unsafe-inline.
        let policy = csp_phase2_report_only_policy(&[]);
        assert!(policy.contains("script-src 'self';"), "{policy}");
    }

    #[tokio::test]
    async fn csp_phase2_second_report_only_header_on_eligible_html() {
        let page = "<html><head><script>alert(1)</script>\
                    <script src=\"/_astro/app.js\"></script></head></html>";
        let app = Router::new()
            .route(
                "/page",
                get(move || async move {
                    (
                        [
                            (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
                            (
                                axum::http::header::CONTENT_LENGTH,
                                // Leaked &'static str for the test header.
                                &*Box::leak(page.len().to_string().into_boxed_str()),
                            ),
                        ],
                        page,
                    )
                }),
            )
            .route(
                "/encoded",
                get(|| async {
                    (
                        [
                            (axum::http::header::CONTENT_TYPE, "text/html"),
                            (axum::http::header::CONTENT_ENCODING, "gzip"),
                        ],
                        "<script>alert(1)</script>",
                    )
                }),
            )
            .route(
                "/missing",
                get(|| async {
                    (
                        StatusCode::NOT_FOUND,
                        [(axum::http::header::CONTENT_TYPE, "text/html")],
                        "<script>alert(1)</script>",
                    )
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                Arc::new(Vec::new()),
                security_headers_middleware,
            ));
        let call = |uri: &'static str, method: &'static str| {
            let app = app.clone();
            async move {
                let resp = app
                    .oneshot(
                        axum::http::Request::builder()
                            .method(method)
                            .uri(uri)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let headers = resp.headers().clone();
                let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                    .await
                    .unwrap();
                (headers, String::from_utf8_lossy(&bytes).into_owned())
            }
        };
        let ro_values = |headers: &axum::http::HeaderMap| {
            headers
                .get_all(axum::http::header::CONTENT_SECURITY_POLICY_REPORT_ONLY)
                .iter()
                .map(|v| v.to_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };

        // Eligible: phase 1 first, phase 2 second with the hash
        // of the actual inline script, no enforcing header,
        // body and content-length byte-identical.
        let (headers, body) = call("/page", "GET").await;
        let values = ro_values(&headers);
        assert_eq!(values.len(), 2, "{values:?}");
        assert_eq!(values[0], CSP_REPORT_ONLY_POLICY);
        assert!(
            values[1].contains(
                "script-src 'self' 'sha256-bhHHL3z2vDgxUt0W3dWQOrprscmda2Y5pLsLg4GF+pI='"
            ),
            "{}",
            values[1]
        );
        assert!(headers
            .get(axum::http::header::CONTENT_SECURITY_POLICY)
            .is_none());
        assert_eq!(body, page);
        assert_eq!(
            headers
                .get(axum::http::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok()),
            Some(page.len().to_string().as_str())
        );

        // Ineligible responses keep exactly the phase-1 header:
        // HEAD (no body), encoded body, non-200 HTML.
        for (uri, method) in [("/page", "HEAD"), ("/encoded", "GET"), ("/missing", "GET")] {
            let (headers, _) = call(uri, method).await;
            assert_eq!(
                ro_values(&headers),
                [CSP_REPORT_ONLY_POLICY],
                "{uri} {method}"
            );
            assert!(headers
                .get(axum::http::header::CONTENT_SECURITY_POLICY)
                .is_none());
        }
    }

    #[tokio::test]
    async fn error_envelope_redacts_echoed_provider_key() {
        // Upstream error text echoed into our envelope must not
        // hand the provider credential to the client.
        let resp = crate::v1_chat_error(
            StatusCode::UNAUTHORIZED,
            "Incorrect API key provided: sk-proj-abcdefgh12345678",
        );
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let message = body["error"]["message"].as_str().unwrap();
        assert!(!message.contains("sk-proj-"), "{message}");
        assert!(message.contains("[redacted]"), "{message}");
        assert!(body["error"]["type"].is_string(), "{body}");
    }
}
