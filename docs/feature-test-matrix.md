# Feature test matrix (round 14, 2026-12-13)

Owner priority: test **all** features. This matrix inventories every
product feature area, maps it to existing evidence with exact counts,
and records what round 14 added to the E2E harness
(`tests/e2e/run.mjs`, `tests/e2e/live.mjs`) versus what still needs a
real credential, hardware, privilege, or external network. Nothing
below is faked: checks that need a real account/key/device are marked
`needs-credential` with the reason, and only their validation/status
surface is exercised locally.

Base: round 14 (2026-12-13), landed and carried into this repo with
the Rust tree. Local only, mocks/fixtures only, no credentials,
CI/CD ignored. Counts below are the round-14 record; the grep-based
counts (routes, test attributes, web tests) were re-verified against
this tree on 2026-12-13.

**Last full verify recorded here (round 18, 2026-12-13,
supersedes the round-14 counts below where they differ):**
workspace tests 1880 passed / 0 failed / 7 ignored; web tests
40/40, Astro build 249 pages; E2E 111/111 checks (112 with the
cargo build check); live-mock E2E 21/21; catalog 171/173,
dispatch 129/129; dependency audit 0 vulnerabilities / 1 warning
(chrono). Rounds 15–18 added dependency majors, `install.sh`,
13 `.agents/skills`, data-dir secret consistency,
slowloris/connection-cap hardening, and logout session
revocation. Rounds 19–21 (chrono isolation, bounded
sidecar/CDP/MCP spawns, MITM/OAuth-listener hardening, pooled
upstream client, fuzz/property fixes, WAL usage writes, JSON
depth guard) added tests after that record — at `dee8d56` the
tree carries 1,946 `#[test]`/`#[tokio::test]` attributes in
`crates/**` (grep count, round-22 docs audit; attribute count is
not a passed count). Structural counts re-verified at `dee8d56`
by `node scripts/check-docs-routes.mjs`: 238 routes / 352 method
handlers, catalog 171/173, dispatch 129/129, 20 server-crate 501
sites; web tests re-run 40/40; E2E harness still defines
111 checks (112 with cargo build) and `live.mjs` 21. Still not
tagged (v0.3.0 is an owner decision); live breadth remains one
provider (below). Rounds 22-23 landed after that record
(load/soak, backup-snapshot/crash-sim, web dist -56%,
docs-vs-routes guard, group-commit usage, request-id/access-log/
redaction, AA contrast + icon guard, i18n core 214/214):
structural counts re-verified at `e739044`
(`node scripts/check-docs-routes.mjs`: 238 routes, 171/173,
129/129, 20 sites) and web tests re-run 44/44
(`node --test tests/*.test.ts`, plus `check:i18n`/`check:icons`
green), and `cargo test --workspace --offline` re-run
1980 passed / 0 failed / 7 ignored. Rounds 24–26 landed after
that; RC sweep at `f2697fb` (2026-12-13): workspace tests
2011/0/7 (round-26 record; shared-tree re-run exit 0),
web tests re-run 55/55, catalog 171/173, structural counts
unchanged (238/352, 129/129, 20 sites), E2E harness still
111 checks (112 with cargo build) and `live.mjs` 21 (not
re-run in the RC sweep), release binary 54,889,872 B,
startup 37–212 ms to health, idle RSS ~40 MB. Rounds 27–30
landed after that (chrono removed entirely, dependency audit
0 vulnerabilities / 0 warnings, stripped release binary,
keyboard/aria-live/mobile accessibility E2E, i18n core
214 → 560). Latest recorded verify (round 31,
2026-12-13): workspace tests 2031 passed / 0 failed /
7 ignored, web tests 73/73, Astro build 249 pages, E2E
151/151 checks strict, live-mock E2E 21/21, catalog 171/173,
dispatch 129/129, i18n core 560/560 in all 34 locale files,
stripped release binary 42,225,560 B (~40.3 MiB at
`ba3f79d`). Rounds 32–33 landed after that (usage dedupe
mirrors / quota providers shape / real `databasePath` fixes, perf-guard
p95 baseline, compatible dependency refresh with `hyper-util`
0.1.22 held, `/v1/models` ETag/`304` + precompressed gzip
~513 KB -> ~15 KB, `TCP_NODELAY` stream p95 68 ms -> 2.9 ms,
i18n core 560 → 640 → 720). Latest recorded verify (round 33,
2026-12-14, at `9654114`): workspace tests 2038 passed /
0 failed / 8 ignored (round 32: 2032/0/7), web tests 73/73,
E2E 184 checks (170 round 32), live-mock E2E 21/21, i18n core
720/720 in all 34 locale files. Rounds 34–36 landed after that
(ETag/`304` + gzip beyond `/v1/models` — `/api/models`
~399 KB -> ~35 KB, `/v1beta/models` ~321 KB -> ~23 KB,
`/api/catalog` ~100 KB -> ~14 KB, auth before `304`,
credential paths excluded — behind a bounded LRU gzip cache;
security headers, CORS preflight fix, trusted-hop
`x-forwarded-host`/`proto`, cross-site `Sec-Fetch-Site`
mutation 403, CSP report-only on HTML; web code-split fix,
initial JS login -74%, Monaco workers minified -22%; E2E
pricing/headroom condition polling instead of fixed sleeps;
i18n core 720 → 800 → 880 → 960). Latest recorded verify
(round 36, 2026-12-14, at `3973da3`): workspace tests
2056 passed / 0 failed / 8 ignored (round 35: 2052/0/8,
round 34: 2042/0/8), web tests 73/73, Astro build 249 pages,
E2E 184 checks (183/183 skip-build + build check),
live-mock E2E 21/21 direct + 21/21 relay, perf-guard 8/8,
i18n core 960/960 in all 34 locale files, structural counts
238 routes / 358 method handlers (352 through round 34;
+6 CORS `OPTIONS` handlers round 35), catalog 171/173,
dispatch 129/129, 20 server-crate 501 sites, 13 skills,
14 crates. Rounds 37–38 landed after that (CSP phase-2 second
report-only policy with inline-script `sha256-` hashes,
enforcing confinement CSP on proxied headroom HTML plus
cookie/header isolation, full-dist CSP soak sweep 249/249
pages with dist-wide hash union and OAuth-callback CSP,
E2E temp-cwd artifact isolation + pricing stage assertions,
boxed attempt futures cutting the release binary
42,836,864 -> 39,734,784 B; i18n core 960 → 1,040 → 1,120).
Latest recorded verify (round 38, 2026-12-14, at `6ced744`):
workspace tests 2072 passed / 0 failed / 8 ignored
(round 37: 2069/0/8, round 36: 2056/0/8), web tests 73/73,
Astro build 249 pages, E2E 184 checks (183/183 skip-build +
build check), live-mock E2E 21/21 direct + 21/21 relay,
perf-guard 8/8, CSP soak sweep 249/249 pages, i18n core
1,120/1,120 in all 34 locale files (197 extended keys
remaining in the 29 core-only locales), structural counts
238 routes / 358 method handlers, catalog 171/173,
dispatch 129/129, 20 server-crate 501 sites, 13 skills,
14 crates. Round 39 landed after that (i18n core
1,120 → 1,200, extended remainder 197 → 117; four more
clone-heavy futures boxed, binary not re-measured;
`callback.html` ClientRouter opt-out closing the CSP `data:`
latent, +3 web guard tests; E2E `waitBodyRe` failure now
prints the body head after the pricing count-wait flake
recurred twice at 182/183 before a clean run). Latest
recorded verify (round 39, 2026-12-14, at `4edcfb8`):
workspace tests 2072 passed / 0 failed / 8 ignored, web
tests 76/76, Astro build 249 pages, E2E 184 checks
(183/183 skip-build), live-mock E2E 21/21 direct + 21/21
relay, perf-guard 8/8 (pre-round-39 binary), i18n core
1,200/1,200 in all 34 locale files (117 extended keys
remaining in the 29 core-only locales), structural counts
238 routes / 358 method handlers, catalog 171/173,
dispatch 129/129, 20 server-crate 501 sites, 13 skills,
14 crates. Round 40 landed after that (i18n complete
1,317/1,317 in all 34 locale files; pricing count-wait
flake root-caused to the i18n runtime reverting React
in-place text updates and fixed, +4 web regression tests;
cold release binary measured 39,428,352 B). Latest
recorded verify (round 40, 2026-12-14): workspace tests
2072 passed / 0 failed / 8 ignored, web tests 80/80,
Astro build 249 pages, E2E 184 checks (183/183
skip-build), live-mock E2E 21/21 direct + 21/21 relay,
perf-guard 8/8, i18n 1,317/1,317 all locales, structural
counts 238 routes / 358 method handlers, catalog 171/173,
dispatch 129/129, 20 server-crate 501 sites, 13 skills,
14 crates. Rounds 41–42 landed after that (round 41: audio
speech/transcription attempt futures boxed, binary
39,428,352 -> 38,529,792 B (36.75 MiB, -2.28%); i18n
runtime translates attributes with adoption semantics,
+8 web tests; dependency audit re-run fresh — Rust
0/0/0 yanked, web 0 advisories; RC checklist +
fake-release install/upgrade/tamper dry-run. Round 42:
226 static attribute strings promoted, i18n core
1,317 -> 1,543 in all 34 locales (105 object-prop
strings residual); `install.sh` staged-temp cleanup
traps + stage-before-rename, harness 452/452; Monaco
editor `data-i18n-skip` wrapper, +5 web tests;
oauth/models/embeddings boxing measured and reverted).
Round 43 landed after that (105 object-prop i18n strings
promoted, core 1,543 -> 1,648 in all 34 locales with an
object-prop guard scan; Monaco skip-past-editor aria link
+ per-step translator editor labels; final sweep of dead
anchors + stale seam comments, TODO/FIXME/UNKNOWN 0).
Latest recorded verify (round 43, 2026-12-14): workspace
tests 2072 passed / 0 failed / 8 ignored, web tests
99/99, Astro build 249 pages, E2E 184 checks (183/183
skip-build), live-mock E2E 21/21 direct + 21/21 relay,
perf-guard 8/8, i18n 1,648/1,648 all locales, install
harness 452/452, structural counts 238 routes / 358
method handlers, catalog 171/173, dispatch 129/129,
20 server-crate 501 sites, 13 skills, 14 crates.
Rounds 44–46 landed after that (round 44: composed Monaco
skip-link strings promoted, core 1,648 -> 1,663, +2 keyboard
E2E checks for skip-link focus/locale; JSX text-node scan
guard pinning 424 hardcoded literals in a shrink-only
baseline; precise-501 construction sites 20 -> 15,
byte-identical responses. Round 45: JSX-text batches 1–2
promoted 184 literals, baseline 424 -> 240, core
1,663 -> 1,847; ternary/logical scan pinned 96 (95 after
batch 1) and Astro template scan pinned 4. Round 46:
JSX-text batches promoted a further 148 literals, baseline
240 -> 92; all remaining ternary/logical (93), Astro (4),
and attribute-branch (46) strings promoted, those baselines
empty; core 1,847 -> 2,136 in all 34 locale files.
Round 47: last 92 JSX literals promoted (baseline 0,
core 2,136 -> 2,228); residual scans pin 90 branch +
175 template + 4 concat + 11 Astro-residual literals).
Round 48: all branch/concat/Astro-residual promoted
(baselines 0), template 175 -> 47, core 2,228 -> 2,444,
residual scan expanded to static (291) + imperative (55).
Round 49: template 47 -> 0 and imperative 55 -> 0
(full-sentence placeholder keys, placeholder-parity
guard), static 291 -> 91, core 2,444 -> 2,748.
Round 50: static 91 -> 0, core 2,839; position tier
(return/var/assignment) pins 39, console dev-only.
Round 51 (verified 2026-12-15): position
39 -> 0 promoted, core 2,878; word/call/className tiers
pin 2/16/0; Astro frontmatter scan expanded.
Round 52: call 16 + word 2 promoted, core 2,895, every
residual tier 0; upstream body reads capped; 501 metric
expanded to 19 textual sites (15 precise + 4 raw).
Recorded verify (round 52, 2026-12-15): workspace
tests 2083 passed / 0 failed / 8 ignored (2073 round 51),
web tests 178/178 (162/162 round 50), Astro build 249 pages,
E2E 186 checks (185/185 skip-build), live-mock E2E 21/21
direct + 21/21 relay, i18n 2,895/2,895 all locales with
every residual baseline 0, structural counts 238 routes /
358 method handlers, catalog 171/173, dispatch 129/129,
19 textual 501 sites (15 precise server-crate + 4 raw
numeric-501), 13 skills, 14 crates, perf-guard 8/8,
install harness 452/452. Round 53 (2026-12-15): SSE line buffers capped at 32 MiB
across translators + remaining unbounded reads bounded; SAML
cert serial DER minimal-form fix; SSRF/redirect download
pinning, Windows traversal + qoder multipart header
hardening; dead cli-tools barrel removed. Latest recorded
verify (round 53, 2026-12-15): workspace tests 2100 passed /
0 failed / 8 ignored (2083 round 52), web tests 178/178,
Astro build 249 pages, E2E 186 checks (185/185 skip-build),
live-mock E2E 21/21 direct + 21/21 relay, i18n 2,895/2,895
all locales, every residual baseline 0, structural counts
238 routes / 358 method handlers, catalog 171/173, dispatch
129/129, 19 textual 501 sites (15 precise + 4 raw), 13 skills,
14 crates, perf-guard 8/8, install harness 452/452 sh + bash.
Round 54 (2026-12-15): embedded-JSON dedup (-144,040 B
duplicate .rodata), perf-guard cache-engaged baseline
(/v1/models p50 0.83 ms, 15,225 B gzip wire), final DoD
audit (local parity complete; remaining owner/live/
Windows/tag), 18 unused web deps removed (incl.
better-sqlite3 N-API); verify cargo 2103/0/8, web 178/178,
Astro 249, E2E 185/185 skip-build, live-mock 21/21 x2,
perf-guard 8/8, install 452/452 sh+bash.
Round 31 also closed the
yanked-crate check (0 yanked / 326 external crates) and added
`CONTRIBUTING.md`/`SECURITY.md`. Still not tagged (v0.3.0 is an
owner decision);
live breadth remains one provider (below). The evidence
inventory below stays the round-14 record unless a line says
otherwise.

## Evidence inventory (exact counts, 2026-12-13 working tree)

- **Registered routes:** 238 `.route(...)` registrations in
  `crates/server/src/lib.rs` (grep count; re-verified round 22 —
  237 API routes plus the conditional `/` route registered only
  when no web dist is served, 352 method handlers total at
  that record — 358 since round 35 added 6 CORS `OPTIONS`
  handlers, per the header above;
  `node scripts/check-docs-routes.mjs`).
- **Rust unit tests:** 1,862 `#[test]`/`#[tokio::test]` in `crates/**`
  (grep count in the dirty tree; committed baseline was 1,850 —
  parallel workers added tests). Per crate: auth 130, cli 56, core
  348, db 30, gateway 204, http-api 134, js-values 3, mcp 21, media
  26, providers 238, server 459, settings 41, translate 103, usage 69.
  Server route modules: oauth family 56 (`oauth_routes.rs` 8 +
  `oauth_extra_routes.rs` 23 + `generic_oauth_routes.rs` 14 +
  `xiaomi_mimo_routes.rs` 2 + `web_login_routes.rs` 9), cli-tools 20,
  usage routes 27, v1/models 47, misc/mitm/tunnel/pxpipe/proxy-pools/
  mock/mcp 63, combos/db-backups/settings-extra 27, auth routes +
  guard + key-access 30, lib/main/precise-dispatch/providers 22.
- **Web unit tests:** 40 in `web/tests/*.test.ts` (6 files;
  round-14 record — 76/76 at the round-39 verify above).
- **E2E `run.mjs`:** 72 checks before this round → **111 checks**
  (`--skip-build`; 112 with the cargo build check). Round 14 added
  21 checks (all regular; the xAI check started as known-fail, bug fixed same round) and expanded static web-page
  checks from 8 to 27 pages.
- **E2E `live.mjs`:** 19 checks → **21 checks** (2 added).
- **Live evidence 2026-12-13:** one real OpenAI-compatible provider,
  21/21 (setup, connection test, models, chat/stream/combo,
  tool-calling, responses, messages, dashboard chat, usage, FE).
  That verifies one provider live — not all providers/IdPs/MITM/
  tunnel. Provider catalog 171/173 (allowlist qwen, topaz) per
  `docs/feature-matrix.md`.

## Matrix

Status: `covered` = pre-existing evidence; `gap-filled` = new E2E
check this round; `needs-credential` = only validation/status
exercised, real flow needs the named thing; `known-fail` = product
bug reproduced by a guarded check.

| # | Feature | Evidence (type · count · where) | Status |
|---|---------|----------------------------------|--------|
| 1 | Password auth: login/status/wrong-password/logout/change | unit auth 130 + server auth 30 · E2E login, status, unauth 401, wrong-pw 401, short-pw 400, change+logout+relogin (last 3 new) | gap-filled |
| 2 | Password reset (`/api/auth/reset-password`) | unit only; no E2E (needs reset-token flow fixture) | needs-credential |
| 3 | OIDC SSO (discovery/PKCE/callback/session) | E2E vs mock IdP, 2 checks | covered (real IdP: needs-credential) |
| 4 | SAML SSO (config/test/metadata/start/ACS) | E2E 2 checks; unsigned ACS rejected | covered partial — signed ACS needs XML-DSig fixture/real IdP |
| 5 | Provider nodes + connections CRUD/test/validate/overrides/filters/suggested | unit providers 238 · E2E seed 4 node types + new list/validate-400/connection-test/overrides/filters/suggested | gap-filled (real keys: live 1 provider) |
| 6 | Combos CRUD/presets/health/test-model | unit combos-extra 7 · E2E create/list + new presets, temp-combo get/health/delete, test-model validation | gap-filled |
| 7 | API keys CRUD + deleted/unknown key enforcement | unit key-access 7 · E2E new list/create/get/rename/delete + chat 401 for deleted/unknown (note: `/v1/models` serves unknown keys by oracle design) | gap-filled |
| 8 | Per-key model restrictions (allowed-models filtering) | unit `key_access.rs`, `models_routes.rs`; no restricted-key E2E scenario yet | covered (unit only) |
| 9 | `/v1/chat/completions` non-stream/SSE/combo/prefix/anthropic-node/no-key | E2E 7 checks vs mock | covered |
| 10 | Chat tool-calling | live 1 check (real) + new E2E mock `tool_calls` round-trip (mock upstream extended) | gap-filled |
| 11 | `/v1/responses` non-stream/SSE/429 account rotation/compact | E2E 3 checks + new compact route check | gap-filled |
| 12 | `/v1/messages` + `count_tokens` | E2E 3 checks | covered |
| 13 | `/v1/embeddings` (custom-embedding node) | E2E 1 check | covered |
| 14 | `/v1/images/generations` | E2E 1 check (mock-or-honest-error, weak) | covered weak — real image provider needs key |
| 15 | `/v1/audio/speech`, `transcriptions`, `voices` | E2E 3 checks (speech/transcription mock-or-error weak; voices validation strong) | covered weak — real TTS/STT needs key |
| 16 | `/v1/search` | E2E SearXNG mock 1 check | covered (other search providers need keys) |
| 17 | `/v1/web/fetch` | E2E SSRF loopback rejection only | needs-credential (success needs external URL/provider) |
| 18 | `/v1/models` list/kind/info/subroutes/per-key filter | E2E list + kind/info + new all-kinds sweep + unknown-id error | gap-filled |
| 19 | `/v1/videos/*`, `/v1/systemone` | new E2E validation/registered check | gap-filled (real generation needs provider key) |
| 20 | `/v1beta/models`, `generateContent`, `streamGenerateContent` | E2E 3 checks | covered |
| 21 | Ollama `/v1/api/chat` NDJSON | E2E 1 check | covered |
| 22 | Dashboard chat (`/api/dashboard/chat/completions`) | E2E stream + live stream | covered |
| 23 | Translator steps 1/2/3, load, console-logs | unit translate 103 · E2E step1/2/logs + new step-3 (400 provider/model required) + load | gap-filled (step-3 send with connection: not E2E) |
| 24 | Usage stats/history/chart/logs/providers/daily/request-logs/request-details/stream | unit usage 69 + routes 27 · E2E 6 endpoints + new request-logs/details/stream-headers | gap-filled |
| 25 | Quota auto-ping tick; per-connection quota/reset | E2E tick 1 check | covered partial — claude/codex reset needs real OAuth connection |
| 26 | CLI tools: 20 `*-settings` GETs, codex/hermes profiles, antigravity-mitm alias, cowork registry | unit cli-tools 20 · new E2E read-only sweep (cowork registry proxies live Anthropic registry: offline 500, asserted registered only) | gap-filled (applying settings writes real CLI config dirs — not E2E) |
| 27 | MITM config/status | unit gateway mitm modules · new E2E `/api/mitm-config` | gap-filled (start needs privilege, CA trust, real client traffic) |
| 28 | Tunnel + Tailscale status | unit gateway tunnel/tailscale · new E2E status shape | gap-filled (enable needs cloudflared/tailscale + network) |
| 29 | pxpipe status/stats/logs | unit gateway pxpipe · new E2E status surfaces | gap-filled (install/start downloads sidecar binary) |
| 30 | Headroom/compression/cache/observability status | new E2E 4 status endpoints | gap-filled (headroom start/stop sidecar not E2E) |
| 31 | Proxy pools CRUD | unit proxy-pools routes 8 · new E2E list/create/delete temp pool | gap-filled (deploy needs Vercel/Cloudflare/Deno/Netlify tokens; pool test needs real proxy) |
| 32 | DB backups list/create/export/restore/import + settings/database export | unit db-backups 11 · E2E 4 checks + new database export password re-auth (401 without, 200 with `x-op-password`) | gap-filled |
| 33 | Settings/pricing/payload-rules/system-prompt/require-login/locale/tags/init/catalog | unit settings 41 · E2E settings round-trip + new 10-endpoint sweep | gap-filled |
| 34 | Media providers TTS voices (deepgram/elevenlabs/inworld/minimax) | unit media 26 · new E2E validation + registered routes | gap-filled (real voice lists need provider keys; edge-tts needs network) |
| 35 | MCP / browsermcp initialize, unknown plugin, bad JSON | unit mcp 21 + routes 10 · new E2E 202/404/400 | gap-filled (browser tools need Chromium profile + target site) |
| 36 | Generic OAuth authorize/device-code/poll/lease-status | E2E claude PKCE + github device vs mock + lease | covered (real provider OAuth needs account) |
| 37 | Provider-specific OAuth/import (cursor, kiro, iflow, gitlab, codex, mimo, zed, trae, windsurf) | unit oauth family 56 · new E2E 11-route validation sweep | gap-filled (real import needs tokens/IDE session) |
| 38 | xAI manual-code without session | new check: **400** session-not-found (was 500, fixed this round; deliberate deviation from oracle 500, INTENTIONAL_CHANGE) | gap-filled |
| 39 | Xiaomi MiMo cookie-session login | E2E vs mock account SSO, 2 checks | covered (real account needs credential) |
| 40 | Web-login capture | unit web-login 9 · new E2E unsupported-provider 400 + no-session 404 | gap-filled (real capture needs logged-in Chromium profile) |
| 41 | Simulation/mock mode (`/api/mock/status`, per-provider mode, simulated chat) | unit mock routes 8 + gateway simulation · new E2E status + mock-mode chat with no connection + restore real | gap-filled |
| 42 | Web pages (27 static routes) + assets + embedded `/api` literals | new E2E 27 page checks (was 8) + assets + 139 literal `/api` paths probed, none 404 | gap-filled (dynamic `[id]` pages not covered) |
| 43 | Browser login + dashboard navigation (headless Chromium) | E2E browser check, 6 pages | gap-filled (provider-logo 404s found by this check were fixed same round, see below; browser check passes strict) |
| 44 | Fresh-run: data-dir/db creation, version/update seam, health | E2E 3 checks | covered |
| 45 | DOM providers (gemini-web, muse-web, chatgpt-web) | unit providers 238 incl. browser adapters | needs-credential (real Chromium + logged-in cookies) |
| 46 | Shutdown endpoints (`/api/shutdown`, dashboard/version shutdown) | unit only; deliberately not E2E (kills the harness server) | covered (unit only) |
| 47 | Live provider flow (`live.mjs`) | 21 checks; mock smoke 21/21 this round; real provider 21/21 on 2026-12-13 | covered (1 provider; others need keys) |

## Summary counts

- **Feature areas inventoried:** 47
- **Covered by pre-existing evidence:** 16
- **Gaps filled this round (new E2E checks):** 21 areas
  (21 new `run.mjs` checks incl. 1 known-fail + 19 new web-page
  checks + 2 new `live.mjs` checks)
- **Needs-credential / partial (validation or unit only):** 8 areas
  (#2 reset, #4 signed SAML, #8 restricted keys unit-only, #17 fetch
  success, #25 quota reset, #45 DOM providers, #46 shutdown, plus
  the real-flow halves of #3/#5/#14–16/#19/#26–31/#34/#35/#37/#39/#40)
- **Known-fail / failing:** 0 (both round-14 findings fixed same round, see below)

## Product bugs found and fixed this round

1. **`POST /api/oauth/xai/manual-code` with no session returned 500**
   — fixed to 400 with the same message, matching sibling routes
   (oracle also 500s; recorded as INTENTIONAL_CHANGE in code).
   Enforced by check `oauth xai: manual-code without session is
   4xx, not 500` + unit test `xai_manual_code_without_session_is_400`.
2. **Providers page requested missing logo assets** — enumeration
   found **57** provider IDs with no `/providers/<id>.png` (of 173).
   Fixed: 12 copied from same-brand siblings, 45 generated branded
   placeholders (catalog color + textIcon) in `web/public/providers/`
   (194 files); missing = 0. Browser check passes strict.
3. Observed, **not** a bug: `GET /v1/models` serves the full list
   for unknown/deleted keys (oracle `filterModelsListForKey`
   parity, documented in `crates/server/src/lib.rs` `v1_models_get`);
   unknown-model chat returns the precise-501 not-wired envelope.
   E2E asserts key enforcement on chat instead.

## Run results (2026-12-13, this sandbox)

- Full build run: `cargo build -p openproxy-server --locked` PASS
  (includes parallel workers' in-tree changes), then 103/111 before
  assertion fixes.
- Intermediate `--skip-build` run: 109 passed, 1 failed (logo 404s),
  1 skipped (xAI known-fail) — both bugs then fixed (above).
- Coordinator final verification (full build + headless Chromium):
  **E2E 112 passed, 0 failed, 0 skipped, 112 total** (111 checks +
  cargo build check); workspace tests **1859 passed / 0 failed /
  7 ignored**; clippy `-D warnings` clean; fmt clean; web tests
  40/40; astro build 249 pages; `live.mjs` mock 21/21 direct +
  21/21 relay.
- One intermediate run also showed a SAML-check 20s timeout under
  heavy parallel-worker CPU contention; it passed in the runs
  before and after — flake, not a product finding.
- `live.mjs` mock-mode smoke (local mock upstream, dummy key):
  **21/21 passed** (browser off). Real-key live run remains the
  2026-12-13 evidence above; no real credential was used this round.
