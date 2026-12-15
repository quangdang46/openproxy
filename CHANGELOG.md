# Changelog

All notable changes to OpenProxy are recorded here. Per-release
notes live in [`docs/releases/`](docs/releases/).

## Unreleased

No release is tagged yet: `v0.3.0` exists only as the workspace
version (`Cargo.toml`, mirrored in `web/package.json`) and as
draft notes in [docs/releases/v0.3.0.md](docs/releases/v0.3.0.md).
Tagging is an owner decision. Everything below is unreleased
work on `main` toward that first Rust release line.

### Added

- The Rust rebuild of the 9Router JavaScript backend is now the
  product in this repo: 14 Rust crates under `crates/` serve the
  Astro dashboard in `web/` from one binary (`openproxy-server`),
  with no Node.js backend runtime and no N-API dependency.
  Provider catalog 171/173 UI entries (129 transport + 42 service
  Rust providers; qwen/topaz allowlisted), chat dispatch wired
  129/129 transport providers, 238 registered routes
  (`node scripts/check-docs-routes.mjs`).
- Compatibility surfaces: `/v1/chat/completions`, `/v1/responses`,
  `/v1/messages` (streaming, count_tokens), `/v1beta`,
  `/v1/models` with capabilities + per-key filtering, embeddings,
  images, audio, search, web fetch, Ollama-shaped `/v1/api/chat`.
- Auth breadth: password + sessions, OIDC, SAML (incl. encrypted
  assertions), generic OAuth for 28 providers, credential
  auto-imports (incl. Xiaomi MiMo cookie-session login), browser
  web-login cookie capture via pooled CDP Chromium.
- Native in-process `browsermcp` MCP server (10 tools); MITM
  proxy, proxy pools with relay deploy, tunnel/Tailscale
  lifecycle, PXPIPE/headroom management, quota auto-ping, DB
  backup export/import/restore, self-update, CLI command layer.
- Repo-root `install.sh` for GitHub release artifacts (Linux
  x86_64/aarch64, macOS Apple Silicon; SHA256-verified, no sudo).
  No Windows installer; macOS/Windows binaries are unsigned.
  Dry-run verified against a fake release (RC checklist
  `docs/releases/rc-checklist.md`, round 41); round 42
  hardened it with staged-temp cleanup traps
  (EXIT/INT/TERM/HUP), stage-before-rename with `VERSION`
  last, and a fake-release harness
  (`tests/install.test.sh`, 452/452 under dash + bash,
  incl. simulated disk-full at every phase); unusable
  until a real release is published.
- Request observability (round 23): `x-request-id` honored or
  generated and echoed on every response, failures-only
  structured access log (`OPENPROXY_ACCESS_LOG`), and secret
  redaction at log sites and in central error envelopes.
- Guards wired into checks: provider-catalog drift, docs-vs-routes
  (`scripts/check-docs-routes.mjs`), icon-subset completeness,
  i18n core completeness (`check:i18n`), and shrink-only
  hardcoded-string ratchets for JSX text / ternary-logical /
  attribute-branch strings (`check:jsx-text`), Astro template
  text + script/meta/frontmatter residuals (`check:astro-text`),
  and branch/template/concat/static/imperative/position/
  word/call/className residuals (`check:i18n-residual`),
  all in the web `pnpm test` chain.
- `CONTRIBUTING.md` and `SECURITY.md` (round 31); perf-guard
  p95 regression check with checked-in baseline
  (`scripts/perf-guard.mjs`, round 32).

### Changed

- Round 54: duplicate embedded JSON removed from the binary
  (144,040 B of re-embedded provider/pricing tables; single
  parsed copy per table, +3 identity tests); perf-guard now
  seeds `enabledModels` so `/v1/models` actually hits the body
  cache and measures wire bytes (baseline p50 48.36 -> 0.83 ms,
  15,225 B gzip; wire-bytes regression check added); final
  Definition-of-Done audit (local parity complete, remaining
  items are owner/live/Windows/tag); 18 unused web
  dependencies removed incl. optional `better-sqlite3`
  (N-API) and eslint, astro `site` placeholder and package
  description corrected.
- Round 53: SSE translator line buffers capped at 32 MiB
  (`SseLineBuffer`/`SseByteLineBuffer`; oversize surfaces as an
  error, never silent truncation, no clean `[DONE]` on failure)
  plus remaining unbounded body reads bounded; SAML SP cert
  serial DER encoding fixed to minimal form (non-minimal serial
  in ~1/512 generated certs was rejected by strict parsers;
  persisted bad/mismatched pairs now regenerate); SSRF/redirect
  hardening for upstream-supplied download URLs (grok video,
  fal.ai status/response, veo artifact: https + pinned per-hop
  resolution, credentials/cookies scoped to origin host);
  Windows drive-segment/NTFS-ADS traversal spellings rejected;
  qoder multipart header params sanitized; dead cli-tools barrel
  removed.
- Round 52: i18n residual call/word baselines promoted to 0
  (core 2,878 -> 2,895 keys x 34 locales; every residual tier
  now 0); upstream HTTP body reads bounded via shared
  `openproxy_core::upstream_body` caps (32 MiB JSON/text,
  128 MiB media, 256 MiB downloads; over-cap surfaces as an
  error through existing error paths, never silent truncation);
  cursor AgentService pending frame buffer capped at 32 MiB and
  credential-helper `run_capture` drains both pipes concurrently
  (no pipe deadlock).
- Docs guard metric (round 52): the 501 construction-site count
  in `scripts/check-docs-routes.mjs` now also counts the 4 raw
  numeric-`501` constructions outside the
  `StatusCode::NOT_IMPLEMENTED` spelling (cursor MITM
  `write_simple_response`, precise-media fallback, ChatGPT
  Turnstile, local-device TTS), so the guarded total is 19
  textual sites = 15 precise + 4 raw, each pinned separately.
  Metric/docs only; no behavior or trigger-path change.
- Performance: `/v1/models` exact-key snapshot cache
  (~350 ms/call -> ~1.7 ms/call), shared pooled upstream client,
  WAL + batched/group-commit usage writes (4 transactions/chat
  -> 1 batched transaction, round 23), web dist -56% (subset
  icon font, slim Monaco, chunk split, round 22),
  `/v1/models` ETag/`304` + precompressed gzip (~513 KB ->
  ~15 KB) and `TCP_NODELAY` on accepted sockets (streaming
  p95 68 ms -> 2.9 ms, round 33); ETag/gzip extended to the
  other large JSON endpoints (`/api/models` ~399 KB ->
  ~35 KB, `/v1beta/models` ~321 KB -> ~23 KB,
  `/api/catalog` ~100 KB -> ~14 KB; auth precedes `304`,
  credential paths excluded, round 34) behind a bounded LRU
  gzip cache (32 entries, 8 MiB, round 35); web code-split
  fix so pages stop downloading recharts up front (initial
  JS login 953 KB -> 249 KB, -74%, round 35); Monaco
  workers minified (1,032,457 -> 805,027 B, -22%) and dead
  global CSS dropped (round 36); boxed the four most-cloned
  attempt futures, release binary 42,836,864 ->
  39,734,784 B (-3,102,080, -7.2%; gzip -6.6%, round 38);
  four more clone-heavy futures boxed round 39; cold release
  measurement round 40: 39,428,352 B (37.60 MiB, gzip -9
  16,520,915 B), -306,432 B vs round 38, -6.62% vs the
  round-30 baseline; round 41 boxed the audio speech/
  transcription attempt futures: 38,529,792 B (36.75 MiB,
  -898,560 B, -2.28%, reproduced on a second release
  build). Round 42 measured boxing the oauth/models/
  embeddings clone candidates and reverted it (every
  combination grew the binary; baseline reproduced
  exactly).
- Dependencies: Rust vulnerabilities 16 -> 0 and web advisories
  154 -> 0 (Astro 7, monaco 0.58, rsa 0.10, x25519-dalek 3);
  chrono removed entirely (internal `core::time_compat`), so
  the dependency audit is 0 vulnerabilities / 0 warnings, with
  yanked crates 0/326 checked (round 31) and a compatible
  refresh applied round 32 (`hyper-util` 0.1.22 held for its
  HTTP/2-preface behavior change); audit re-run fresh
  round 41 (advisory DB refreshed to 2026-12-14, 340
  crates): Rust 0 vulnerabilities / 0 warnings / 0 yanked
  (326/326 external crates present in the live index),
  web 0 advisories across 659 package versions, SBOM
  unchanged at 999 components (round-41 record). Round 54
  removed 18 unused web dependencies; audit re-run fresh
  round 55 (2026-12-15, advisory DB 1,651 advisories):
  Rust 0 vulnerabilities / 0 warnings / 0 yanked
  (326/326 external crates present, checksums match),
  web 0 advisories via OSV over 422 package versions
  (npm audit endpoints policy-blocked in sandbox; re-run
  `pnpm audit` unblocked at tag time), SBOM regenerated
  at 762 components / 1,640 edges. See
  `docs/dependency-audit.md`.
- Dashboard accessibility/i18n (rounds 23–55): AA contrast sweep
  (all hues >=4.5:1 worst-case light/dark) and i18n complete
  for the current key set: all 34 locale files carry the full
  2,917-key union (2,917/2,917, core floor pinned at 2,917
  round 55; 2,895 round 52; 720 round 33, 800 round 34, 880 round 35,
  960 round 36, 1,040 round 37, 1,120 round 38, 1,200
  round 39, 1,317 round 40, 1,543 round 42, 1,648 round 43,
  1,663 round 44, 1,847 round 45, 2,136 round 46,
  2,228 round 47, 2,444 round 48, 2,748 round 49,
  2,839 round 50, 2,878 round 51, 2,895 round 52).
  Round 40 also fixed the pricing count-wait flake at
  the root: the i18n runtime reverted React's in-place text-node updates to
  stale placeholders; it now adopts app-updated nodes
  (+4 regression tests). Round 41 taught the runtime to
  translate attributes (placeholder/title/aria-label/alt,
  never `value`) with the same adoption semantics
  (+8 tests); round 42 promoted all 226 static attribute
  strings to core keys (175 translated x34 locales, 51
  example/technical identical by design) and wrapped the
  Monaco editor in `data-i18n-skip` (+5 tests); round 43
  promoted the 105 object-prop strings the same way
  (86 translated, 19 unit/proper/technical identical by
  design; `check:i18n` now scans `label:`/`title:`
  object-prop literals too) and gave Monaco a
  skip-past-editor link plus per-step editor aria labels
  in the translator. Round 44 localized the composed Monaco
  skip-link strings (core 1,648 -> 1,663) and added a JSX
  text-node scan that pinned 424 hardcoded literals in a
  shrink-only baseline; round 45 promoted 184 of them
  (baseline 424 -> 240, core 1,663 -> 1,847) and pinned the
  newly scanned residuals (95 ternary/logical strings,
  4 Astro template strings); round 46 promoted a further
  148 JSX literals (baseline 240 -> 92, still English
  fallback) and all of the ternary/logical, Astro, and
  46 attribute-branch strings (those baselines empty),
  core 1,847 -> 2,136 in all 34 locales; round 47 promoted
  the last 92 JSX literals (baseline 92 -> 0, core
  2,136 -> 2,228) and added residual scans pinning
  90 branch + 175 template + 4 concat patterns
  (`check:i18n-residual`) and 11 Astro
  script/meta/frontmatter literals (`check:astro-text`)
  in shrink-only baselines; round 48 promoted all 90 branch,
  4 concat and 11 Astro-residual strings (those baselines
  empty), restructured 128 of 175 template patterns
  (baseline 47), core 2,228 -> 2,444, and expanded the
  residual scan to static (291 pinned) and imperative
  (55 pinned) copy positions; round 49 restructured all
  47 template patterns to full-sentence placeholder keys
  (`translate()` `{n}` substitution, placeholder-parity
  guard), promoted/restructured all 55 imperative strings
  (template/imperative baselines 0), promoted 200 static
  strings (baseline 291 -> 91), raised core 2,444 -> 2,748
  (+304 keys x 34 locales); round 50 promoted the final 91
  static strings (baseline 0, core 2,839) and added a
  return/var/assignment position tier pinning 39 (console
  inventoried dev-only, ungated); round 51 promoted all
  39 position strings (baseline 0, core 2,878), expanded
  the Astro frontmatter scan, and added word/call/className
  residual tiers pinning 2/16/0; round 52 promoted those
  last call/word literals (baselines 0, core 2,895); round
  55 audited the remaining unscanned positions
  (single-word/generic-call/nested/frontmatter), extended
  the word/call/className guards, added a nested
  call-argument tier and `.astro`-frontmatter scanning,
  promoted 22 strings (core 2,917), so every scanned
  residual tier is empty (enum/key-token single words
  outside label/format helpers deliberately unscanned;
  console strings inventoried dev-only).
- Dead code removed across rounds (superseded web components,
  unused exports, `web/open-sse` JS copies, dead Node updater;
  round 43 final sweep removed dead anchors and stale seam
  comments, leaving TODO/FIXME/UNKNOWN markers at 0).

### Fixed

- Backup-import wipe guard; consistent fsynced DB backup
  snapshot with restore keeping config scopes (crash-simulation
  tests, round 22); data-dir secret consistency with safe legacy
  secret copy.
- Fuzz/property findings: JSON depth limits (incl. upstream
  responses), SAML amplification cap, backup restore
  wipe/duplicate/depth, OIDC fetch size cap, rotation overflow.
- Translator parity residuals, xAI 400 handling, 57 missing
  provider logos, Google Fonts runtime fetch removed.
- Usage dedupe mirrors, quota providers shape, and real
  `databasePath` (round 32).
- E2E harness artifact isolation: server runs in a temp cwd so
  `logs/translator/*` no longer leaks into the repo (`logs/`
  gitignored), and the pricing check asserts every stage
  instead of masking failures behind modal defaults
  (round 38). Round 39: the pricing count-wait flake recurred
  on two runs (182/183; stage named by the round-38
  assertions) before a clean third run, and `waitBodyRe`
  failures now include the body head so the next recurrence
  is diagnosable; a root-cause fix is round-40 work, not
  claimed here.

### Security

- CSPRNG dashboard/session secrets, `requireApiKey` enforcement,
  SSO test endpoints auth-gated (round 24), exact public-route
  allowlist deny-by-default (rounds 25–26,
  `docs/public-routes-audit.md`),
  SSRF guard with IP pinning, slowloris header timeout (30 s
  default) + connection cap (1024 default) on the main, MITM,
  and OAuth-callback listeners, bounded sidecar/CDP/MCP spawns
  with process-group tree kill, logout session revocation via
  token-epoch bump, 413 on oversized bodies, strict CLI arg
  parsing, oracle-shaped error envelopes. Rounds 35–36:
  security headers (nosniff, `Referrer-Policy: same-origin`,
  `X-Frame-Options: SAMEORIGIN` on HTML), CORS preflight
  fixed on the public-LLM surface, `x-forwarded-host`/`proto`
  honored only from a trusted hop, cross-site
  `Sec-Fetch-Site` mutations on `/api/*` rejected with 403,
  and `Content-Security-Policy-Report-Only` on HTML
  (enforcement pending soak; `docs/csp-rollout.md`).
  Rounds 37–38: a second report-only policy carrying
  inline-script `sha256-` hashes (phase 2, enforcement
  still off), enforcing confinement CSP on proxied
  headroom HTML with own-cookie/`x-9r-*` headers no
  longer forwarded upstream and upstream `Set-Cookie`
  dropped (`docs/headroom-isolation.md`), and a full-dist
  CSP soak sweep (249/249 pages; dist-wide hash union
  fixes 250 cross-page soft-navigation violations; OAuth
  callback listeners now stamp both report-only
  policies). Round 39: `callback.html` opts out of
  ClientRouter, closing the latent `data:`-module CSP
  finding without adding `data:` to `script-src`
  (`docs/csp-rollout.md` finding 3).

### Verification (unreleased, local; CI/CD ignored per owner)

- Latest recorded verify (round 55, 2026-12-15):
  workspace tests 2104 passed / 0 failed / 8 ignored
  (2103 round 54, 2100 round 53, 2083 round 52, 2073 round 51),
  web tests 179/179 (178/178 rounds 51–54, 162/162 round 50)
  (157 round 49, 156 round 48, 151 round 47, 137 round 46,
  99 round 43, 93 round 42, 80 round 40), Astro build 249 pages,
  E2E 186 checks (185/185 skip-build; 184 through round 43),
  live-mock E2E 21/21 direct + 21/21 relay, i18n
  2,917/2,917 in all 34 locale files with every residual
  baseline (JSX-text/ternary/Astro/attribute-branch,
  branch/concat/Astro-residual, template/imperative/static/
  position/word/call/className/nested) at 0 (round 55),
  perf-guard 8/8 (baseline unchanged, no drift on
  re-run), install harness
  452/452, CSP soak sweep 249/249 pages (round-38 sweep;
  round 39 removed the callback latent), release binary
  38,529,792 B (36.75 MiB, round-41 audio-future boxing;
  round-42 clone candidates measured and reverted; not
  re-measured after the round-54 embedded-JSON dedup
  removed 144,040 B of duplicate tables).
  Round 55 also replaced 6 literal NUL bytes in
  `crates/core/src/aws_sigv4.rs` sentinel strings with
  `\0` escapes (identical runtime values, +1 regression
  test) and re-ran the dependency audit/SBOM fresh
  (see Dependencies above).
- Round 51 also capped upstream decompression at 32 MiB
  (zip-bomb guard, providers crate) and hardened the Astro
  i18n guard (expression children, extra script sinks,
  style/input-value strings; zero eligible in tree).
- Live evidence is narrow: one real OpenAI-compatible provider
  passed 21/21 end-to-end checks on 2026-12-13 (owner-supplied
  key, not recorded); other providers/IdPs/MITM/tunnel are
  mock/fixture-proven only. See `docs/feature-test-matrix.md`
  and the draft v0.3.0 notes for current counts and limitations.
