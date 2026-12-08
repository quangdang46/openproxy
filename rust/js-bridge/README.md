# js-bridge

Shared scaffolding helpers for the rust-anything port crates in `rust/`.

Every port crate was scaffolded with a byte-identical copy of `src/js.rs`
(251 lines) and, in 69 of 73 crates, `src/utf16.rs` (71 lines). This crate
holds those modules once, as an idiomatic `rlib` dependency. It is a support
library only — no napi, no `.node` output.

## Contents

### `js` (`src/js.rs`)

The JSON transport of the N-API bindings plus JS-semantics helpers:

- `from_json` / `to_json` — structured argument/result codec used by every
  `index.cjs` binding (recursion limit disabled, errors as `TypeError:`).
- `undefined()` / `is_undefined()` — JS `undefined` marker
  (`{"$undefined": true}`).
- `utf16_string()` / `string_units()` — JS strings with lone surrogates cross
  as `{"$utf16": [...]}`.
- `number()` / `as_number()` — NaN/Infinity/-0 marker (`{"$num": ...}`).
- `number_to_string()` — JS `Number.prototype.toString` (`1e+21`, `5e-324`).
- `math_round()` — JS `Math.round` (halves toward +∞, `-0` preserved).
- `sort()` — `Array.prototype.sort(compare)` matching V8's TimSort for
  < 64 elements.

Unit tests (`js_number_tests`) are kept here and run with `cargo test`.

### `utf16` (`src/utf16.rs`)

UTF-16 code-unit indexing helpers matching JS string semantics:
`units`, `slice`, `index_of`, `last_index_of`, `byte_offset`,
`utf16_offset`. Includes its own unit test.

## Converted crates

| Crate | `src/port.rs` size | Status |
|---|---|---|
| `model-markers` | ~47 lines | converted (pilot) |
| `commandcode-headers` | ~126 lines | converted (pilot) |

## Migration pattern for remaining crates

1. Add to the crate's `Cargo.toml` `[dependencies]`:
   `js-bridge = { path = "../js-bridge" }`
2. Replace `src/js.rs` with:

   ```rust
   #![forbid(unsafe_code)]
   pub use js_bridge::js::*;
   ```

3. If the crate has `src/utf16.rs`, replace it with:

   ```rust
   #![forbid(unsafe_code)]
   pub use js_bridge::utf16::*;
   ```

4. `cargo build` in the crate, then rebuild the `.node` with
   `rust-anything build <abs-path-to-crate>` and verify with
   `rust-anything diff <abs-path-to-crate>`.

`crate::js::foo` / `crate::utf16::foo` call sites in `port.rs`, `lib.rs` and
`wire.rs` keep working unchanged — the re-export preserves the module path.
Crates without `src/utf16.rs` (`db-helpers`, `kiro-external-idp`,
`model-catalog`, `oauth-provider-helpers`) only need the `js.rs` shim; do not
add a `utf16` module they never had.

## Cautions

- **`rust-anything refresh` regenerates `src/js.rs`.** Confirmed in
  `reference/rust-anything/src/bridge.rs` (`refresh()`, ~line 897): it rewrites
  `src/lib.rs`, `index.cjs`, and `src/js.rs` (from the `codegen::JS_RS`
  template) whenever the module exists or the port needs it. It does **not**
  rewrite `src/utf16.rs` (that file is only scaffolded by `bridge`, and
  `refresh` merely checks its existence to emit `pub mod utf16;` in `lib.rs`).
  Consequence: a converted crate that needs `refresh` (e.g. `port.rs`
  signatures changed) will get its full `js.rs` copy back — after refresh,
  re-apply the re-export shim. Prefer converting crates only after they are
  `RUST_PASS`/frozen so refresh is never needed again.
- `refresh` also rewrites `Cargo.toml` via `with_template_deps`; verify the
  `js-bridge` path dependency survives (it should — the function only adds
  missing template deps), and rebuild + re-diff afterwards.
- `src/wire.rs` is also generated (two byte-variants exist across crates) but
  is out of scope for js-bridge; do not deduplicate it here.
- Keep `#![forbid(unsafe_code)]` in the shim files to match the generated
  style.
