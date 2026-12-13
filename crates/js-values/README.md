# js-values

JavaScript-value semantics for the OpenProxy Rust backend: truthiness,
`String()`/`Number()` coercion, UTF-16 indexing, and the marker/wire
transport for values JSON cannot express (`undefined`, lone surrogates,
NaN/Infinity/-0, byte arrays).

Domain crates depend on it as `js-values` (path dependency within the
workspace).
