# CSP report-only rollout

Date: 2026-12-14 (round 36; phase-2 hash preparation added
round 37, full-dist soak sweep round 38, callback
ClientRouter opt-out round 39, same date). Scope: the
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

## Soak sweep (round 38): all 249 pages, violation inventory

`scripts/csp-soak-sweep.mjs` is the repeatable substitute for a
report collector: against a running server it crawls every
built page in `web/dist`, reads the report-only headers actually
served, and statically evaluates what a browser would report
under both policies — inline scripts/handlers/`javascript:`
URLs, subresource loads per directive, referenced-asset and CSS
`url(...)` checks, and a JS-bundle scan for runtime loads
(`eval`/`Function`, absolute fetch/EventSource/WebSocket/Worker/
dynamic-import targets). It exits non-zero on any violation, so
it can gate a release or a web change:

```sh
CSP_SWEEP_PASSWORD=<local instance password> \
  node scripts/csp-soak-sweep.mjs --base http://127.0.0.1:4623
```

Round-38 run (fresh local instance, authenticated): **249/249
pages served 200, each with exactly the two report-only headers
and no enforcing header; 995 inline scripts (5 distinct
hashes), 250 inline styles, 0 inline handlers, 0
`javascript:` URLs, no external subresource loads** (the one
`https:` reference in markup is a GitHub anchor on
`landing.html` — navigation, not CSP-governed), all referenced
assets and CSS references same-origin/`data:`, no `eval`, no
absolute-URL fetch/EventSource/WebSocket/Worker/import in the
98 JS bundles (EventSource targets are the two same-origin SSE
paths; Monaco workers are same-origin `/_astro/*.worker-*.js`).

Findings, classified:

1. **Fixed — phase-2 hashes were per-page, but soft navigation
   clones across pages.** Astro's ClientRouter swaps documents
   without reload and clones + executes inline scripts from the
   destination page that the initial document has not run yet
   (dedup by script text), under the *initial* document's
   policy. `index.html` carries 3 of the 5 dist inline scripts;
   its `/dashboard` link soft-navigates to a page whose island
   loader is the fourth — that clone would report under phase 2
   and, once enforced, would be blocked (hydration break). The
   sweep counted 250 such cross-page gaps (every page missing
   at least the `callback.html`-only script). Fix:
   `csp_dist_inline_script_hashes` computes the dist-wide union
   once at router build and phase 2 unions it with the served
   page's own hashes, so every page's policy covers every
   clonable script. This pins exact first-party script bodies
   already shipped in the dist; it does not widen trust. A dist
   rebuilt under a running server is picked up on restart
   (per-page hashes always come from the served bytes). The
   sweep's `phase2-cross-page` check guards the invariant.
2. **Fixed — raw OAuth callback listeners served HTML with no
   policy.** The IDE (Trae/Windsurf, `oauth_routes.rs`) and
   proxy (Zed/Codex, `oauth_extra_routes.rs`) callback
   listeners write HTTP by hand, bypassing
   `security_headers_middleware`; their result pages (inline
   countdown script + style attributes) were the only HTML we
   serve unstamped. They now emit the same two report-only
   policies via `csp_report_only_header_lines` (phase 2 only on
   200, mirroring middleware eligibility). The MITM proxy
   passthrough is not stamped: it forwards upstream responses
   with their own headers, and its synthetic errors are JSON.
3. **Resolved round 39 — ClientRouter `data:` module
   trick.** After a soft navigation whose destination has an
   unseen inline *module* script, the router inserts
   `<script type="module" src="data:application/javascript,">`
   to flush module execution. `script-src` allows `data:` in
   neither phase, so that insertion would report (both
   policies) and enforcement would block the flush. The only
   page with an inline module script is `callback.html`; it
   now opts out of ClientRouter (`clientRouter={false}` in
   Layout), so navigation to it is a full page load and the
   flush can never fire. `data:` was **not** added to
   `script-src` (that would allow any injected `data:`
   script — a real weakening). The sweep notes this only for
   soft-navigable inline-module pages; a source-pin test
   (`callbackClientRouter.test.ts`) guards the opt-out.
4. **Latent, dispositioned — dead `Function("return this")`
   fallbacks** (2 in the recharts vendor bundle: global-this
   polyfill and Decimal.js). Both are short-circuited where
   `globalThis`/`self` exist, i.e. every supported browser, so
   nothing evaluates and nothing reports. `'unsafe-eval'` stays
   out; the sweep notes these and fails on any other
   `Function(...)`/`eval(`.
5. **Latent, dispositioned — Monaco jsDelivr default string**
   in the Monaco bundle (`@monaco-editor/react` loader default).
   `MonacoEditor.tsx` calls `loader.config({ monaco })` with
   the bundled instance, so the CDN path never loads. If that
   config regresses, the load reports under `script-src
   'self'` — exactly the soak working as intended.
6. **Allowed by design, verified in bundles:** the changelog
   fetch and skills raw URLs are on `raw.githubusercontent.com`
   (the one `connect-src` exception; skills URLs are
   display/copy only, changelog is fetched); the Cloudflare-AI
   media-test sample images on `*.r2.dev` render via `img-src
   https:` and are sent to the provider as URL parameters, not
   fetched by the browser; the Tailscale popup `document.write`
   carries only an inline style attribute (`style-src
   'unsafe-inline'`).
7. **Still unmeasured locally:** headroom dashboard HTML (needs
   headroom running; confinement landed round 37, its external
   loads remain the expected report source), browser-extension
   injection, changelog-markdown embeds, provider media over
   plain `http://` — items 1–4 under "Expected violations"
   above. No browser was driven for this sweep; it is a static
   evaluation of served headers + markup + bundles, so
   runtime-only loads behind user interaction (media tests,
   Monaco mount, changelog modal) are covered by the bundle
   scan and source audit, not by execution.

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
`script-src 'self'` plus `'sha256-<base64>'` sources for the
inline scripts found in the served body by
`csp_inline_script_hashes`, unioned (round 38) with the
dist-wide set from `csp_dist_inline_script_hashes` so
ClientRouter soft-navigation clones are covered — see the
soak sweep section. Every other directive is
byte-identical to phase 1, including
`style-src 'unsafe-inline'`. Example (dashboard `index.html`
in the current build, pre-union; it now also carries the
island-loader and callback hashes):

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
   `scripts/csp-soak-sweep.mjs` clean over all built pages
   (round 38: yes, after the union + raw-listener fixes) plus a
   manual/E2E console pass over the interactive surfaces;
   headroom behavior is known and dispositioned.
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
   header is quiet over the sweep (round 38: quiet statically;
   the ClientRouter `data:`-module insertion remains a
   report-only-only path that must be dispositioned first if
   `callback.html` ever becomes soft-navigable) and decide
   whether phase 1 is enforced first or both flip together.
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
exists), `crates/server/tests/round38_csp_sweep.rs` (dist-wide
hash union on every page, union abstention, raw-callback
header lines), the sweep guard `scripts/csp-soak-sweep.mjs`,
and unit tests in `crates/server/src/observability.rs`
(directive shape, no wildcards/`unsafe-eval`/report endpoint,
upstream policy preserved, known SHA-256 hash vectors,
script classification/abstention, phase-2 eligibility).
