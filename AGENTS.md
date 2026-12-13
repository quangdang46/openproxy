# AGENTS.md — Working Rules

OpenProxy is a Rust AI gateway (`crates/`, binary
`openproxy-server`) serving a static Astro dashboard (`web/`) from
the same binary. Read `README.md` and
`docs/build-and-release.md` before starting work.

## Rules

1. **Research before code.** Inspect actual source and tests; never
   guess behavior or invent routes/features.
2. **No silent fallback.** Errors surface as errors; never add a
   hidden JS/legacy path behind a Rust implementation.
3. **No duplicate implementations.** One implementation per
   behavior; delete superseded code in the same change.
4. **Test behavior, not compilation.** Add or update tests for
   behavior changes; never claim tests passed without running them.
5. **Evidence-based docs.** Behavior claims cite file/symbol;
   unverifiable claims are marked as such, not asserted.
6. **Small, reviewable changes.** One concern per PR; no unrelated
   bulk rewrites.
7. **Secrets never land in the repo.** No credentials in code,
   tests, docs, or logs; live E2E reads keys from the environment
   (`tests/e2e/live.mjs`).
8. **Report blockers explicitly.** Live-credential, platform, and
   owner-decision gaps are stated, not papered over.

## Verify before pushing

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cd web && node --test tests/*.test.ts && pnpm check:providers && pnpm build
node tests/e2e/run.mjs --no-browser
```

Version lives in root `Cargo.toml` `[workspace.package].version`
and `web/package.json`; keep them in sync
(`node .github/scripts/check-version.mjs`).
