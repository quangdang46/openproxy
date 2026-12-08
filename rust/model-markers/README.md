# modelmarkers-rs

Real Rust port of `open-sse/utils/modelMarkers.js`
(`stripModelContextMarker`) — typed domain API, no JS-semantics engine in
the default build. See `docs/migration/real-crate-migration.md`.

## API

- `strip_model_context_marker(&str) -> StrippedModel { model,
  context_marker }`
- `ContextMarker::Context1m` (`as_str()` → `"1m"`)

String-only: the JS original echoes non-string arguments back inside the
result object; that passthrough is documented as an `INTENTIONAL_CHANGE`
divergence in `src/lib.rs`.

## Tests

```sh
cargo test        # unit.rs (typed) + recorded.rs (recorded corpus replay)
```

## Transition bridge (`napi-compat`)

The rust-anything scaffold (`src/{js,utf16,wire,port}.rs`, `src/napi.rs`,
`index.cjs`) is compiled only under the non-default `napi-compat` feature so
the JS wrapper `js/9router/open-sse/utils/modelMarkers.js` keeps working
until openproxy consumes the real API:

```sh
cargo build --features napi-compat
# copy target/debug/modelmarkers_rs.dll -> modelmarkers_rs.node (Windows)
```

Sunset: delete the feature, scaffold modules, `index.cjs` once the JS call
site is retired.

## Recorded oracle (kept)

`cases.jsonl`, `recorded-from.json`, `rust-anything.json` remain as the
behavioral oracle; `tests/recorded.rs` replays the typed-representable
subset.
