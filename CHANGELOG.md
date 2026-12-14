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
  Dry-run verified against a fake release; unusable until a real
  release is published.
- Request observability (round 23): `x-request-id` honored or
  generated and echoed on every response, failures-only
  structured access log (`OPENPROXY_ACCESS_LOG`), and secret
  redaction at log sites and in central error envelopes.
- Guards wired into checks: provider-catalog drift, docs-vs-routes
  (`scripts/check-docs-routes.mjs`), icon-subset completeness,
  and i18n core completeness (`check:i18n`).
- `CONTRIBUTING.md` and `SECURITY.md` (round 31); perf-guard
  p95 regression check with checked-in baseline
  (`scripts/perf-guard.mjs`, round 32).

### Changed

- Performance: `/v1/models` exact-key snapshot cache
  (~350 ms/call -> ~1.7 ms/call), shared pooled upstream client,
  WAL + batched/group-commit usage writes (4 transactions/chat
  -> 1 batched transaction, round 23), web dist -56% (subset
  icon font, slim Monaco, chunk split, round 22),
  `/v1/models` ETag/`304` + precompressed gzip (~513 KB ->
  ~15 KB) and `TCP_NODELAY` on accepted sockets (streaming
  p95 68 ms -> 2.9 ms, round 33).
- Dependencies: Rust vulnerabilities 16 -> 0 and web advisories
  154 -> 0 (Astro 7, monaco 0.58, rsa 0.10, x25519-dalek 3);
  chrono removed entirely (internal `core::time_compat`), so
  the dependency audit is 0 vulnerabilities / 0 warnings, with
  yanked crates 0/326 checked (round 31) and a compatible
  refresh applied round 32 (`hyper-util` 0.1.22 held for its
  HTTP/2-preface behavior change). See
  `docs/dependency-audit.md`.
- Dashboard accessibility/i18n (rounds 23–33): AA contrast sweep
  (all hues >=4.5:1 worst-case light/dark) and a pinned 720-key
  i18n core translated into all 34 locale files (720/720;
  560 round 31, 640 round 32);
  the extended tier (1,317-key union) is complete for fa, km,
  pt-BR, th, and zh-CN (1,317/1,317) and core-only elsewhere.
- Dead code removed across rounds (superseded web components,
  unused exports, `web/open-sse` JS copies, dead Node updater).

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
  parsing, oracle-shaped error envelopes.

### Verification (unreleased, local; CI/CD ignored per owner)

- Latest recorded verify (round 33, 2026-12-14, at `9654114`):
  workspace tests 2038 passed / 0 failed / 8 ignored (2032/0/7
  round 32, 2031/0/7 round 31), web tests 73/73, E2E 184 checks
  (170 round 32, 151 round 31), live-mock E2E 21/21, i18n core
  720/720.
- Live evidence is narrow: one real OpenAI-compatible provider
  passed 21/21 end-to-end checks on 2026-12-13 (owner-supplied
  key, not recorded); other providers/IdPs/MITM/tunnel are
  mock/fixture-proven only. See `docs/feature-test-matrix.md`
  and the draft v0.3.0 notes for current counts and limitations.
