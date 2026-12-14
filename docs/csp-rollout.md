# CSP report-only rollout

Date: 2026-12-14 (round 36; phase-2 hash preparation added
round 37, same date). Scope: the
`Content-Security-Policy-Report-Only` headers emitted by
`security_headers_middleware` (`crates/server/src/observability.rs`,
policy constant `CSP_REPORT_ONLY_POLICY` plus the phase-2
hash policy from `csp_phase2_report_only_policy`), layered
outermost over the whole router in
`build_router_with_state_and_dir` (`crates/server/src/lib.rs`).
**Enforcement is OFF for both policies** — no
`Content-Security-Policy` header is emitted anywhere.

Report-only never blocks a load, so this cannot break the
dashboard; the browser only logs violations to its console. The
policy is sent on `text/html` responses only (dashboard/login/
callback shells, the server-rendered OAuth and Xiaomi MiMo result
pages, the proxied headroom dashboard). API, SSE, media, and
guard-rejection responses carry no CSP: a policy on JSON governs
nothing and would bloat every `/v1` response. An upstream
report-only policy (e.g. headroom's own) is never overwritten
(`or_insert`, same rule as the other security headers).

Since round 37, eligible HTML additionally carries a **second**
report-only header: the phase-2 policy, identical to phase 1
except `script-src` drops `'unsafe-inline'` for `'sha256-…'`
hashes of the inline scripts in the served body. Browsers
evaluate every report-only header independently, so the
stricter policy soaks with zero blocking risk while phase 1
remains the floor. See "Phase 2 (round 37)" below.

## Policy

```text
default-src 'self'; script-src 'self' 'unsafe-inline';
style-src 'self' 'unsafe-inline'; img-src 'self' data: blob: https:;
font-src 'self' data:; connect-src 'self' https://raw.githubusercontent.com;
worker-src 'self' blob:; media-src 'self' data: blob: https:;
frame-src 'self'; frame-ancestors 'self'; object-src 'none';
base-uri 'self'; form-action 'self'
```

## Audit behind each directive

Evidence from the shipped build (`web/dist`, 249 HTML pages) and
`web/src` at round 36:

| Load | Finding | Directive |
|---|---|---|
| Scripts | One same-origin `/_astro/*.js` module per page plus inline scripts: 995 inline `<script>` tags, only **5 distinct bodies** (theme bootstrap, Astro island loaders). No external script hosts. No `eval`/`new Function` in `web/src`. | `script-src 'self' 'unsafe-inline'`, no `'unsafe-eval'` |
| Styles | Same-origin `/_astro/*.css`, 250 inline `<style>` tags (2 distinct bodies), React style props and Monaco inject inline styles at runtime. | `style-src 'self' 'unsafe-inline'` |
| Images | Provider logos are same-origin `/providers/*.png`; media-test results render `data:image/png;base64,…` and `blob:` object URLs, and provider-returned result URLs (`result.data[0].url`) are rendered directly, hence `https:`. Bundled CSS inlines small `data:` images. | `img-src 'self' data: blob: https:` |
| Fonts | Self-hosted woff2 (`material-symbols-outlined.subset.woff2`, Monaco codicon); `data:` kept for bundled icon fonts. | `font-src 'self' data:` |
| Fetch / SSE | All API calls same-origin; SSE via `EventSource("/api/usage/stream")` and `EventSource("/api/translator/console-logs/stream")`. No browser WebSocket client. **One exception:** the changelog modal fetches `https://raw.githubusercontent.com/quangdang46/openproxy/refs/heads/main/CHANGELOG.md` directly (`GITHUB_CONFIG.changelogUrl`, `web/src/shared/constants/config.ts`). | `connect-src 'self' https://raw.githubusercontent.com` |
| Workers | Monaco is bundled locally (not the jsDelivr CDN default; see `web/src/components/MonacoEditor.tsx`): `/_astro/editor.worker-*.js` and `/_astro/json.worker-*.js`. `blob:` covers worker wrappers constructed from blob URLs. The push service worker (`web/public/sw.js`) is same-origin. | `worker-src 'self' blob:` |
| Media | TTS/media-test audio and video results are `blob:`/`data:` or provider `https:` URLs. | `media-src 'self' data: blob: https:` |
| Frames | The only iframe is the headroom dashboard, loaded via the same-origin proxy path `/api/headroom/proxy/dashboard` (`TokenSaverPageClient.tsx`); the direct headroom URL is only an anchor fallback (navigation is not governed by `frame-src`). | `frame-src 'self'` |
| Framing us | Mirrors the existing `X-Frame-Options: SAMEORIGIN` on HTML. | `frame-ancestors 'self'` |
| Objects / base / forms | No `<object>`/`<embed>`, no `<base>`, forms post same-origin (OAuth/SAML flows are redirects and cross-site POSTs *to* us, not form actions *from* our pages). | `object-src 'none'; base-uri 'self'; form-action 'self'` |

Deliberately absent:

- **`report-uri` / `report-to`** — no report endpoint exists, and
  inventing an unauthenticated POST route would expand the
  guard's exact public allow-list (see
  `docs/public-routes-audit.md`) purely for telemetry. During the
  soak, violations surface in the browser console, which is
  where a local-first dashboard's operator already looks. If a
  collector is ever justified, it must be bounded (small body
  cap, rate limit, aggregate by `effective-directive` +
  `blocked-uri` origin), must strip query strings from
  `document-uri` (dashboard URLs can carry `?key=` / OAuth
  codes — the same reason access logs never record queries),
  and needs its own public-route audit entry. `report-uri` is
  deprecated; a collector should use `report-to` +
  `Reporting-Endpoints`.
- **`upgrade-insecure-requests`** — this listener is plain HTTP
  on localhost/LAN by design; tunnels/reverse proxies terminate
  TLS and own HSTS/upgrades.
- **`'unsafe-eval'`** — nothing needs it; a violation report for
  `eval` is a finding, not noise to pre-allow.

## Expected violations during the soak

First-party pages should report **nothing**; the policy was fit
to the audited loads. Expected sources of reports, in rough
order of likelihood:

1. **Headroom dashboard HTML** (`/api/headroom/proxy/dashboard`):
   third-party markup served under our origin. Its inline
   script/style is allowed, but any external font/script/
   connect, `eval`, or `http://` subresource reports. This is
   the main unknown and the main thing the soak measures. If it
   is noisy, options are: accept reports (report-only is
   harmless), have headroom send its own policy (ours then
   yields via `or_insert`), or exclude the proxy path when
   enforcing.
2. **Browser extensions** injecting scripts/styles into the
   dashboard — classic CSP noise, identifiable by
   `blocked-uri` extension schemes.
3. **Changelog markdown** rendered via `marked` +
   `dangerouslySetInnerHTML` (`ChangelogModal.tsx`): `https:`
   images pass, but `http://` images or embedded
   iframes/objects in the markdown would report.
4. **Provider media results over plain `http://`** (image/video
   result URLs): `img-src`/`media-src` allow `https:` only.
5. Anything new a future web change adds (a CDN script, an
   external avatar/logo URL, a direct-to-provider browser
   fetch). That is the point of the soak: it fails loudly in
   the console instead of silently widening the policy.

## Collecting reports (no endpoint)

- **Manual sweep:** open DevTools console, filter on
  `Content Security Policy`, and walk: login, dashboard home,
  usage (SSE), translator (Monaco workers), a media-provider
  test (image + TTS), token-saver with headroom running
  (iframe), changelog modal, an OAuth/MiMo login popup.
- **E2E:** the browser E2E harness already surfaces page console
  errors; CSP report-only violations appear there as console
  messages, so a regression that adds an external load shows up
  without new infrastructure. (Round 36 did not modify E2E;
  wiring an explicit CSP assertion into it is a follow-up.)
- **Reverse proxy operators** who want aggregation today can
  add their own `report-to` collector at the proxy layer
  without code changes here; the policy above is the contract.

## Phase 2 (round 37): inline-script hashes, still report-only

`security_headers_middleware` appends a second
`Content-Security-Policy-Report-Only` header to eligible HTML:
`csp_phase2_report_only_policy` (`crates/server/src/observability.rs`)
replaces `script-src 'self' 'unsafe-inline'` with
`script-src 'self'` plus one `'sha256-<base64>'` source per
inline script found in the served body by
`csp_inline_script_hashes`. Every other directive is
byte-identical to phase 1, including
`style-src 'unsafe-inline'`. Example (dashboard `index.html`
in the current build):

```text
default-src 'self';
script-src 'self' 'sha256-1BvDVWLr3QCC20uHhUDi27eDFVJpk1uMQJGIWKUks2I='
  'sha256-8R2odFDULNca7zFauLJcELa0k6QfOkVnMVjrnwiaZjc='
  'sha256-xKBggZ2csD5Lp4tQr9izOLUTCZc1Nf4gged/rUHQ2+Y=';
style-src 'self' 'unsafe-inline'; …
```

Inventory re-verified round 37 against the shipped build
(249 HTML pages, max page 11,887 bytes): 995 inline `<script>`
tags, **5 distinct bodies** (theme bootstrap, two Astro island
loaders, one larger Astro runtime, one landing-page module),
249 external same-origin module chunks, no inline event
handlers, no `javascript:` URLs. The Rust inventory and an
independent Python scan produce the identical 5 hashes.
Server-rendered pages are covered by the same serve-time pass:
the OAuth/IDE countdown scripts (`oauth_routes.rs`,
`oauth_extra_routes.rs`) and the MiMo takeover script
(`xiaomi_mimo_routes.rs`, body varies with the auto-close
branch) are hashed from the bytes actually served, so their
per-response variation needs no build-time list.

Eligibility and abstention (every miss sends phase 1 only,
body untouched):

- GET, status 200, `text/html`, identity encoding, exact-size
  body ≤ 1 MiB (`CSP_PHASE2_MAX_HTML_BYTES`). Streaming or
  unknown-length bodies are never buffered (same exact-size
  rule as `conditional_json`); HEAD/206/304 are not the full
  document. The body is restored byte-identical, so
  `Content-Length`/validators stay correct.
- An upstream report-only policy (headroom's own) suppresses
  both of ours, preserving the round-36 rule. Headroom HTML
  without its own policy gets hashes of its (rewritten, as
  served) inline scripts; its external loads still report
  under both policies, as in the phase-1 soak.
- The scanner abstains (`None`) rather than guessing on
  unterminated tags/comments/scripts, script-data
  double-escape (`<!-- … <script>` inside a script),
  non-UTF-8/NUL script text, or > 512 inline scripts / > 64
  distinct hashes. External scripts and data blocks
  (`application/json`, …) are skipped; `module`, `importmap`,
  and `speculationrules` are hashed (`script-src` governs
  them); `<script>` lookalikes in comments, raw-text elements
  (`<style>`, `<textarea>`, …), and quoted attribute values
  are ignored. Hash input is the exact script text with
  CR/CRLF normalized to LF, matching the HTML parser.
  Entity-encoded attribute values (`type="text&#x2f;javascript"`)
  are not decoded — such a script would be *reported* by the
  soak, not silently allowed.
- Cost: one SHA-256 per inline script (≤ ~5 KiB each in the
  audited build) per HTML response; no cache.

What phase 2 newly reports (expected soak signal): inline
event handlers and `javascript:` URLs (none in the audited
build), runtime-injected inline scripts (e.g. a future
`dangerouslySetInnerHTML` script tag or a Monaco-injected
script — none known today), and any inline script the scanner
abstained on or missed. A quiet phase-2 header over the
manual sweep is the exit criterion for dropping
`'unsafe-inline'` when enforcing.

## Rollout path to enforcing

1. **Soak (this round):** report-only as above. Exit criteria:
   a manual sweep (or E2E console capture) over the pages above
   shows no first-party violations; headroom behavior is known
   and dispositioned.
2. **Enforce as-is:** rename the emitted header to
   `Content-Security-Policy` in `security_headers_middleware`
   (one-line change; keep the constant name/policy). This buys
   real protection against external script/connect/object
   injection and clickjacking, but `'unsafe-inline'` in
   `script-src` still allows injected inline script — it is a
   floor, not the goal. Decide the headroom question first
   (its page would then actually be constrained).
3. **Tighten `script-src` (phase 2):** drop `'unsafe-inline'`.
   Preparation landed in round 37 (next section): serve-time
   `'sha256-…'` hashes in a second report-only header. The
   alternatives considered were (a) build-time hashes injected
   into the policy — brittle if the server serves a `web/dist`
   built separately from the binary, and wrong for the
   server-rendered OAuth/MiMo pages whose script bodies are
   interpolated per response; (b) per-response nonces, which
   require rewriting static HTML in the serving path and
   stamping the nonce into Astro's inline tags; (c) moving the
   theme/bootstrap scripts to external files in `web/` (theme
   script must run pre-paint to avoid FOUC, so this needs
   care). Serve-time hashing needs no web-build coupling and
   hashes exactly the bytes served. Flip when the phase-2
   header is quiet over the manual sweep (and decide whether
   phase 1 is enforced first or both flip together).
   `style-src 'unsafe-inline'` is harder (React style props,
   Monaco) and lower value; `style-src-attr`/`style-src-elem`
   splitting can be evaluated then.
4. **Optional:** `require-trusted-types-for 'script'` once the
   `dangerouslySetInnerHTML` surface (changelog) is audited;
   a report collector per the bounds above if console-only
   collection proves insufficient.

Tests: `crates/server/tests/round36_csp.rs` (header on HTML,
absent on API/guard/`/v1`, policy admits the audited loads),
`crates/server/tests/round37_csp_hashes.rs` (phase-2 header
alongside phase 1 with the hash of the actual inline script,
absent on API/guard, no enforcing header, body byte-identical,
plus a `web/dist` inventory check that runs when a build
exists), and unit tests in `crates/server/src/observability.rs`
(directive shape, no wildcards/`unsafe-eval`/report endpoint,
upstream policy preserved, known SHA-256 hash vectors,
script classification/abstention, phase-2 eligibility).
