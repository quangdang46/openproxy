# Headroom third-party HTML isolation

Date: 2026-12-14 (round 37). Scope: the headroom dashboard HTML
served through the same-origin reverse proxy and embedded in the
token-saver page. This evaluates isolation options, records the
minimal safe step implemented this round, and specifies the
deferred full-isolation designs. Companion: `docs/csp-rollout.md`
(first-party report-only CSP; its headroom item is dispositioned
here).

## How headroom content is served/embedded today

- **Proxy:** `headroom_proxy` (`crates/server/src/missing_api_routes.rs`),
  any-method `/api/headroom/proxy/{*path}` → `settings.headroomUrl`
  (else `HEADROOM_URL` env, else `http://localhost:8787`). The
  target may be a loopback process OpenProxy spawned, a Docker
  sidecar (`http://headroom:8787`), or any configured http(s)
  URL — i.e. the HTML is third-party, and in the external case
  not even local. Hop-by-hop headers are stripped;
  cookie/authorization were already stripped for non-loopback
  targets. For `dashboard` + `text/html`, the page's
  `fetch('/stats|/health|/stats-history|/transformations/feed')`
  calls are rewritten to `/api/headroom/proxy/...` — the only
  evidence available locally about the dashboard's network
  surface (no headroom binary in this environment; its exact
  subresource loads are unverified).
- **Auth:** the proxy path is not on the guard's public
  allow-list (`crates/server/src/guard.rs` step 4), so it
  requires dashboard auth (JWT cookie `auth_token`, HttpOnly,
  SameSite=Lax, Path=/ — or `requireLogin=false`).
- **Embedding:** `web/src/components/TokenSaverPageClient.tsx`
  renders, while headroom is running, an
  `<iframe src="/api/headroom/proxy/dashboard"
  sandbox="allow-scripts allow-same-origin allow-forms">` plus
  two anchors: "Open Headroom Dashboard" (same proxied path,
  `target="_blank"` — top-level, no iframe sandbox at all) and
  "Direct" (the headroom origin itself, bypassing the proxy).
- **Edge headers:** `security_headers_middleware`
  (`crates/server/src/observability.rs`) adds nosniff /
  referrer-policy everywhere and `X-Frame-Options: SAMEORIGIN`
  + the first-party CSP **report-only** policy on HTML, all
  `or_insert` — an upstream value forwarded by the proxy wins.

## The problem

`allow-scripts` + `allow-same-origin` on same-origin content is
the documented no-isolation combination: the framed script runs
with full OpenProxy origin privileges. It can read the parent
DOM, remove its own `sandbox` attribute, and call any `/api/*`
endpoint with the user's auth cookie (HttpOnly stops reading
the JWT, not using it). The top-level "Open" link has the same
privileges with no sandbox at all. A compromised or malicious
headroom (or external sidecar) therefore has dashboard-admin
equivalent access: settings, provider connections/keys
surfaces, etc. Two adjacent leaks existed in the proxy itself:
for loopback targets the browser's `auth_token` cookie (and any
`x-9r-*` internal header) was forwarded to the headroom
process, and upstream `Set-Cookie` was forwarded to the
browser, landing cookies on the OpenProxy origin (cookie
tossing / session fixation, e.g. overwriting `auth_token`).

## Options evaluated

### 1. Sandboxed iframe without `allow-same-origin` (opaque origin)

The standard fix for the embed: `sandbox="allow-scripts
allow-forms"` gives the frame an opaque origin — no parent DOM,
no storage, no same-origin fetch. **But it breaks the
dashboard's data fetches today:** from an opaque origin,
`fetch('/api/headroom/proxy/stats')` is cross-origin (CORS: the
proxy sends no `Access-Control-Allow-Origin`) and the auth
cookie is withheld (default credentials mode is same-origin),
so the guard returns 401 in the default `requireLogin` config.
It also does nothing for the top-level "Open" link. Needs one
of the fetch-auth designs in option 4. Deferred, not rejected.

### 2. CSP `sandbox` directive on the proxied HTML

`Content-Security-Policy: sandbox allow-scripts allow-forms`
forces an opaque origin even top-level and intersects with the
iframe attribute (the more restrictive combination wins), so
it covers both embed and "Open" link with one header. Same
fetch breakage as option 1, same prerequisite. This is the
right delivery mechanism once fetch auth is solved, because it
cannot be removed by the framed script and does not depend on
the embedding page remembering the attribute.

### 3. Separate origin (second listener/port or subdomain)

Serve only the proxy subtree from a different origin; the
script then cannot touch the parent DOM and cross-origin
fetches to `/api/*` fail CORS (no ACAO there), while its
relative stats fetches stay same-origin to the proxy origin
(cookies ignore port, so a same-host different-port origin
still receives `auth_token` — the guard must therefore expose
*only* the proxy routes on that listener). Real isolation, but
a large change: port allocation/conflicts, iframe `src` becomes
an absolute cross-origin URL (first-party `frame-src 'self'`
must widen), tunnel/reverse-proxy deployments must expose the
second origin or the embed breaks, and the E2E headroom checks
mock `**/api/headroom/proxy/**` and assert that exact iframe
`src`. Not feasible to verify locally without a live headroom
and deployment matrix. Deferred.

### 4. Opaque origin + scoped fetch capability (option 1/2 enabler)

Make the dashboard's four known data calls work from an opaque
origin without reopening `/api/*`:

- When serving dashboard HTML to an authenticated user, mint a
  short-lived HMAC token (key: the existing JWT secret,
  `load_jwt_secret` in `crates/core/src/lib_auth.rs`) scoped to
  `GET /api/headroom/proxy/{stats,health,stats-history,
  transformations/feed}` with a minutes-scale expiry, and
  rewrite those fetch URLs to carry it (query param; access
  logs never record query strings). The guard accepts the
  token for exactly those method+path pairs; the proxy adds
  `Access-Control-Allow-Origin: *` (non-credentialed) on those
  responses so the opaque-origin fetch can read them.
- Rejected variant: `Access-Control-Allow-Origin: null` +
  `Allow-Credentials: true` with `credentials:'include'`
  rewrites. Any website can produce an `Origin: null` context
  (sandboxed iframe), so that would let any site read headroom
  stats with a visitor's cookies. The scoped token is only
  ever handed to the already-authenticated dashboard page.
- Risks/unknowns: fetch patterns beyond the four rewritten
  literals (template literals, relative URLs, `EventSource`,
  POSTs from dashboard controls) are unverified without a live
  headroom; a missed pattern breaks under opaque origin. This
  needs a live-headroom verification round before flipping.

### 5. Sanitization (strip scripts/handlers from proxied HTML)

Rejected: the dashboard is a JS-driven stats page (its data
arrives via the rewritten fetches); stripping script breaks it
entirely, and a hand-rolled HTML sanitizer for arbitrary
third-party markup is a larger risk surface than the CSP
confinement below.

### 6. Enforcing CSP confinement on proxied HTML (implemented)

Keep the origin (so fetches keep working) but confine the
page's network surface by policy: `connect-src`/`form-action`
restricted by path-prefix source to `/api/headroom/proxy/`,
subresources same-origin/`data:`/`blob:` only, no
frames/workers/objects/base. Fully effective for the top-level
"Open" view (no parent to abuse; the script cannot fetch
`/api/*` or exfiltrate to an external origin — sendBeacon is
governed by `connect-src`, form posts by `form-action`, img/
script/font beacons by the subresource directives). Partial
for the iframe while `allow-same-origin` remains: a framed
script can still reach the parent DOM and act through it. That
residual is exactly what options 1/2+4 close.

## Implemented this round (minimal safe step)

In `headroom_proxy` (`crates/server/src/missing_api_routes.rs`):

- **Enforcing CSP on all proxied HTML** (`HEADROOM_HTML_CSP`),
  overriding any upstream CSP; report-only slot pinned to the
  same policy so the first-party report-only policy is not
  layered onto third-party markup; `X-Frame-Options:
  SAMEORIGIN` overrides any upstream value.
  Policy: `default-src 'none'; script-src 'self'
  'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src
  'self' data: blob:; font-src 'self' data:; media-src 'self'
  data: blob:; connect-src /api/headroom/proxy/; form-action
  /api/headroom/proxy/; frame-src 'none'; worker-src 'none';
  object-src 'none'; base-uri 'none'; frame-ancestors 'self'`.
  Inline script/style remain allowed (single-file dashboard);
  external subresources (CDN script/font/img) would now be
  blocked — unverified against a live headroom, and the known
  failure mode is graceful (missing font/icon) except for a
  hypothetical CDN script, which the report-only soak in
  `docs/csp-rollout.md` was designed to reveal; if a live
  check shows one, widen that single directive deliberately
  rather than dropping the policy.
- **`Set-Cookie` dropped from every proxied response** (cookie
  tossing onto the OpenProxy origin closed; headroom needs no
  cookie on our origin).
- **OpenProxy's own cookies never forwarded upstream**
  (`auth_token`, `oidc_state`, `oidc_nonce`,
  `oidc_code_verifier`, `9r_mimo_login` filtered from the
  `Cookie` header; other cookies pass), and internal `x-9r-*`
  headers (CLI token, peer stamps) are stripped for all
  targets. Same rule the MiMo proxy already follows
  (`xiaomi_mimo_routes.rs`: never forward the cookie header
  upstream, it would leak `auth_token`).

In `TokenSaverPageClient.tsx`: iframe gains
`referrerPolicy="no-referrer"` and a comment recording why
`allow-same-origin` is retained for now. Sandbox tokens are
otherwise unchanged, so the E2E headroom checks (mocked proxy
HTML, iframe `src` assertion) are unaffected.

Tests: unit tests in `missing_api_routes.rs` (cookie filter,
CSP directive shape, header isolation) and
`crates/server/tests/round37_headroom_isolation.rs` (mock
loopback upstream with hostile CSP/XFO/Set-Cookie: confinement
headers pinned, cookie tossing closed, JWT/CLI token not
forwarded, fetch rewrites and stats JSON unchanged).

## Deferred / residual risk

1. **Iframe parent-DOM access** while `allow-same-origin`
   remains (option 6 residual). Close via option 2+4 (CSP
   `sandbox` header + scoped fetch token + drop
   `allow-same-origin` from the iframe) after a live-headroom
   round verifies the dashboard's full fetch/subresource
   surface; or option 3 if a second origin is ever acceptable
   deployment-wise.
2. **Upstream `Location` redirects** are forwarded as-is; a
   proxied 302 can navigate the frame/top-level elsewhere.
   Rewriting absolute headroom-origin locations into proxy
   space is a correctness improvement to evaluate with the
   live check (relative locations already resolve inside the
   proxy subtree).
3. **"Direct" anchor** opens the headroom origin top-level —
   that is the user's own configured service on its own
   origin, outside OpenProxy's origin boundary; no change.
4. Authorization header forwarding to loopback targets is
   retained (a headroom deployment may require its own bearer
   auth set by its dashboard script); non-loopback already
   strips it.
