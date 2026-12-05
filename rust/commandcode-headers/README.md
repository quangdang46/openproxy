# commandcodeheaders-rs

Real Rust port of `open-sse/shared/commandCodeHeaders.js` —
`slugifyPath` (`@sindresorhus/slugify` defaults: transliteration table +
NFD + decamelize + dash normalization) producing the Command Code
`x-project-slug` header. `&str -> String`; no JS-semantics engine in the
default build. See `docs/migration/real-crate-migration.md`.

## API

- `slugify_path(&str) -> String` — `"/home/u/My Project"` →
  `"home-u-my-project"`.

`toCommandCodeSessionUuid` / `buildCommandCodeHeaders` stay JS-only
(node:crypto, process.cwd, provider registry).

## Tests

```sh
cargo test        # unit.rs (typed) + recorded.rs (12 recorded cases)
```

## Transition bridge (`napi-compat`)

The rust-anything scaffold (`src/{js,utf16,wire,port}.rs`, `src/napi.rs`,
`index.cjs`) is compiled only under the non-default `napi-compat` feature
so the JS wrapper `js/9router/open-sse/shared/commandCodeHeaders.js`
keeps working until openproxy consumes the real API:

```sh
cargo build --features napi-compat
# copy target/debug/commandcodeheaders_rs.dll -> commandcodeheaders_rs.node (Windows)
```

Sunset: delete the feature, scaffold modules, `index.cjs` once the JS call
site is retired.

## Recorded oracle (kept)

`cases.jsonl`, `recorded-from.json`, `rust-anything.json` remain as the
behavioral oracle; `tests/recorded.rs` replays the typed-representable
subset.
