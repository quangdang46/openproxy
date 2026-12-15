# Contributing to OpenProxy

OpenProxy is a Rust AI gateway (`crates/`, binary
`openproxy-server`) serving a static Astro dashboard (`web/`)
from the same binary. Start with [README.md](README.md) and
[docs/build-and-release.md](docs/build-and-release.md);
[AGENTS.md](AGENTS.md) holds the working rules that apply to
every change, human or agent.

## Development setup

Prerequisites:

- Rust stable ≥ 1.97
- Node ≥ 22.23.4 + pnpm 10 (`web/package.json` `packageManager`)
  — dashboard build and tests only; the product runtime needs
  no Node.js
- CMake, Perl, and a C/C++ compiler (the grok TLS client
  compiles BoringSSL; Windows x86_64 also needs NASM)

Per-OS details: [docs/build-and-release.md](docs/build-and-release.md).

```sh
git clone https://github.com/quangdang46/openproxy.git
cd openproxy
cd web && pnpm install --frozen-lockfile && pnpm build && cd ..
cargo build --locked -p openproxy-server
DATA_DIR="$HOME/.openproxy-dev" INITIAL_PASSWORD='<redacted>' \
  ./target/debug/openproxy-server --port 4623 --web-dist web/dist
# dashboard + API: http://127.0.0.1:4623
```

State (SQLite DB, secrets, backups) lives in `DATA_DIR`; use a
throwaway directory for development so you never touch a real
install's keys.

## Verify before opening a PR

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cd web && node --test tests/*.test.ts && pnpm check:providers && pnpm build
node tests/e2e/run.mjs --no-browser   # real server + web + mock upstreams
node scripts/check-docs-routes.mjs    # docs/skills endpoints vs route table
```

Notes:

- Add or update tests for behavior changes; a change that only
  compiles is not verified.
- The E2E harness uses mock upstreams and needs no credentials.
  Live-provider E2E (`tests/e2e/live.mjs`) reads your own key
  from the environment — never commit a key, token, cookie, or
  password anywhere (code, tests, docs, logs, PR text).
- If you change routes, providers, or i18n strings, the guards
  must stay green: `check:providers`, the web guard chain in
  `pnpm test` (`check:icons`, `check:i18n`, `check:jsx-text`
  incl. the ternary/attribute-branch ratchets,
  `check:astro-text` incl. the script/meta/frontmatter
  residual ratchet, `check:i18n-residual` for
  branch/template/concat/static/imperative/position/
  word/call/className patterns, then `node --test`), and
  `check-docs-routes.mjs`; update the docs in the same PR
  when behavior or counts change.
- The product version's single source of truth is
  `[workspace.package].version` in the root `Cargo.toml`,
  mirrored in `web/package.json`; keep them in sync and do not
  bump either in a feature PR.

## Commits and pull requests

- Commit subjects follow Conventional Commits as used in this
  repo's history: `type(scope): summary`, e.g.
  `fix(web): aria residuals - role=alert regions`,
  `feat(catalog): auto-sync timer + staleness expiry`,
  `perf(server): box precise_chat_attempt future`.
  Common types: `feat`, `fix`, `perf`, `refactor`, `docs`,
  `test`, `chore`, `build`. Scopes name the area (`web`,
  `server`, `core`, `security`, `catalog`, `deps`, …).
- One concern per PR; no unrelated bulk rewrites. Delete
  superseded code in the same change instead of leaving a
  second implementation.
- No silent fallbacks: errors surface as errors. If a feature
  cannot work (missing credential, browser, or upstream
  capability), say so explicitly in code and in the PR rather
  than faking a success path.
- In the PR description, state what you ran (the commands
  above, with results) and what you could not verify (for
  example a provider or IdP flow that needs a real account).
  Unverified claims must be marked as such.
- Research before coding: inspect the actual source and tests;
  do not invent routes, provider behavior, or config keys.

## Security issues

Do not open a public issue or PR for a vulnerability. Follow
[SECURITY.md](SECURITY.md) instead.

## License

Contributions are accepted under the repository's
[MIT License](LICENSE).
