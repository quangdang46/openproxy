# js-values

JavaScript-value semantics for the OpenProxy Rust backend: truthiness,
`String()`/`Number()` coercion, UTF-16 indexing, and the marker/wire
transport for values JSON cannot express (`undefined`, lone surrogates,
NaN/Infinity/-0, byte arrays).

This is the clean successor of the former `rust/js-bridge` scaffold helper.
Domain crates depend on it as `js-values`; the old micro-crates under
`rust/` are being restructured into domain crates under `crates/`.
