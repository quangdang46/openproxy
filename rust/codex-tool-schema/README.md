# codextoolschema-rs (codex-tool-schema)

Real Rust port of `open-sse/utils/codexToolSchema.js` —
`hasUnicodePropertyEscape` and `stripCodexUnsupportedPatterns`, the Codex
`responses`-endpoint schema guards (its regex engine rejects `\p{...}`
property escapes, so offending `pattern` keys are stripped on the Codex
dispatch path only). `serde_json::Value` + `regex`; return-by-value
`StrippedSchema { schema, removed }` — the `stats.removed` mutation
stays caller-side (the JS wrapper owns it). See
`docs/migration/real-crate-migration.md`.

## API

- `has_unicode_property_escape(&Value) -> bool` — `\p{`/`\P{` escape
  detection (non-strings → `false`).
- `strip_codex_unsupported_patterns(&Value) -> StrippedSchema` —
  recursive copy-on-write `pattern` strip; `properties` recurses
  per-property so property names are never treated as keywords.
- `StrippedSchema { schema: Value, removed: u64 }`.

## Tests

```sh
cargo test        # unit.rs (typed) + recorded.rs (116 recorded cases)
```

## Transition bridge (`napi-compat`)

The rust-anything scaffold (`src/{js,utf16,wire,port}.rs`, `src/napi.rs`,
`index.cjs` incl. the binary wire) is compiled only under the non-default
`napi-compat` feature so the JS wrapper
`js/9router/open-sse/utils/codexToolSchema.js` keeps working until
openproxy consumes the real API:

```sh
cargo build --features napi-compat
# copy target/debug/codextoolschema_rs.dll -> codextoolschema_rs.node (Windows)
```

Sunset: delete the feature, scaffold modules, `index.cjs` once the JS
call site is retired.

## Recorded oracle (kept)

`cases.jsonl`, `recorded-from.json`, `rust-anything.json` remain as the
behavioral oracle; `tests/recorded.rs` replays the corpus (116/116).
