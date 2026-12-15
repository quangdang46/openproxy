<p align="center">
  <img src="openproxy_illustration.webp" alt="OpenProxy — local AI router. Many providers. Auto-fallback.">
</p>

# OpenProxy

OpenProxy is a local AI gateway + dashboard: an
OpenAI/Anthropic/Gemini-compatible API (`/v1`, `/v1beta`) fronting
many providers, with a web dashboard for providers, combos, API
keys, usage, OAuth/web-login accounts, and CLI-tool configuration.

The backend is Rust (`crates/`, binary `openproxy-server`); the
dashboard is a static Astro app (`web/`) served by the same binary
on one port. No Node.js runtime and no N-API dependency are needed
to run the product.

## Features

- **Compatible APIs** — `/v1/chat/completions` (streaming + tool
  calling), `/v1/responses`, `/v1/messages`, `/v1/models`,
  embeddings, images, audio, search, web fetch, and Gemini-style
  `/v1beta` generateContent.
- **Providers & routing** — a large provider catalog (171 of 173
  catalog entries wired; see Limitations), custom
  OpenAI/Anthropic-compatible provider nodes, combos with fallback
  and account rotation, per-key model access control.
- **Accounts & auth** — dashboard password login, OIDC and SAML
  SSO, OAuth/device-code and web-login (cookie-session) provider
  accounts, API keys with usage tracking and quotas.
- **Dashboard** — providers, combos, usage, translator, CLI tools,
  proxy pools, MITM, tunnel, backups, and settings, served by the
  Rust binary itself.
- **Extras** — native in-process `browsermcp` MCP server driving a
  pooled Chromium over CDP, quota scheduling with embedded tzdata,
  DB backup/restore.

Feature-by-feature test evidence lives in
[docs/feature-test-matrix.md](docs/feature-test-matrix.md) and
[docs/feature-matrix.md](docs/feature-matrix.md).

## Quick start (install script, Linux / macOS Apple Silicon)

> **No GitHub release is published yet** (v0.3.0 is not tagged), so
> this installer currently stops with a clear "no published
> release" error. It becomes usable as soon as the first release
> is cut; until then use Docker or build from source below.

```sh
curl -fsSL https://raw.githubusercontent.com/quangdang46/openproxy/main/install.sh | sh
INITIAL_PASSWORD='<redacted>' openproxy-server --port 4623
# dashboard + API: http://127.0.0.1:4623
```

The installer downloads the release binary for your platform
(`openproxy-server-linux-x86_64`, `-linux-aarch64`, or
`-macos-aarch64`) plus the dashboard tarball from this repo's
GitHub releases, verifies both against the release `SHA256SUMS`,
and installs without sudo into `~/.local/share/openproxy` with an
`openproxy-server` command in `~/.local/bin` (override with
`OPENPROXY_INSTALL_DIR` / `OPENPROXY_BIN_DIR`; pin a version with
`--version X.Y.Z`, preview with `--dry-run`). Re-running it
upgrades in place. Windows and macOS Intel have no installable
asset — see
[docs/build-and-release.md](docs/build-and-release.md#install-from-a-github-release-installsh)
for the manual-download, Docker, and from-source options.

## Quick start (Docker)

```sh
cp .env.example .env   # set INITIAL_PASSWORD
docker compose up -d --build
# dashboard + API: http://127.0.0.1:4623
curl http://127.0.0.1:4623/api/health   # {"ok":true}
```

## Quick start (from source)

Prerequisites: Rust stable ≥ 1.97, Node ≥ 22.23.4 + pnpm 10 (dashboard
build only), and CMake + Perl + a C/C++ compiler (the grok TLS
client compiles BoringSSL; Windows also needs NASM). Per-OS details:
[docs/build-and-release.md](docs/build-and-release.md).

```sh
cd web && pnpm install --frozen-lockfile && pnpm build && cd ..
cargo build --release --locked -p openproxy-server
DATA_DIR="$HOME/.openproxy" INITIAL_PASSWORD='choose-a-password' \
  ./target/release/openproxy-server --port 4623 --web-dist web/dist
```

Open <http://127.0.0.1:4623> and log in with `INITIAL_PASSWORD`.
State (SQLite DB, secrets, backups) lives in `DATA_DIR`
(default `~/.openproxy`). Configuration is via environment
variables — see [`.env.example`](.env.example) and the full table
in [docs/build-and-release.md](docs/build-and-release.md), which
also covers backup/restore (`/api/db-backups`), the Docker image,
and releases.

Then add a provider (or a custom OpenAI-compatible node) in the
dashboard, create an API key, and point your client at
`http://127.0.0.1:4623/v1`.

## Verify

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cd web && node --test tests/*.test.ts && pnpm check:providers && pnpm build
node tests/e2e/run.mjs --no-browser   # real server + web + mock upstreams
node scripts/check-docs-routes.mjs    # docs/skills endpoints vs route table
```

Live-provider E2E (your own key, never committed):

```sh
OPENPROXY_LIVE_BASE_URL=https://provider.example/v1 \
OPENPROXY_LIVE_API_KEY=... OPENPROXY_LIVE_MODEL=<upstream-model-id> \
  node tests/e2e/live.mjs
```

See [tests/e2e/README.md](tests/e2e/README.md) for both harnesses.

## Limitations (honest list)

- Provider catalog coverage is **171/173**; `qwen` and `topaz`
  are allowlisted with recorded evidence rather than implemented
  speculatively.
- DOM-bound web-chat providers (gemini-web, muse-web,
  chatgpt-web) need a Chromium binary and a real logged-in cookie
  at runtime.
- `browsermcp` drives its own pooled Chromium profile, not your
  already-running Chrome tab.
- Live verification so far covers one OpenAI-compatible provider
  end-to-end (2026-12-13) plus extensive mock/fixture E2E; other
  providers, real IdPs, MITM cert-trust, and tunnel installs still
  need live credentials/environments to verify.
- Windows/macOS runtime is not verified locally (Linux is the
  proven platform; earlier recorded CI for parts of the matrix
  is stale and CI/CD is currently ignored), and the macOS /
  Windows release binaries will be unsigned. There is no
  Windows installer.
- Dashboard i18n: all 34 locale files carry the full
  2,917-key set (round 55, incl. attribute, object-prop,
  composed Monaco skip-link, all JSX-text, ternary/logical,
  Astro, attribute-branch, branch/concat/Astro-residual,
  template, imperative, static, position, generic-call,
  single-word, nested-call-argument and `.astro`-frontmatter
  strings; every residual baseline is empty, guarded by
  `check:jsx-text`/`check:astro-text`/`check:i18n-residual`);
  dynamic strings outside the set still fall back to
  English, enum/key-token single words outside label/format
  helpers remain deliberately unscanned, and console
  strings are inventoried dev-only (see the draft release
  notes).
- Dependency audit residuals are documented in
  [docs/dependency-audit.md](docs/dependency-audit.md)
  (re-run fresh round 55, 2026-12-15: Rust 0
  vulnerabilities / 0 warnings / 0 yanked, web 0 advisories
  via OSV over 422 package versions, SBOM 762 components).

## Version

The product version's single source of truth is
`[workspace.package].version` in the root `Cargo.toml` (currently
`0.3.0`); every crate inherits it and `web/package.json` carries
the same value. It is what `GET /api/version`, the dashboard,
`openproxy-server --version`, and the update check (against this
repo's GitHub releases) report. Release notes draft:
[docs/releases/v0.3.0.md](docs/releases/v0.3.0.md). Details:
[docs/build-and-release.md](docs/build-and-release.md#versioning-and-release-tagging).

## Layout

- `crates/` — Rust workspace: `server` (binary + routes),
  `providers` (registry/executors, grok BoringSSL TLS client),
  `auth`, `gateway`, `translate`, `core`, `db`, `http-api`,
  `usage`, `media`, `mcp`, `cli`, `settings`, `js-values`
- `web/` — Astro dashboard (static build → `web/dist`)
- `tests/e2e/` — real-HTTP end-to-end harnesses (mock + live)
- `docs/` — [build & release](docs/build-and-release.md),
  feature/test matrices, dependency audit, CSP rollout
  ([docs/csp-rollout.md](docs/csp-rollout.md)), headroom
  isolation ([docs/headroom-isolation.md](docs/headroom-isolation.md)),
  release notes
- `install.sh` — release installer (Linux/macOS, see above)
- `.agents/skills/` — 13 agent skills for driving OpenProxy
- `scripts/` — repo checks (docs/route accuracy, perf-guard
  p95 baseline, SBOM generation, CSP soak sweep)
- `Dockerfile`, `docker-compose.yml`, `.env.example` — packaging

Contributors: see [CONTRIBUTING.md](CONTRIBUTING.md) (agents:
[AGENTS.md](AGENTS.md)). Security reports:
[SECURITY.md](SECURITY.md).
