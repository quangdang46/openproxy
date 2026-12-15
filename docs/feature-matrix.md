# Feature Matrix — OpenProxy UI ↔ 9Router capabilities ↔ Rust backend ↔ CLI

Verified against source on this checkout. Earlier audit/gap-list
documents (not in this repo) are **stale**: all four "confirmed gaps"
they listed (WebLogin, Netlify deploy, CommandCode auto-import, TTS
config) have since landed, and the dead cloud-sync client files were
removed. This document supersedes their gap lists.

Sources (this repo):

- OpenProxy UI: `web/src` (Astro + React + TS)
- 9Router reference: the 9Router reference tree (not in this repo;
  Next.js dashboard + `src/app/api/**`)
- OpenProxy backend: `crates/` (Rust/axum; routes assembled in
  `crates/server/src/lib.rs`, handlers in `crates/server/src/*_routes.rs`)
- OpenProxy CLI: `crates/cli/src`

Current-status authority is this matrix plus `docs/feature-test-matrix.md`;
rows below that predate the Rust rebuild are historical claims to
re-verify, not proof. File citations in §3 predate the server-crate
rename to `crates/server/src/*_routes.rs` (e.g. `oauth.rs` →
`oauth_routes.rs`/`generic_oauth_routes.rs`, `mitm_config.rs` →
`crates/gateway/src/mitm*.rs` + `missing_api_routes.rs`); treat the
capability/status columns as the claim and the filenames as
historical pointers. Refreshed 2026-12-12 (rounds 11–12) and
2026-12-13 (round 13 live evidence, next paragraph); the
unimported JS config copies formerly in `web/open-sse/config/`
were removed 2026-12-12 (nothing imported them; the oracle
originals remain under the 9Router reference tree (not in this repo)).
Last full verify recorded here (round 18, 2026-12-13; round-14
evidence inventory in `docs/feature-test-matrix.md`): workspace
tests 1880/0/7, web 40/40 + 249-page build, E2E 111/111 checks
(112 with the cargo build check), live-mock E2E 21/21, catalog
171/173 (allowlist 2), dispatch 129/129, dependency audit
0 vulnerabilities / 0 warnings (chrono removed round 27), `UNKNOWN`
markers 0, TODO/FIXME 0, `/v1/models` ~1.7 ms/call cached.
Rounds 19–21 added tests and hardening after that record, so the
1880 figure is a dated record, not a current count. Structural
counts re-verified at `dee8d56` (round 22 docs audit,
`node scripts/check-docs-routes.mjs`): 238 `.route(...)`
registrations (237 API routes + the conditional `/` route used
only when no web dist is served; 352 method handlers), catalog
171/173, dispatch 129/129, 20 server-crate 501 construction
sites, 13 `.agents/skills`, 14 crates; web tests re-run 40/40.
Rounds 22-23 (load/soak + backup-snapshot tests, web dist -56%,
docs-vs-routes guard, group-commit usage writes, request-id /
structured access log / secret redaction, AA contrast + icon
guard, i18n core 214/214 in all 34 locale files) landed after
that; structural counts re-verified at `e739044` by the same
script (238 routes, 171/173, 129/129, 20 sites, 13 skills,
14 crates) and web tests re-run 44/44 with `check:i18n` and
`check:icons` green, and `cargo test --workspace --offline`
re-run 1980 passed / 0 failed / 7 ignored (superseding the
round-18 figure above). Rounds 24–26 (SSO-test auth gate/SSRF
pinning, catalog freshness/auto-sync, public-route allowlist,
logo guards, i18n extended 1,317/1,317 for fa/km/pt-BR/th/zh-CN,
chrono out of the shipped Linux/macOS binary) landed after that;
RC sweep at `f2697fb` (2026-12-13): workspace tests
2011/0/7 (round-26 record), web tests re-run 55/55,
`check:i18n`/`check:icons`/`check:providers` green
(171/173, allowlist 2), structural counts unchanged
(238 routes / 352 handlers, 129/129, 20 sites, 13 skills,
14 crates; docs-route script flags 9 wildcard mentions in
`docs/public-routes-audit.md`), release binary 54,889,872 B,
startup 37–212 ms to health, idle RSS ~40 MB.
Rounds 27–30 landed after that (chrono removed entirely,
dependency audit 0 vulnerabilities / 0 warnings, stripped
release binary, `/api/version` stale-while-revalidate,
keyboard/aria-live/mobile accessibility E2E, i18n core
214 → 560 keys complete in all 34 locale files, binary-clone
dedup). Latest recorded verify (round 31,
2026-12-13): workspace tests 2031 passed / 0 failed /
7 ignored, web tests 73/73, Astro build 249 pages, E2E
151/151 checks strict, live-mock E2E 21/21, catalog 171/173
(allowlist 2), dispatch 129/129, i18n core 560/560,
stripped release binary 42,225,560 B (~40.3 MiB, linux
x86_64 at `ba3f79d`). Rounds 32–33 landed after that (usage dedupe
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
perf-guard 8/8, install 452/452 sh+bash; structural counts
unchanged (238 routes / 358 method handlers, catalog
171/173, dispatch 129/129, 19 textual 501 sites = 15
precise + 4 raw, 13 skills, 14 crates).
Round 55 (2026-12-15, optional polish): i18n unscanned
tiers audited (single-word/generic-call/nested/frontmatter
guards extended, +22 keys, core 2,917, every baseline 0);
dependency audit/SBOM re-run fresh (Rust 0/0/0, DB 1,651
advisories; web 0 advisories via OSV over 422 versions;
SBOM 762 components / 1,640 edges); perf-guard re-run 8/8
with no baseline drift (baseline unchanged); 6 literal
NUL bytes in `aws_sigv4.rs` sentinels replaced with `\0`
escapes (+1 regression test); verify cargo 2104/0/8, web
179/179, Astro 249, E2E 185/185 skip-build, live-mock
21/21 x2, perf-guard 8/8, install 452/452 sh+bash;
structural counts unchanged (238/358, 171/173, 129/129,
19 textual 501, 13 skills, 14 crates). No known locally
implementable gap remains; remaining items are
owner/live/Windows/tag.
Round 31 also closed the
yanked-crate check (0 yanked / 326 external crates) and added
`CONTRIBUTING.md`/`SECURITY.md`. The dated records above
are history, not current counts.

Live evidence (2026-12-13, round 13): one real OpenAI-compatible
provider (`https://api-providers.ultrabuilders.xyz/v1`, model
`xxx` as `ultra/xxx`; key supplied by the owner, not recorded)
passed 21/21 end-to-end checks — node/connection/combo/API-key
setup via backend, connection test `valid: true`, models test,
`/v1/models`, chat non-stream + stream + combo, tool calling,
`/v1/responses`, `/v1/messages`, dashboard chat stream, usage
(14 requests), and a browser pass (login + 6 pages, providers
page shows the Ultra connection, no bad `/api` responses, no
key leak). Caveats: sandbox egress forced a local Node relay
(direct Rust TLS egress unproven in this sandbox, not a product
finding); the model is slow/variable and reasoning-heavy
(`max_tokens: 200` -> empty, `finish_reason: length`); FE
console errors were sandbox tunnel failures on external
resources. Rows below marked fixture/mock-proven or
live-unverified (OAuth/IdPs, web-login/DOM-cookie providers,
MITM, tunnel, PXPIPE/headroom installs) are unchanged by this
run — one provider live is not catalog-wide live proof. Full
record: `docs/feature-test-matrix.md`.

Status legend: `covered` · `ui-only` (UI exists, backend missing) ·
`backend-only` (backend/CLI exists, no UI) · `missing-both` ·
`intentional-diff`.

---

## 1. OpenProxy UI inventory

Every dashboard page and the backend endpoints it calls. All calls are
same-origin `/api/*` or `/v1/*` against the Rust server
(`crates/server/src/lib.rs` `build_router_with_state_and_dir`
assembles the API router; the dashboard guard middleware wraps it).

| Page (route) | Component | Backend endpoints called |
|---|---|---|
| `/` landing | `src/pages/index.astro`, `landing.astro`, `components/landing/*` | none (static) |
| `/login` | `LoginPageClient.tsx` | `POST /api/auth/login`, `GET /api/auth/status`, `POST /api/auth/password`, `GET /api/settings`, OIDC `GET /api/auth/oidc/login`, SAML `GET /api/auth/saml/start` |
| `/callback` | `pages/callback.astro` | OAuth postMessage relay (no direct API) |
| `/dashboard` (root) | `pages/dashboard.astro` → `EndpointPageClient.tsx` | `/api/keys` CRUD, `/api/settings`, `/api/tunnel/{enable,disable,status}`, `/api/tunnel/tailscale-{check,install,enable,disable}`, `/api/auth/password` |
| `/dashboard/providers` | `providers/ProvidersPageClient.tsx`, `ConnectionsCard.tsx`, `ModelsCard.tsx` | `GET/POST /api/providers`, `GET/PUT/DELETE /api/providers/{id}`, `/api/providers/validate`, `/api/providers/test-batch`, `/api/provider-nodes`, `/api/provider-nodes/validate`, `/api/proxy-pools?isActive=true`, `/api/settings`, `/api/models/{alias,custom,test}`, `/api/mock/status`, OAuth via `/api/oauth/{provider}/{authorize,device-code,poll-status,exchange}`, `GET/POST /api/providers/web-login` (WebLoginButton) |
| `/dashboard/providers/new` | `ProvidersNewPageClient.tsx` | `POST /api/providers` |
| `/dashboard/providers/[id]` | `providers/ProviderDetailPageClient.tsx` + `AddApiKeyModal`, `AddCompatibleModal`, `AddCustomModelModal`, `BulkImport{Codex,GrokCli}Modal`, `CompatibleModelsSection`, `ConnectionRow`, `CooldownTimer`, `CustomHeadersCard`, `EditCompatibleNodeModal`, `MinimaxLeaseButton`, `ModelRow`, `ModelsCard`, `SimulationModeToggle`, `WebLoginButton`, `AutoPingScheduleModal` | `/api/providers` CRUD + `/{id}/models`, `/{id}/test`, `/api/models/{alias,custom,disabled,favorites}`, `/api/provider-nodes`, `/api/providers/{id}/overrides` (CustomHeadersCard), `/api/oauth/**` incl. cursor/kiro/zed/xiaomi-mimo auto-import, codex+grok-cli bulk-import, commandcode auto-import (`AddApiKeyModal.tsx:85`), kiro social-authorize/exchange, `{provider}/lease-connect` (minimax), `/api/quota/auto-ping/tick`, web-login GET/POST, `/api/proxy-pools?isActive=true` |
| `/dashboard/combos` | `CombosPageClient.tsx`, `ComboFormModal` | `/api/combos` CRUD, `/api/combos/{id}`, `/api/combos/{id}/health`, `/api/combos/presets` (GET/POST), `/api/combos/test-model`, `/api/providers`, `/api/settings` |
| `/dashboard/usage` | `usage/UsagePageClient.tsx` + `OverviewCards`, `UsageChart(Inner)`, `UsageTable`, `ProviderBarChart`, `TopModelsChart`, `ProviderTopology`, `ProviderLimits/*` (incl. `AutoPingScheduleModal`, `QuotaTable`), `RequestDetailsTab`, `CompressionStats` | `/api/usage/{stats,chart,daily,history,providers,logs,request-logs,request-details,stream}`, `/api/usage/{connectionId}`, `/api/usage/{connectionId}/claude-reset`, `/api/usage/{connectionId}/codex-reset-credits`, `/api/compression/stats`, `/api/quota/auto-ping/tick`, `/api/settings` (auto-ping schedule keys) |
| `/dashboard/quota` | `QuotaPageClient.tsx` → `ProviderLimits` | same `/api/usage/*` + quota endpoints as usage page |
| `/dashboard/token-saver` | `TokenSaverPageClient.tsx` | `/api/settings` (rtk/headroom keys), `/api/headroom/{status,start,stop,restart,extras,proxy/*}` |
| `/dashboard/compression` | `compression/CompressionPageClient.tsx` | `/api/compression/stats?period=` |
| `/dashboard/payload-rules` | `PayloadRulesPageClient.tsx` | `/api/settings/payload-rules`, `/api/settings/system-prompt` |
| `/dashboard/translator` | `TranslatorPageClient.tsx`, `ConsoleLogClient.tsx` | `/api/translator/{load,save,translate,send}`, `/api/translator/console-logs`, `/api/translator/console-logs/stream` |
| `/dashboard/cli-tools` + `/[toolId]` | `CLIToolsPageClient.tsx`, `cli-tools/*ToolCard.tsx` (28 tools = 25 `CLI_TOOLS` + 3 `MITM_TOOLS`), `ToolDetailClient.tsx`, `MitmToolCard.tsx` | `/api/cli-tools/all-statuses`, per-tool `{tool}-settings` GET/POST/DELETE for the 20 tools that have one (claude, cline, codewhale, codex, copilot, cowork, crush, deepseek-tui, devin — GET only, droid, forge, grok-build, hermes, jcode, kilo, omp, openclaw, opencode, pi, smelt; plus codex-profiles GET/POST/DELETE, hermes-profiles GET only; cursor/roo/continue/amp/qwen/opendesign are guide/manual cards with no settings endpoint), `/api/cli-tools/cowork-mcp-{registry,tools}`, `/api/cli-tools/antigravity-mitm{,/alias}`, `/api/keys`, `/api/providers`, `/api/tunnel/status` |
| `/dashboard/console-log` | `ConsoleLogClient.tsx` | `/api/translator/console-logs{,/stream}` |
| `/dashboard/mitm` | `MitmPageClient.tsx` | `/api/mitm/{start,stop}`, `/api/mitm-config`, `/api/keys`, `/api/models/alias`, `/api/providers` |
| `/dashboard/pxpipe` | `PxpipePageClient.tsx` | `/api/pxpipe/{status,health,stats,logs}` |
| `/dashboard/proxy-pools` | `ProxyPoolsPageClient.tsx` | `/api/proxy-pools` CRUD, `/{id}/test`, `/{vercel,cloudflare,deno,netlify}-deploy`, `?includeUsage=true` |
| `/dashboard/media-providers/[kind]` | `MediaProvidersKindPageClient.tsx` | `/api/providers`, `/api/provider-nodes`, `/api/combos`, `/api/providers/{id}` |
| `/dashboard/media-providers/[kind]/[id]` | `MediaProvidersKindIdPageClient.tsx` + `TtsExampleCard`, `SttExampleCard`, `EmbeddingExampleCard`, `GenericExampleCard` | `/api/provider-nodes`, `/api/providers/{id}`, TTS voices: `/api/media-providers/tts/voices?provider=` + per-provider `/api/media-providers/tts/{deepgram,elevenlabs,inworld,minimax}/voices`, `/v1/audio/speech`, `/v1/audio/transcriptions`, `/v1/embeddings` (example cards) |
| `/dashboard/media-providers/combo/[id]` | `MediaProvidersComboIdPageClient.tsx` | `/api/combos/{id}`, `/api/providers`, `/api/models/alias`, `/api/keys`, `/api/settings`, `/api/usage/logs`, `/v1/{audio/speech,images/generations,search,web/fetch}` |
| `/dashboard/media-providers/web` | `MediaProvidersWebPageClient.tsx` | `/api/providers`, `/api/combos` |
| `/dashboard/skills` | `SkillsPageClient.tsx` | none — static catalog linking to skills repo (`shared/constants/skills.ts`) |
| `/dashboard/profile` | `ProfilePageClient.tsx` | `/api/auth/{password,logout,status}`, OIDC/SAML test+metadata, `/api/settings`, `/api/settings/database`, `/api/settings/proxy-test`, `/api/dashboard/shutdown` |
| `/dashboard/db-backups` | `DbBackupsPageClient.tsx` | `/api/db-backups` CRUD, `/export`, `/import`, `/restore` |
| `/dashboard/basic-chat` | `BasicChatPageClient.tsx` (hidden) | `/api/dashboard/chat/completions`, `/api/providers`, `/api/providers/{id}/models` |
| `/dashboard/settings/pricing` | `settings/pricing.astro` → `PricingPageClient.tsx` | `/api/pricing` |
| Sidebar (global) | `shared/components/Sidebar.tsx` | `/api/version`, `/api/version/update`, `/api/settings` (enableTranslator), `/api/auth/logout`; `NineRemotePromoModal` (promo only) |
| Shared | `backendApi.ts`, `api.ts`, `initializeApp.ts`, `quotaPingSchedule.ts`, stores | `/api/settings`, `/api/mitm-config`, `/api/mitm/start`, `/api/quota/auto-ping/tick`, `/api/tunnel/{status,enable}`, `/api/tunnel/tailscale-{check,enable}` (no `/api/cloud/*` call exists in `web/src` — verified round 12) |

Backend route evidence: `crates/server/src/lib.rs` (route assembly)
plus the per-family handler modules in `crates/server/src/`
(`auth_routes.rs`, `auth_extra_routes.rs`, `provider_extras_routes.rs`,
`cli_tools_extra_routes.rs`, `pxpipe_routes.rs`, `mcp_routes.rs`,
`missing_api_routes.rs`, `v1_extra_routes.rs`, …). Every endpoint
named in README/docs/skills is re-checked against that route table
by `node scripts/check-docs-routes.mjs` (round 22; also guards the
238-route / 358-handler / 171-catalog / 129-dispatch /
19-501-site counts — 15 precise + 4 raw, round-52 metric). The
round-12 oracle inventory (oracle 175 routes, method gaps 0, web
190 endpoints / 2 known non-routes, dispatch 129/129) is a dated
record: the oracle tree and its audit script are not in this repo,
so it cannot be re-run here.

---

## 2. 9Router capability checklist (behavioral reference only)

From the 9Router reference tree (not in this repo) (Next.js dashboard `src/app/(dashboard)/dashboard/**`,
~175 `src/app/api/**/route.js` handlers, `open-sse/` engine). Grouped as
capabilities, not UI to copy.

- [x] Password + OIDC + SAML SSO login (`api/auth/{login,logout,status,password,oidc/*,saml/*}`, `login/page.js`)
- [x] API-key management incl. per-key model allow/deny (`api/keys`, KeyAccessControls on endpoint page)
- [x] Provider CRUD: connections, OAuth flows, device-code, polling, token refresh, per-provider special routes
- [x] Credential auto-imports: cursor, kiro, zed, xiaomi-mimo, **commandcode**, iFlow cookie, GitLab PAT
- [x] Bulk imports: codex (`~/.codex`), grok-cli
- [x] **Web-login browser cookie capture** for web-cookie providers (`api/providers/web-login`, `open-sse/services/webLogin*.js`, `webIdentity.js`, `browserPool.js`, `virtualDisplay.js`)
- [x] Provider nodes / compatible models / passthrough models / custom headers (overrides) / suggested models / per-model & batch tests
- [x] Model registry controls: custom models, aliases, disabled, availability, favorites, catalog-sync, test/ping
- [x] Combos + vision adapter: CRUD, reorder, strategy, presets, test-model, per-combo health
- [x] Usage dashboard: stats/chart/history/daily/summary/providers/logs/request-logs/request-details/stream + per-connection quota resets (claude-reset, codex-reset-credits)
- [x] Quota tracker (ProviderLimits) + auto-ping schedule (`quotaAutoPing`, `quotaPingSchedule`)
- [x] Token saver / RTK (`open-sse/rtk/*`: filters, caveman, ponytail, pxpipe, headroom, autodetect, systemInject) + `/v1/compress`-style stats + Headroom proxy management
- [x] Translator playground (`api/translator/*` incl. console-logs stream, formats)
- [x] CLI-tools integration: ~28 tool config cards, per-tool settings endpoints, cowork MCP registry/tools, antigravity MITM alias, execute/run/help
- [x] Media providers: TTS/STT/embeddings/image/video kinds, per-kind combos, per-provider TTS voice catalogs, `/v1` media endpoints (speech, transcriptions, embeddings, images, videos, search, systemone, web/fetch, rerank, moderations)
- [x] MITM proxy config + cert generation
- [x] Proxy pools CRUD + relay deploy to **Vercel, Cloudflare, Deno, Netlify** (`api/proxy-pools/*-deploy`, `lib/network/netlifyRelay.js`)
- [x] Tunnel enable/disable + Tailscale install/enable/disable/check
- [x] PXPIPE status/health/stats/logs **plus install/start/stop/restart lifecycle** (`api/pxpipe/{install,restart,start,stop}`)
- [x] Headroom proxy lifecycle + extras + catch-all proxy (`api/headroom/*`)
- [x] Skills catalog page (static), console-log viewer, basic-chat (hidden), endpoint/key page, profile (password, machine ID, shutdown), pricing page, locale, tags, init, health, version(+update/shutdown)
- [x] In-app self-update UX (Sidebar update modal + `/api/version/update`; in-process Rust updater, no external updater daemon)
- [x] MCP marketplace modal + `/api/mcp/[plugin]/{sse,message}` plugin bridge (`browsermcp` native in-process since round 8, no `npx`)
- [x] Cloud sync / NineRemote (vestigial in this snapshot: `NineRemoteButton/PromoModal` + `dashboardGuard` lists `/api/cloud`, `/api/sts`, `/api/relay` but no `src/app/api/cloud` route dir exists)
- [x] Xiaomi MiMo **two** login surfaces: ECDH `authorize/poll-status/exchange` AND cookie-session `login/start`+`login/status` (`api/oauth/xiaomi-mimo/login/*`, `lib/mimoLoginSession.js`, `src/proxy.js` relay) — the modal uses the session flow
- [x] Simulation/mock mode: **not present** in this 9router snapshot (OpenProxy extra)
- [x] Observability logs endpoint, DB backups, payload rules, compression page, catalog-sync card, simulation mode: **OpenProxy extras** (no 9router counterpart found; no A2A endpoint exists in this repo)

---

## 3. Capability matrix

> **CLI column correction (round 22, verified against
> `crates/server/src/main.rs` + `crates/cli/src/commands.rs`
> `HELP`):** the shipped binary's CLI surface is only
> `settings update --check|--apply`, the `commands.rs` layer
> (`provider auto-import|bulk-import|lease-status|lease-connect`,
> `headroom …`, `pricing …`, `tags`, `mcp registry|tools`,
> `pool list|test|deploy`, `web-login status|start|cancel`,
> `media tts-voices`, `pxpipe …`), `--help`/`--version`, and
> internal subcommands (devin MCP bridge, MITM proxy child).
> Rows below whose CLI cell names anything else (`key`, `combo`,
> `usage`, `chat`, `auth`, `models`, `tool`, `sync`, `db`, …)
> describe the pre-rename oracle CLI, not this binary: those
> capabilities are dashboard/API only here. The capability and
> backend columns remain the claim; CLI cells not in the list
> above are superseded by this note.

| Capability | in-9router? | in-openproxy-UI? | backend-API-exists? | CLI-exists? | status |
|---|---|---|---|---|---|
| Password login / logout / status / sessions | yes | yes (`LoginPageClient`, Endpoint/Profile) | yes `auth.rs` | yes `cli/auth.rs` | covered |
| OIDC SSO | yes | yes | yes `auth/oidc` routes | partial (`auth` cmds; OIDC is server-side) | covered |
| SAML SSO | yes | yes | yes `auth/saml` routes | same | covered |
| Password reset | ops-only route | no UI (by design) | `auth.rs:142` hint + CLI | yes `auth reset-password` (`cli/mod.rs:841`) | intentional-diff |
| API keys CRUD + per-key model ACL | yes | yes (Endpoint page, `KeyAccessControls`) | yes `mod.rs:349-352`, `admin_items.rs` | yes `key` cmds | covered |
| Provider CRUD + connection test | yes | yes | yes `providers.rs`, `provider_validate.rs` | yes `provider` cmds | covered |
| OAuth start/callback/poll/device-code/refresh/status | yes | yes (`OAuthModal` + provider modals) | yes `oauth.rs:7759+` generic + specific | yes `provider oauth {start,poll,status,refresh}` (`cli/provider_oauth.rs`) | covered |
| Credential auto-imports (cursor/kiro/zed/xiaomi-mimo/commandcode/iflow/gitlab) | yes | yes | yes `oauth.rs` (commandcode `:7222-7293`, route `:7774`; kiro social `:7798-7802`) | yes `provider auto-import <cursor|zed|xiaomi-mimo|commandcode|kiro>` (`crates/cli/src/commands.rs`) | covered |
| Bulk imports codex/grok-cli | yes | yes (`BulkImport*Modal`) | yes `oauth.rs` routes | yes `provider bulk-import` (`commands.rs`) | covered |
| Web-login browser cookie capture | yes | **yes** — `WebLoginButton.tsx`, `WEB_LOGIN_PROVIDERS` (6 providers), wired in `ConnectionsCard.tsx:485,513`, `ProviderDetailPageClient.tsx:1774,1862`, `MediaProvidersKindIdPageClient.tsx:8` | yes `crates/server/src/web_login_routes.rs` (`/api/providers/web-login`) + `crates/auth/src/browser_capture.rs` (CDP capture) + browser pool in `crates/providers` | yes `web-login status|start|cancel` (`commands.rs`) | covered |
| Provider nodes / compatible / passthrough models | yes | yes | yes `provider_nodes.rs`, `models_custom.rs`, `provider_overrides.rs` | yes `provider node`, `models` cmds | covered |
| Custom headers (overrides) | yes | yes `CustomHeadersCard.tsx` | yes `provider_overrides.rs` → `/api/providers/{id}/overrides` | no dedicated CLI cmd in `commands.rs` | covered |
| Model controls: custom/alias/disabled/availability/favorites/catalog-sync/test | yes | yes | yes `models_*.rs`, `catalog_sync.rs`, `providers.rs:/api/models/test` | yes `models` cmds, `sync` cmd | covered |
| Combos + presets + health + test-model | yes | yes | yes `admin_items.rs`, `mod.rs:383-392` | yes `combo` cmds | covered |
| Usage dashboard (all tabs/charts/logs) | yes | yes | yes `usage.rs:147-174` incl. claude/codex reset | yes `usage`, `logs`, `quota` cmds | covered |
| Quota tracker + auto-ping schedule | yes | yes (`ProviderLimits`, `AutoPingScheduleModal`) | yes quota routes + `crates/usage/src/quota_schedule.rs`; IANA/DST resolution uses system TZif with embedded `tzdb` fallback + `iana-time-zone` local-zone detection (round 10 — Windows has no system zoneinfo, scheduling previously fell back there) | yes `quota` cmds | covered |
| Token saver / RTK / caveman / ponytail | yes | yes (`TokenSaverPageClient`) | yes `core/rtk/*`, settings keys | yes via `settings set --key rtkEnabled` + chat path uses headroom (`cli/mod.rs:1739+`) | covered |
| Headroom proxy lifecycle | yes | yes | yes `headroom.rs` (admin_local_only) | yes `headroom status|start|stop|restart|extras` (`commands.rs`) | covered |
| PXPIPE stats/health/logs | yes | yes | yes `crates/server/src/pxpipe_routes.rs` | yes `pxpipe` cmd | covered |
| PXPIPE install/start/stop/restart lifecycle | yes (`api/pxpipe/{install,start,stop,restart}`) | page exists but hidden-equivalent | yes — native `pxpipe` binary lifecycle (`pxpipe_routes.rs` + `openproxy_gateway::pxpipe_status::sidecar`: discover `PXPIPE_BIN`/`{data}/pxpipe/bin/pxpipe`/PATH, download, spawn, health, stop; **not** a Node sidecar) | partial | covered (live install unverified — see goal-dod-audit) |
| Compression stats page | n/a (extra) | yes | yes `usage.rs:/api/compression/stats` | via `usage`/`pxpipe` cmds (partial) | covered (OpenProxy extra) |
| Payload rules + system prompt | n/a (extra) | yes | yes `settings_payload_rules.rs` | via `settings` cmds | covered (extra) |
| Translator playground | yes | yes | yes `translator.rs` (load/save/translate/send/console-logs{,/stream}; no formats route) | yes `translator` cmd | covered |
| CLI-tools config (all ~28) | yes | yes (28/28 tool cards) | yes `cli_tools_routes.rs` + `cli_tools_extra_routes.rs` incl. cowork-mcp-registry/tools (20 `*-settings` routes, §1; no execute/run/help route) | yes `tool`, `connect`, `show` cmds | covered |
| Media providers UI (kinds, combos, detail, example cards) | yes | yes | yes `media_providers.rs` + per-provider TTS voice routes `:1347-1360` | yes `media` cmd | covered |
| TTS provider config completeness (selfhosted/gemini/xiaomi-mimo/ollama-local format) | yes | **yes** — `ttsProviders.ts:80,86-97,179,189` all present | yes `core/media/tts/*` | yes `media tts` | covered (was G4 — landed) |
| `/v1` media endpoints (speech/transcriptions/embeddings/images/videos/search/systemone/web-fetch/voices) | yes | n/a (API surface) + used by example cards | yes, routes in `crates/server/src/lib.rs`; **no `/v1/rerank` or `/v1/moderations` route exists** (oracle-only) | `media tts-voices` only | covered (rerank/moderations absent) |
| Gemini Live STT | yes (v0.5.104+) | via STT example card | yes `stt_gemini_live.rs` | via `media stt` | covered |
| MITM proxy | yes | yes | yes `mitm_config.rs` | yes `mitm` cmd | covered |
| Proxy pools CRUD + per-pool test | yes | yes | yes `mod.rs:393-396`, `mitm_config.rs` test route | yes `pool` cmds | covered |
| Proxy-pool relay deploy: Vercel/Cloudflare/Deno | yes | yes | yes `mitm_config.rs` routes | yes `pool deploy <vercel|cloudflare|deno|netlify>` (`commands.rs`) | covered |
| Proxy-pool relay deploy: **Netlify** | yes | **yes** — `ProxyPoolsPageClient.tsx:466` + form `:1068` | yes `mitm_config.rs:1501+` `/api/proxy-pools/netlify-deploy` | yes `pool deploy netlify` (`commands.rs`) | covered (was G2 — landed) |
| Tunnel + Tailscale lifecycle | yes | yes (Endpoint page) | yes `tunnel.rs` (loopback-guarded) | yes `tunnel` cmds | covered |
| Console log + observability | yes | yes | `/api/translator/console-logs{,/stream}`, `GET /api/observability/logs` | no | covered |
| Skills catalog | yes | yes (static, same approach) | n/a static | n/a | covered |
| Basic chat (hidden page) | yes | yes | yes `/api/dashboard/chat/completions` | yes `chat` cmd | covered |
| Pricing page | yes | yes | yes `pricing.rs:/api/pricing` | via `settings`/`usage` (partial) | covered |
| Tags | yes | via shared utils | yes `tags.rs` | yes `tags` (`commands.rs`) | covered |
| Locale | yes | yes (i18n runtime) | yes `locale.rs` | yes `settings locale` | covered |
| DB export/import/settings-database | yes (`settings/database`) | yes (Profile) + dedicated `/dashboard/db-backups` | yes `db_backups.rs`, `mod.rs:408-410` | yes `db` cmds | covered (OpenProxy UI richer) |
| Cloud sync / NineRemote | vestigial | promo modal only; dead client files **removed** (`web/src/shared/services/` now only `initializeApp.ts`, `quotaPingSchedule.ts`) | only `GET /api/init` (returns `Initialized`); **no cloud-sync routes exist** | no | intentional-diff (promo only) |
| MCP marketplace + plugin bridge | yes | yes (`McpMarketplaceModal` in CoworkToolCard) | yes `crates/server/src/mcp_routes.rs` + `crates/mcp/`; `browsermcp` is a **native in-process** MCP server (`crates/mcp/src/browsermcp.rs`, all 10 oracle tools over pooled Chromium CDP, round 8) — no `npx`/Node in the product path; parity gap: pooled isolated profile, not the user's running Chrome tabs/logins | yes `mcp registry|tools` (`commands.rs`) | covered |
| MCP server (openproxy as MCP server) | no | n/a | no standalone MCP-server endpoint; `crates/mcp/` is the browsermcp/cowork plugin bridge above | no CLI cmd in `commands.rs` | not present as a separate surface |
| A2A agent protocol | no | n/a | no A2A code or route in this repo | no | not present |
| Simulation/mock mode (`/api/mock/status`, SimulationModeToggle) | no | yes | yes `providers.rs:/api/mock/status`, `core/simulation/*` | no CLI cmd in `commands.rs` | covered (OpenProxy extra) |
| Guardrails | no | n/a | no guardrails module (only a refusal/guardrail stop-reason regex in `crates/js-values`) | no | not present |
| In-app self-update UX | yes (Sidebar modal + updater status port) | yes — informational modal (CLI `settings update --check/--apply` + release notes); dead updater polling removed 2026-12-12 | `/api/version/update` handled by the in-process Rust updater (`misc_routes::apply_update`); dead Node-spawn updater path deleted round 7; version unified at 0.3.0 (`Cargo.toml`, `web/package.json`) with a GitHub-releases update feed; no Node updater daemon | yes `settings update --check/--apply` | covered (see gap U2) |
| Xiaomi MiMo session login (`login/start` + `login/status`) | yes — used by 9router `XiaomiMimoAuthModal.js` | yes — region-picker Browser Login branch in `XiaomiMimoAuthModal.tsx` (2026-12-12) | yes `crates/server/src/xiaomi_mimo_routes.rs` login/start+status + cookie-relay middleware | no | covered (live login unverified; see gap U1) |
| Password/session management UI extras | yes | yes | `/api/auth/{status,login,logout,password}`; logout revokes sessions via token-epoch bump; no sessions-list or user endpoint | no | covered (no session-list API) |
| Web-cookie DOM chat (gemini-web / muse-web) | yes (Playwright DOM automation) | via provider connection (web-login) | yes — DOM automation on a pooled browser lease (`crates/server/src/precise_dispatch.rs` `dom_lease`, `crates/providers/src/dom_web.rs`); chat dispatch 129/129 transport providers (round 7) | via `chat` cmd | covered (fixture-proven; live sites unverified) |
| ChatGPT-web Turnstile challenge | yes (browser turn) | via provider connection | yes — oracle browser-turn fallback via pooled CDP, enforcement token minted and used in-page, never leaves the page (`crates/providers/src/dom_web.rs`, round 8); no browser/cookie keeps precise 501; attachment browser turns implemented round 11 (fixture-proven) | via `chat` cmd | covered (fixture-proven; live chatgpt.com unclaimed) |
| Cursor AgentService bidi / devin MCP bridge | yes | n/a (API surface) | yes `crates/providers/src/cursor_agent.rs`, `crates/providers/src/devin_mcp_bridge.rs` (round 7, mock-proven) | via `chat` cmd | covered |
| `/v1/models` capabilities + per-key filtering | yes | yes (key-access controls) | yes `crates/server/src/key_access.rs` + models routes; disallowed model → 403 (round 4) | yes `models`/`key` cmds | covered |

---

## 4. Updated gap list

### Resolved since the stale docs — do NOT re-add

| Old gap | Verified landed at |
|---|---|
| G1 Web-login | `web/src/components/providers/WebLoginButton.tsx` (full port, `WEB_LOGIN_PROVIDERS` 6 providers); backend `crates/server/src/web_login_routes.rs` + browser pool in `crates/providers`; wired in `ConnectionsCard.tsx`, `ProviderDetailPageClient.tsx`, `MediaProvidersKindIdPageClient.tsx` |
| G2 Netlify deploy | UI `ProxyPoolsPageClient.tsx:46,378,463-469,775,1054-1069`; backend `crates/server/src/proxy_pools_routes.rs` (`/api/proxy-pools/netlify-deploy`) |
| G3 CommandCode auto-import | UI `AddApiKeyModal.tsx:79-90,379-389`; backend `crates/server/src/oauth_routes.rs` / `generic_oauth_routes.rs` |
| G4 TTS config | `ttsProviders.ts`: `selfhosted-tts`:80, `ollama-local` `defaultFormat/formatOptions`:86-97, `gemini`:179-187, `xiaomi-mimo`:189-199 |
| Dead cloud-sync client code | `web/src/shared/services/` contains only `initializeApp.ts` + `quotaPingSchedule.ts`; `NineRemoteButton` removed, only `NineRemotePromoModal` remains (`Sidebar.tsx:404`) |
| `ollama-local` TTS format fields | restored — `ttsProviders.ts:96-97` |

### Remaining / new gaps

**U1. Xiaomi MiMo session login (`login/start` + `login/status`) — IMPLEMENTED 2026-12-12 (parity)**
- 9router: `api/oauth/xiaomi-mimo/login/{start,status}/route.js`,
  `src/lib/mimoLoginSession.js`, `src/proxy.js` (cookie-relay), used by
  `XiaomiMimoAuthModal.js:131-172` ("Browser Login — No Desktop required",
  region cluster picker, weekly-quota credential via `mimoPassToken`).
- OpenProxy (pre-fix state, historical): `XiaomiMimoAuthModal.tsx` called
  only the ECDH platform flow; there were no `login/*` handlers and no
  `mimoLoginSession`/proxy-relay equivalent.
- Resolved by parity requirement (owner correction 2026-12-12, no
  intentional-diff): Rust `xiaomi_mimo_routes.rs` login/start+status +
  cookie-relay middleware, region-picker Browser Login branch in
  `XiaomiMimoAuthModal.tsx`, passToken persisted via api-key import.
  Mocked E2E verified; live Xiaomi login untested (no real credentials).

**U2. In-app update UX — FIXED 2026-12-12**
- `Sidebar.tsx:114-164`: on `hasUpdate` it POSTs `/api/version/update`
  (Rust returns HTTP 200 `{success:false, message:"…handled by the Rust
  binary"}`, `mod.rs:537-546`), then treats `res.ok` as success →
  `setIsDisconnected(true)` and polls a dead updater status port
  (`UPDATER_CONFIG.statusPort`, `config.ts:22`). No Rust updater daemon
  exists; CLI has `settings update --check/--apply` instead.
- Fixed: Sidebar modal is informational (CLI `settings update
  --check/--apply`, implemented in server binary, + release notes); dead
  updater polling/disconnected overlay removed. Web tests 39/39.

**U3. PXPIPE lifecycle management — IMPLEMENTED 2026-12-12 (native binary)**
- Rust PXPIPE routes manage install/start/stop/restart/health via the
  native `pxpipe` binary (`openproxy_gateway::pxpipe_status::sidecar`
  discovery/download/spawn; supersedes the earlier Node-sidecar
  description in this file). Remaining: live install/health against
  a real pxpipe binary is unverified (goal-dod-audit clause 8).

**U4. Static provider catalog drift risk — GUARDED 2026-12-12**
- `web/src/shared/constants/providers.ts` is hand-maintained while the Rust
  catalogs (`crates/providers/providers.json`: 129 transport providers +
  `crates/providers/service-providers.json`: 42 service providers = 171)
  are the source of truth; 9router derives UI metadata from its registry
  at runtime. The build-time guard now exists:
  `web/scripts/check-provider-catalog.mjs` (`pnpm check:providers`)
  fails on drift either way, with a 2-entry UI-only allowlist
  (qwen deprecated-upstream, topaz media-no-config) that itself fails
  if it goes stale. UI catalog: 173 entries.

**U5. CLI coverage UNKNOWNs for agent-first parity — RESOLVED round 5, re-verified round 12**
- The round-5 CLI command layer (`crates/cli/src/commands.rs`,
  dispatched from `crates/server/src/main.rs`, listed in `--help`)
  covers exactly these: `web-login status|start|cancel`,
  `pool deploy <vercel|cloudflare|deno|netlify>`,
  `media tts-voices [provider]`, `pxpipe
  status|health|stats|logs|start|stop|restart|install`,
  `mcp registry|tools`, plus provider auto/bulk-import + lease,
  headroom, pricing, tags. Each maps to one existing backend route;
  no invented endpoints.

### Verified NOT missing (spot-checks against source)

- Every `/api/*` path literal extracted from `web/src` resolves to a Rust
  route (full fetch-inventory diffed against `mod.rs` + module `routes()`).
- All 9router dashboard pages have OpenProxy counterparts; OpenProxy adds
  `db-backups`, `compression`, `payload-rules`.
- OAuth surface is a superset of 9router's (adds lease-status/connect,
  start/stop-proxy, register-session, poll-status generics).

---

## 5. Recommendations (ordered by user impact)

1. **U1 — Xiaomi MiMo session login**: DONE 2026-12-12 (parity;
   live login still needs a real-credential browser run).
2. **U2 — Update UX**: DONE 2026-12-12 (informational modal + CLI).
3. **U5 — CLI parity audit**: DONE round 5 (command layer above);
   re-verified round 12 against `crates/cli/src/commands.rs`.
4. **U4 — Catalog drift guard**: DONE — `web/scripts/check-provider-catalog.mjs`
   (`pnpm check:providers`), 171 Rust / 173 UI, allowlist 2.
5. **U3 — PXPIPE lifecycle**: DONE 2026-12-12 via native-binary lifecycle.
