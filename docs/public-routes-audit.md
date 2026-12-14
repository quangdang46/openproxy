# Public-route audit

Date: 2026-12-13. Scope: every route reachable without dashboard
authentication through the main HTTP listener, i.e. the guard
middleware in `crates/server/src/guard.rs` (`dashboard_guard`, layered
over the whole router in `build_router_with_state_and_dir`,
`crates/server/src/lib.rs`). Sidecar listeners spawned only from
authenticated dashboard actions (MITM proxy, OAuth callback proxies,
browser/MCP helpers) are not guard routes and are out of scope.
Follow-up to the round-24 critical fix (SSO config-test endpoints
reachable unauthenticated under a public prefix).

## How classification works

In order (`dashboard_guard`):

1. `skip_guard` — static assets / health probe, bypasses the guard.
2. `LOCAL_ONLY_PATHS` (`crates/core/src/lib_auth.rs`) — CLI token or
   local + authenticated, else 403. (Spawn-capable / host-secret
   routes: MCP, tunnel enable/disable/install, headroom
   start/stop/proxy, cowork/antigravity settings, auto-import/lease,
   reset-password.)
3. `ALWAYS_PROTECTED` — CLI token or valid JWT regardless of
   `requireLogin`, else 401. (`/api/shutdown`,
   `/api/settings/database`, `/api/version/shutdown`,
   `/api/version/update`, auto-import/lease routes.)
4. Public LLM prefixes — local, CLI token, or a valid API key, else
   401; inference routes additionally enforce
   `settings.requireApiKey` even for local callers.
5. `/api/*` deny-by-default — exact public allow-list
   (`PUBLIC_API_ROUTES`, below), else CLI token or authenticated
   (JWT, or operator-set `requireLogin=false`), else 401. Unknown
   `/api/*` is 401, not 404.
6. `/dashboard…` pages — redirect to `/login` unless authenticated
   (or `requireLogin=false`); tunnel/tailscale hosts are blocked
   unless `tunnelDashboardAccess` is on.
7. Everything else — static web dist / SPA shell only (below).

"Remote" below means a non-loopback caller (or any caller behind the
tunnel/proxy): the guard's locality check is socket-peer based, with
`x-9r-via-proxy` presence forcing non-local.

## A. Unauthenticated `/api/*` routes (exact allow-list)

14 paths, 15 method+path pairs (`HEAD` implied by `GET`). This is
the complete list; anything else under `/api/` requires auth.

| Route | Method | Justification | Exposure / side effect | Test |
|---|---|---|---|---|
| `/api/health` | GET, OPTIONS | Liveness probe for supervisors / CORS preflight | `{"ok":true}` only | guard `intended_public_routes_reachable_remotely_without_auth` |
| `/api/init` | GET | Bootstrap marker the shell polls | Plain text `Initialized` | guard (same) |
| `/api/locale` | POST | Language picker must work pre-login | Sets caller's own `locale` cookie; value validated against supported-locale table | guard (same); smoke `locale_post_sets_cookie_and_rejects_unsupported` |
| `/api/auth/login` | POST | The credential check itself | Login limiter (lockout), tunnel-dashboard gate, default-password remote block inside handler | smoke `guard_blocks_unauthenticated_and_allows_local_login_flow`; allow-list unit test |
| `/api/auth/logout` | POST | Must clear cookies even with an expired session | Epoch revoke is gated on presenting a currently-valid session; unauthenticated call is a no-op success | guard (same); auth_routes logout tests |
| `/api/auth/status` | GET | Login page needs auth mode + SSO buttons before login | `requireLogin`, `authMode`, SSO configured flags + operator-chosen labels, `hasPassword`, own-session identity (null/false pre-auth; no email/name leak) | guard (same, incl. null identity) |
| `/api/auth/oidc/login` | GET | SSO start must be reachable pre-auth | Discovery fetch to the **operator-configured** issuer only; sets state/nonce/PKCE cookies, redirects to IdP | guard (same, unconfigured → `/login?error=…`) |
| `/api/auth/oidc/callback` | GET | IdP redirect target | State/nonce/verifier cookie check, code exchange with stored secret to the configured issuer's discovered token endpoint, ID-token verification; no caller-supplied URL | guard (same); auth round-3 tests |
| `/api/auth/saml/start` | GET | SSO start must be reachable pre-auth | Signed AuthnRequest redirect to the **operator-configured** IdP entry point | guard (same) |
| `/api/auth/saml/acs` | POST | IdP assertion consumer | Login limiter, `InResponseTo` vs `saml_state` cookie, XML-DSig validation against configured IdP cert; session minted only on verified assertion | allow-list unit test; auth round-3 tests |
| `/api/auth/saml/metadata` | GET | IdPs fetch SP metadata to configure trust | SP entityID, ACS URL, SP **public** cert (public by SAML design) | allow-list unit test; `missing_api_routes` metadata test |
| `/api/version` | GET | Update banner, incl. on login page | Current/latest version + `hasUpdate`; no download URL. Triggers the update check against the operator-configured feed (stale-while-revalidate, success cached 1h, failure negative-cached 5m, single-flight background refresh; R2 closed round 26, SWR round 28) | allow-list unit test; smoke guard test |
| `/api/settings/require-login` | GET | Shell must know whether to show login | `requireLogin`, `tunnelDashboardAccess` only (R1 closed round 26; tunnel URLs only on authenticated `/api/tunnel/status`) | guard (same); smoke `init_require_login_locale_public_contracts` |
| `/api/catalog` | GET | Web catalog store auto-loads on module import, pre-login pages included | Static provider/model metadata snapshot; no credentials, no per-user data | guard (same) |

Explicitly **not** public (regression-pinned): `POST
/api/auth/oidc/test`, `POST /api/auth/saml/test` (dashboard settings
tools: caller-supplied issuer fetch + stored-secret fallback — the
round-24 critical), `GET|POST /api/version/update`, `POST
/api/version/shutdown`, `POST /api/shutdown`, `GET
/api/settings/database`, password change/reset, keys, providers,
db-backups, OAuth authorize/exchange, usage, translator, and every
subpath / wrong-method / trailing-slash variant of the table above.

## B. Guard-skipped static routes

`skip_guard` in `guard.rs`: exact `/health` (GET/OPTIONS handler,
same body as `/api/health`), `/favicon.svg`, `/globe.svg`, `/sw.js`,
and prefixes `/_astro/`, `/assets/`, `/i18n/`, `/icons/`,
`/providers/` (hashed JS/CSS, locale JSON, provider logos from the
built web dist). Justification: the login page itself needs these
assets. The static resolver (`resolve_web_dist_file`) rejects `..`,
encoded separators, and NUL, and only serves files inside the dist
dir; traversal spellings such as `/providers/../api/settings` never
reach an API handler (pinned in guard tests). A path merely ending
in `.js`/`.css` is not skipped (`/api/settings.js` stays guarded).

## C. Public pages (static shell fallthrough)

Non-`/api`, non-`/dashboard` paths serve the built Astro shell:
`/`, `/login`, `/landing`, `/callback` (OAuth popup callback page;
reads its own query params in JS), and the SPA fallback for unknown
extensionless paths. No API data is embedded; all data loads go
through the guarded `/api/*` routes. `/dashboard…` (including
`/dashboard.html`) is gated per step 6 above. The Xiaomi MiMo login
proxy middleware also sits on this surface (`/__mimo_login/…` and
account-proxy paths) but only acts with a dashboard-authenticated
session + login-session cookie; unauthenticated requests fall
through to the shell.

## D. Public LLM API (API-key auth, not unauthenticated remotely)

Prefixes (`PUBLIC_PREFIXES`): `/v1`, `/v1beta`, `/api/v1`,
`/api/v1beta`, `/codex`, `/responses`, plus the `/systemone` alias
(handler re-checks locality/key itself). Remote callers need a valid
API key at the guard (401 `API key required for remote API access`
otherwise; `OPTIONS` preflight excepted — see R5); loopback callers pass without a key
unless `settings.requireApiKey` is on, which the guard enforces on
inference routes even locally. Concrete routes:

| Routes | Methods | Notes |
|---|---|---|
| `/v1/chat/completions`, `/v1/messages`, `/v1/responses`, `/v1/responses/compact`, `/v1/api/chat` | POST (+OPTIONS) | Chat-family inference; `requireApiKey` + missing-model checks in guard |
| `/v1/embeddings`, `/v1/images/generations`, `/v1/audio/speech`, `/v1/systemone`, `/v1/search`, `/v1/web/fetch` | POST + OPTIONS | Inference; same key enforcement (OPTIONS = CORS headers only) |
| `/v1/audio/transcriptions` | POST + OPTIONS | Multipart STT; key checked before body |
| `/v1/videos/generations`, `/v1/videos/edits`, `/v1/videos/extensions` | POST + OPTIONS | Key checked before body |
| `/v1/videos/{id}` | GET + OPTIONS | Key enforced |
| `/v1/messages/count_tokens` | POST + OPTIONS | No oracle `requireApiKey` check; remote still needs a key at the guard |
| `/v1/models`, `/v1/models/info`, `/v1/models/{*path}` | GET + OPTIONS | Model list/info; per-key filtering inside handler |
| `/v1/audio/voices` | GET + OPTIONS | Voice catalog |
| `/v1beta/models` | GET + OPTIONS | Gemini model list |
| `/v1beta/models/{*path}` | POST + OPTIONS | Gemini generate/TTS; key enforced |
| `/v1`, `/v1/v1`, `/v1/v1/{*path}`, `/codex/{*path}`, `/responses`, `/systemone` | any | Rewrite aliases dispatching to the canonical handlers above; same guard classification (systemone self-checks) |

`/api/v1/*` and `/api/v1beta/*` are classified public-LLM (remote
key check + canonical `requireApiKey`/JSON checks run) but have no
registered handler, so they end at the `/api/{*path}` 404 after
passing the guard — a dead prefix kept for oracle classification
parity, not a data exposure (residual R3).

## Findings

### F1 (fixed): public prefixes spilled to every subroute and method

Before this audit, step 5 used the oracle prefix table
(`is_public_api`: exact-or-`prefix/…`, any method). Every current
and *future* handler under `/api/auth/oidc`, `/api/auth/saml`,
`/api/version`, `/api/catalog`, `/api/auth/login`, … was public by
default — the exact mechanism behind the round-24 SSO secret
exfiltration, which had been patched with a two-path special case.
Fix: `PUBLIC_API_ROUTES` exact `(method, path)` allow-list in
`guard.rs`; the SSO-test special case is deleted as subsumed.
Adding a handler under a formerly-public prefix is now
deny-by-default until an allow-list row + audit justification land.
Behavior change: unauthenticated subpath/wrong-method/trailing-slash
spellings of public routes now get 401 instead of reaching the
404/405 handler layer; no legitimate client is affected (the real
routes are unchanged). The core prefix tables remain as the oracle
classification record but no longer decide `/api/*` access.

### Accepted / residual

- **R1 — CLOSED round 26.** `require-login` trimmed to
  `requireLogin` + `tunnelDashboardAccess`; tunnel/tailscale URLs
  remain only on authenticated `/api/tunnel/status`. Contract tests
  assert neither keys nor seeded values appear pre-auth.
- **R2 — CLOSED round 26, SWR round 28.** `/api/version` update
  check: stale-while-revalidate (request never blocks on feed,
  cold call `latestVersion: null`), success cached 1h, failures
  negative-cached 5m keeping stale success, single-flight
  background refresh bounded 4s; response shapes unchanged. Authenticated
  `GET /api/version/update` shares the cache (may report cached
  failure up to 5m after feed recovery); apply path uncached.
- **R3 — dead `/api/v1*` public-LLM prefixes** (see §D). Fail-closed
  (key check, then 404); removing them would change the 401 envelope
  for those spellings. Kept for parity.
- **R4 — config fingerprinting.** `/api/auth/status`,
  `/api/version`, `/api/catalog`, SAML metadata reveal auth mode,
  SSO labels, version, and provider catalog pre-auth. Each is
  required by the login page / IdP setup / update banner and
  contains no secrets or identity data; accepted.
- **R5 — CLOSED round 35.** Remote LLM `OPTIONS` no longer needs
  a key: browsers never send credentials on a CORS preflight, so
  the earlier "client sends a key on the preflight" premise was
  impossible for browser fetch and cross-origin browser clients
  were broken remotely. Every OPTIONS handler on the public-LLM
  surface returns CORS headers only (no data, no side effect);
  missing OPTIONS handlers (embeddings/audio/images/systemone/
  models + alias spellings) were added with the same header
  shape, `Access-Control-Allow-Headers: *` is widened to
  `*, Authorization` at the edge (the Fetch wildcard never
  covers `Authorization`), and the guard's public-LLM 401 now
  carries `Access-Control-Allow-Origin: *`. Origin is never
  reflected and `Allow-Credentials` is never sent. Pinned in
  `crates/server/tests/round35_security.rs`.

## Tests

`crates/server/src/guard.rs` test module:

- `public_api_allowlist_is_exact_method_and_path` — every table-A
  route is public; 23 spill/wrong-method/sensitive spellings are not.
- `intended_public_routes_reachable_remotely_without_auth` — remote
  unauthenticated reachability for the safe-to-invoke subset (login,
  ACS, version, metadata pinned by the unit table + handler tests to
  avoid limiter/network/keygen side effects), incl. no identity leak
  from `auth/status`.
- `sensitive_and_spill_routes_require_auth_remotely` — 33 routes
  401 + 4 local-only 403 remotely, dashboard redirect, static
  traversal spellings, and `requireLogin=false` still not opening
  always-protected/local-only routes.
- `sso_config_test_endpoints_require_dashboard_auth` (round-24
  regression, unchanged), `skip_guard_is_prefix_scoped` (expanded).
