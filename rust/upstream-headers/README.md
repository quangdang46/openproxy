# upstreamheaders-rs

Real Rust port of `open-sse/utils/upstreamHeaders.js` — the
`(name, value)` pair filter behind `upstreamResponseHeaders` (keeps
`retry-after`, `x-should-retry`, `anthropic-ratelimit-*`). Generic over
name/value types; no JS-semantics engine in the default build. See
`docs/migration/real-crate-migration.md`.

## API

- `upstream_response_headers(pairs) -> Vec<(String, V)>` — lowercase
  names, keep the forwarded set, `__proto__` dropped, last-wins dedup at
  first-seen position.
- `FORWARDED_HEADER_NAMES`, `FORWARDED_HEADER_PREFIX` — the filter sets.

## Tests

```sh
cargo test        # unit.rs (typed) + recorded.rs (25 recorded cases)
```

## Transition bridge (`napi-compat`)

The rust-anything scaffold (`src/{js,utf16,wire,port}.rs`, `src/napi.rs`,
`index.cjs`) is compiled only under the non-default `napi-compat` feature
so the JS wrapper `js/9router/open-sse/utils/upstreamHeaders.js` keeps
working until openproxy consumes the real API:

```sh
cargo build --features napi-compat
# copy target/debug/upstreamheaders_rs.dll -> upstreamheaders_rs.node (Windows)
```

Sunset: delete the feature, scaffold modules, `index.cjs` once the JS call
site is retired.

## Recorded oracle (kept)

`cases.jsonl`, `recorded-from.json`, `rust-anything.json` remain as the
behavioral oracle; `tests/recorded.rs` replays the typed-representable
subset.
