# E2E harness (web + backend, real HTTP)

`run.mjs` exercises the actual product: it builds the Rust server
(`cargo build -p openproxy-server`), serves the built `web/dist` from it
exactly as production does (`--web-dist web/dist --data-dir <tmp>`), seeds
state through the real `/api` (default-password login `123456`, API key,
openai-/anthropic-compatible + custom-embedding provider nodes and
connections, combo, settings), and drives `/v1/*`, `/v1beta/*`, dashboard
APIs and web pages over HTTP against **in-process mock upstreams** only
(OpenAI chat/responses/embeddings/images/audio, Anthropic messages,
Gemini generateContent, SearXNG search, Xiaomi MiMo account SSO via the
`OPENPROXY_MIMO_LOGIN_*_BASE` env seams, and a mock OIDC IdP with a
per-run RSA key/JWKS). No real keys, no external network: `/v1/web/fetch`
is asserted to reject the loopback fixture URL via the SSRF guard, and
SAML is covered up to config-test/metadata/start-redirect plus unsigned
ACS rejection (a signed-assertion ACS fixture needs an XML-DSig signer).

Node built-ins only. If `web/dist` is missing it runs `pnpm build` in
`web/` first.

## Run

```sh
node tests/e2e/run.mjs                 # build server (+ web if needed), run all
node tests/e2e/run.mjs --skip-build    # reuse target/debug/openproxy-server
node tests/e2e/run.mjs --no-browser    # skip headless-browser check
OPENPROXY_E2E_OFFLINE=1 node tests/e2e/run.mjs
                                       # cargo build --locked --offline
                                       # (warm cargo cache only)
```

The server build is `cargo build -p openproxy-server --locked` and is
**online by default**: a fresh CI runner has no cargo registry cache,
so an unconditional `--offline` fails dependency resolution
(`no matching package named ... found`) before compiling anything.
`--locked` still pins the build to the committed `Cargo.lock`. Set
`OPENPROXY_E2E_OFFLINE=1` for a fully offline local run once the
registry cache is warm (CI additionally runs `cargo fetch --locked`
before the harness so a fetch failure is reported as its own step).

Exit code 0 = all checks pass, 1 = failures (each printed `FAIL` with
expected vs actual; the run continues past failures). If the cargo build
fails but a previous binary exists, the build check FAILs and the rest
runs against that binary with a stale-binary warning — never silently.

## Fresh-run smoke + known-fail checks

The `--data-dir` passed to the server does not exist before spawn, so
every run also smoke-tests first-run behavior: the server must create
the data dir and `openproxy.db` inside it. Further fresh-run checks
cover `GET /api/version/update` (via the `OPENPROXY_UPDATE_CHECK_URL`
env seam pointed at the mock — plain `GET /api/version` hardcodes the
npm registry with no seam, so it is deliberately not called offline)
and the `/api/db-backups*` family (list, `PUT` create, export,
restore validation 400/404, restore of the just-created backup, and
import of the exported snapshot, each followed by settings/providers/
chat re-verification).

The `/v1/responses` account-rotation check (two connections on one
responses node, first mock 429, second succeeds; asserts reply +
per-account mock hit counts/order) was a documented known-fail while
native `/v1/responses` was single-attempt; since the round-6 rotation
driver landed it is a regular enforced check.

## Feature-matrix coverage (round 14)

`docs/feature-test-matrix.md` maps every feature area to
its evidence. Round 14 grew `run.mjs` from 72 to 111 checks
(`--skip-build`; +1 cargo build check otherwise): wrong-password /
password-change / logout cycle, API-key + combo + proxy-pool CRUD,
provider validate/test/overrides, models-admin sweep, usage
request-logs/details/stream, translator step 3, all 20 cli-tools
`*-settings` GETs, mitm/tunnel/pxpipe/headroom status (never start —
privilege/sidecar), settings extras incl. database-export password
re-auth, media TTS-voices validation, MCP browsermcp initialize,
provider-specific OAuth validation sweep, web-login validation,
simulation mode end-to-end (mock-mode chat with no connection), chat
tool-calling via an extended mock upstream, v1 error shapes +
models-kind sweep, and 27 static web pages (was 8). The xAI
manual-code check started as a known-fail and the missing
provider-logo PNGs failed the browser check; both bugs were fixed
in round 14, so no `checkKnownFail` guards remain and every check
is enforced. Note the password-change check runs last and the
browser login uses the new password (`ctx.password`); the default
`123456` cannot be restored (new passwords need >= 8 chars).

## Headless browser (optional but recommended)

The browser check logs in through the real `/login` UI and navigates
dashboard/providers/combos/usage/cli-tools/translator, failing on console
errors or >=400 `/api`/`/v1` responses. Round 28 added 8 keyboard/a11y
journey checks after it (fresh context, reduced motion emulated):
keyboard-only login (Tab order, visible focus from computed style,
Shift+Tab, Enter submits), providers skip-link + Space accordion +
Enter nav activation and a 45-stop visible-focus Tab sweep, full Tab
cycles on combos/endpoint/basic-chat (every stop visibly focused,
wraps to the top — no keyboard trap; endpoint includes the hover-only
Show key/Copy/Delete actions), Create Combo / Create Key dialogs
(Enter/Space opens, focus starts inside, Tab stays trapped inside the
modal, Escape closes and restores focus to the trigger), the header
Menu (Enter, ArrowDown/Up, Escape), a Space-toggled combo checkbox,
and basic-chat model/History popovers (Enter opens, Escape closes and
restores focus) plus message typing with Shift+Enter. It needs
`playwright-core` plus a Chromium binary, kept **outside** the repo, e.g.:

```sh
mkdir -p ~/workspace/openproxy-work/browser-cache
cd ~/workspace/openproxy-work/browser-cache
npm init -y && npm i playwright-core@1.57.0
PLAYWRIGHT_BROWSERS_PATH=$PWD/browsers npx -y playwright@1.57.0 install chromium

cd <repo>
OPENPROXY_E2E_PLAYWRIGHT_CORE=$HOME/workspace/openproxy-work/browser-cache/node_modules/playwright-core \
OPENPROXY_E2E_CHROMIUM=$HOME/workspace/openproxy-work/browser-cache/browsers/chromium-1200/chrome-linux64/chrome \
node tests/e2e/run.mjs
```

Without playwright-core the browser check FAILs with that explanation
(use `--no-browser` to opt out explicitly). `OPENPROXY_E2E_KEEP=1` keeps
the temp `DATA_DIR` for inspection. The server also runs with the temp
dir as its cwd (both harnesses), so cwd-relative artifacts — translator
debug files under `logs/translator/` — are isolated per run and cleaned
up with it instead of leaking into the repo tree; `logs/` is gitignored
for manual runs from the repo root.

## Deep page journeys (round 31)

After the keyboard checks, `deepPageChecks` drives translator, media
and OAuth pages in a fresh context (129 → 150 checks with
`--skip-build`; +1 cargo build check otherwise). Translator: Monaco
input → meta badges → Format → OpenAI → Target → Send against the
mock upstream, empty/invalid-JSON inline errors, Load of a saved step
file + missing-file error + step toggling, plus API step validation
and step-3 target building. Media: custom-embedding kind list →
detail → Run vs mock (clear-input gate, mocked 400 alert), Add Custom
Embedding modal validation + Check vs mock + create, and image/TTS/
STT/video Example cards (model/prompt/format/file states, the real
server's no-connection error, then a browser-route mock of the `/v1`
response to verify generated image/audio/transcription rendering —
built-in providers have hardcoded upstream URLs, so no seeded
connection can reach the mock), web providers sections, and
provider-not-found/kind-mismatch states. OAuth: providers/new grouped
list (128 options) and group switching, Claude authorize modal (PKCE
URL, invalid and `access_denied` callback paste, Try Again), wrong-
state exchange rejection with no connection created, GitHub
device-code modal against the mock (user code shown, pending poll
keeps waiting), providers-list search/empty state, and detail-page
Add Connection opening the modal; IdP popups are aborted/closed and
no real credentials are used.

Three checks started as known-fail guards for product bugs this
coverage found — translator Target failing for prefix models, media
Example cards not applying the first catalog model, and
`POST /api/oauth/{unknown}/poll` returning 500 — all fixed in
round 31 and now regular enforced checks.

## Deep page journeys (round 32)

The same `deepPageChecks` context continues into settings, usage,
quota and cli-tools (151 → 170 checks with `--skip-build`; +1 cargo
build check otherwise). Settings: theme persistence + real database
path, routing toggles/sticky limits and observability saved through
the UI and verified via `/api/settings` (then restored), password
mismatch/wrong-current rejection, outbound-proxy enable/save/dead-
proxy test failure, shutdown-dialog cancel, DB-export password
re-auth (wrong rejected, correct downloads the backup), pricing
counts + rate edit save/restore, and a settings-load error state
with Retry recovery (browser-route abort). Usage: overview totals
matched against `/api/usage/stats`, period switch refetch, table
views + costs/tokens toggle, details-tab provider/date filters with
empty state + clear + drawer token counts + page size, logs
deep-link tab + invalid-tab fallback, and a stats-failure error
state with Retry recovery. Quota: the real seeded state (only
ineligible custom-node connections) renders the honest
No-Providers-Connected empty state; eligible cards are then driven
with browser-route mocks of the connections/quota responses (no
seeded OAuth connection can reach a real quota API) covering quota
values, provider/status filters, `?provider=` URL sync, auto-refresh
persistence, refresh refetch, connection-toggle PUT and
delete-dialog cancel. CLI tools: index cards/status labels/MITM
section + card navigation, Claude manual-config contents + install
guide, Pi generic manual config + back link + unknown-tool
fallback, and the Cursor default-card guide with substituted
endpoint (no raw placeholders). Apply flows are deliberately not
driven: they write real config files under the host's home directory.

Four product bugs this coverage found were fixed in round 32 and
are regular enforced checks: usage rows double-counted in stats
(kv row + `usageHistory` mirror merged on read) and triple-listed
in request details (plus the requestDetails mirror), the details
table/drawer showing 0/0 tokens (flat `promptTokens` vs the nested
`tokens.prompt_tokens` shape the UI reads), the quota page fetching
`/api/providers?page=…` and receiving the unfiltered full list with
no pagination ("Showing 0-0 of 0" over ineligible cards), and the
profile Database Location showing a hardcoded
`~/.openproxy/openproxy.sqlite` instead of the real
`<data-dir>/openproxy.db`.

## Deep page journeys (round 33)

`deepPageChecks` continues into mitm, tunnel/tailscale (endpoint
page), pxpipe and headroom (token-saver page): 169 → 183 checks
with `--skip-build` (+1 cargo build check otherwise). Each area
first renders its real harness state (MITM stopped with tool cards
Server-off, both tunnels disabled, pxpipe not installed with empty
history/logs, headroom not installed with a gated toggle) matched
against the status APIs, then drives the privileged/sidecar flows
through browser-route mocks only — no real sudo, DNS/hosts edit,
cloudflared/tailscale, or sidecar start ever runs. MITM: start
payload + port-443 conflict modal + Kill & Start, trust-cert PATCH,
stop DELETE, DNS enable/disable with restart warning and model
mapping save/clear alias PUTs, sudo-modal empty-password
validation + backend start error alert, non-admin Windows gate.
Tunnel: enable-modal benefits/cancel and tailscale not-installed
modal, mocked enable → health ping → reachable URL row +
dashboard-access settings PATCH flip + disable cancel/confirm,
tunnel/tailscale backend errors in-row with retry, tailscale
connect URL row + disable. Pxpipe: real status/stats/health cards,
window tabs and Refresh refetch; mocked populated stats (per-window
cards, savings chart, history reason labels, install log); status
500 → labeled alert with the page intact and Refresh recovery.
Headroom: setup-modal contents per real state, mocked start/stop
with proxied dashboard link/iframe and proxy-URL + enable settings
PATCHes, extras toggle restarting the proxy, [ml]-install and
uninstall confirm-cancel without calls, external-URL state with no
local start, Recheck refetch, and start-failure alert in the modal.
No product bugs were found; three initial failures were harness
assertions (CSS-uppercased card labels in `innerText`, endpoint URL
living in a readOnly input) and were fixed in the checks.

## Keyboard journeys (round 44)

Two keyboard checks were added for the translator Monaco
skip link: it reveals on focus, Enter jumps past the editor
to Load with per-step editor aria labels, and the skip-link
plus editor aria label translate with the locale (vi). That
took the harness to 185 checks with `--skip-build`
(186 incl. the cargo build check), where it stands at
round 46; `live.mjs` remains 21 checks.

## Live provider E2E (`live.mjs`, opt-in, real key)

`live.mjs` is the counterpart to `run.mjs` for a **real**
OpenAI-compatible upstream: same product flow (spawn
`target/debug/openproxy-server` with `--web-dist web/dist` and a fresh
temp `--data-dir`, default-password login, API key, provider node +
connection, combo), then connection test, `/api/models/test`,
`/v1/models`, chat non-stream/stream/combo, tool-calling
(`get_weather(Hanoi)`), `/v1/responses`, `/v1/messages`, dashboard
chat stream, usage stats, providers list and FE pages — asserting the
model replies with a sentinel and that the upstream key never appears
in any API response or harness output (it is redacted everywhere,
including the server-log tail). It spends real upstream tokens, so it
is never part of the default/CI run; build the server and web first
(`cargo build -p openproxy-server`, `web/dist` present).

```sh
OPENPROXY_LIVE_BASE_URL=https://provider.example/v1 \
OPENPROXY_LIVE_API_KEY=... \
OPENPROXY_LIVE_MODEL=<upstream-model-id> \
node tests/e2e/live.mjs
```

Required env: `OPENPROXY_LIVE_BASE_URL`, `OPENPROXY_LIVE_API_KEY`,
`OPENPROXY_LIVE_MODEL`. If any is missing the harness prints a SKIP
message and exits **2** — deliberately not 0, so a keyless run can
never be mistaken for a passing live verification. Exit 0 = all checks
pass, 1 = failures (run continues past failures, summary printed).

Optional env:

- `OPENPROXY_LIVE_PREFIX` — provider-node prefix, default `live`
  (models addressed `<prefix>/<model>`).
- `OPENPROXY_LIVE_RELAY=1` — point the provider node at a local
  127.0.0.1 relay that forwards to the upstream via Node `fetch`. For
  sandboxes whose egress proxy breaks Rust/Chrome `CONNECT` while Node
  fetch works. A relay pass proves the product flow end-to-end but
  **not** direct Rust TLS egress to the upstream; say so when
  reporting results.
- `OPENPROXY_LIVE_BROWSER=1` — also run the headless-browser check
  (login + dashboard navigation + live provider visible on
  `/dashboard/providers`), using `OPENPROXY_E2E_PLAYWRIGHT_CORE` /
  `OPENPROXY_E2E_CHROMIUM` exactly as `run.mjs` above. Off by default
  (printed as SKIP, not counted).
- `OPENPROXY_LIVE_MAX_TOKENS` — default `4000`. Reasoning-heavy models
  can return empty content with `finish_reason=length` at small values
  (observed at 200); raise it before blaming the product.
- `OPENPROXY_LIVE_TIMEOUT_MS` — per-request timeout, default `300000`
  (slow reasoning models have taken ~70s for a single call).
- `OPENPROXY_LIVE_EXPECT` — sentinel the model is asked to reply with,
  default `OPENPROXY_E2E_OK`.
- `OPENPROXY_LIVE_SERVER_BIN` / `OPENPROXY_LIVE_WEB_DIST` — override
  binary/dist locations. `OPENPROXY_LIVE_KEEP=1` keeps the temp
  `DATA_DIR` for inspection.

Mock-mode smoke (no real key): point `OPENPROXY_LIVE_BASE_URL` at any
local mock implementing `GET /v1/models` and
`POST /v1/chat/completions` (non-stream, SSE stream, and `tool_calls`
when `tools` are sent) with a dummy key/model — OpenProxy translates
`/v1/responses` and `/v1/messages` to chat upstream, so the mock needs
no other routes. Verified 2026-12-13: 19/19 checks pass in both direct
and `OPENPROXY_LIVE_RELAY=1` modes against such a mock (browser off).
Round 14 added 2 checks (unknown-key chat rejection, usage
request-logs + keys list with no upstream-key leak) for 21 total;
mock-mode smoke re-verified 21/21 on 2026-12-13.
