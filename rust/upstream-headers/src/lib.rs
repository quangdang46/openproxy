//! Upstream response-header filtering — `upstreamResponseHeaders`.
//!
//! Real-Rust port of 9router `open-sse/utils/upstreamHeaders.js`, migrated
//! off the rust-anything JS-semantics scaffold. Reference behavior: the
//! JS wrapper at `js/9router/open-sse/utils/upstreamHeaders.js`.
//!
//! The JS module keeps only the upstream headers safe to forward to the
//! client: `retry-after`, `x-should-retry`, and `anthropic-ratelimit-*`.
//! Its input dispatch (`typeof headers?.forEach === "function"`, the
//! array-throws edge, `Headers`/`Map`/`Set` unwrapping) is adapter
//! mechanics; the domain operation — shared by both JS paths — is
//! filtering `(name, value)` pairs, which is what
//! [`upstream_response_headers`] ports.
//!
//! Semantics, in order, per pair:
//! 1. `name.toLowerCase()` — JS throws `TypeError` on non-string names;
//!    the typed API takes `AsRef<str>` so that case is unrepresentable
//!    (see divergences).
//! 2. Keep the pair iff the lowered name is `retry-after`,
//!    `x-should-retry`, or starts with `anthropic-ratelimit-`, and is
//!    not `__proto__` (an assignment to `out["__proto__"]` would be a
//!    silent no-op on the JS object accumulator — the key is dropped for
//!    every value shape).
//! 3. Duplicate lowered names collapse last-wins **at the first-seen
//!    position**, exactly like re-assigning a property on the JS `{}`
//!    accumulator.
//!
//! Recorded-case verification: `tests/recorded.rs` replays the
//! rust-anything `cases.jsonl` corpus (25 cases) through the typed API.
//!
//! Documented divergences (`INTENTIONAL_CHANGE` candidates — see
//! docs/migration/real-crate-migration.md):
//! - **String-only names.** JS `name.toLowerCase()` throws a `TypeError`
//!   for non-string names (e.g. `Array#forEach` yields a numeric index,
//!   `Map`/`Set` markers can hold non-string keys). `AsRef<str>` makes
//!   that unrepresentable; callers with untrusted names must stringify
//!   or reject upstream.
//! - **`forEach` dispatch stays JS-side.** Plain objects, arrays,
//!   primitives and the `$map`/`$set` wire markers never reach the typed
//!   API — the `napi-compat` scaffold (`port.rs`) keeps that behavior
//!   for `index.cjs`. Real callers hand over already-flattened pairs,
//!   matching what the JS wrapper computes for real `Headers` input.
//! - **Unicode case folding.** Rust `str::to_lowercase` and JS
//!   `String.prototype.toLowerCase` both implement Unicode default
//!   case conversion; they can differ on a handful of exotic code
//!   points, irrelevant for HTTP header names (ASCII in practice).
//! - **Result shape.** JS returns a plain object (JSON object); the
//!   typed API returns `Vec<(String, V)>` in first-seen order with
//!   last-wins dedup — lossless for consumers that iterate or convert.
//!
//! ## Transition artifacts
//!
//! `src/{js,utf16,wire,port}.rs` + `src/napi.rs` are the rust-anything
//! port-format scaffold, compiled only under the non-default `napi-compat`
//! feature so `index.cjs` / `js/9router/open-sse/utils/upstreamHeaders.js`
//! keep working during the JS→Rust transition. The scaffold is slated for
//! deletion — see the feature comment in `Cargo.toml`.

// The real API above is `unsafe`-free and generic — no `serde_json` in
// the default build. The `napi-compat` transition module (src/napi.rs)
// retains the scaffold's `unsafe` buffer access, so the crate cannot
// carry `#![forbid(unsafe_code)]` until that feature is deleted.

use std::collections::HashMap;

/// Forwarded header names, verbatim from the JS original.
pub const FORWARDED_HEADER_NAMES: [&str; 2] = ["retry-after", "x-should-retry"];

/// Forwarded header-name prefix (`anthropic-ratelimit-*`).
pub const FORWARDED_HEADER_PREFIX: &str = "anthropic-ratelimit-";

/// Whether a lowercased header name is forwarded to the client.
fn is_forwarded(lowered: &str) -> bool {
    FORWARDED_HEADER_NAMES.contains(&lowered) || lowered.starts_with(FORWARDED_HEADER_PREFIX)
}

/// Filter upstream response header pairs down to the forwardable set.
///
/// Port of the pair-filtering core shared by `upstreamResponseHeaders`
/// and its adapter `upstreamResponseHeadersPairs`
/// (`open-sse/utils/upstreamHeaders.js`). Accepts any iterator of
/// `(name, value)` pairs — `Headers::for_each`-style callbacks,
/// `Vec<(String, String)>`, `&[(&str, &Value)]`, etc. Names are
/// lowercased with Unicode case folding before matching; values are
/// carried through untouched (the JS original never inspects them).
///
/// Returns the kept pairs in first-seen order; a repeated lowered name
/// overwrites the earlier value in place (JS object last-wins).
pub fn upstream_response_headers<P, S, V>(pairs: P) -> Vec<(String, V)>
where
    P: IntoIterator<Item = (S, V)>,
    S: AsRef<str>,
{
    let mut out: Vec<(String, V)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (name, value) in pairs {
        let key = name.as_ref().to_lowercase();
        // `__proto__` assignments are silent no-ops on the JS object
        // accumulator; the JS source drops the key explicitly. (It can
        // never match the forwarded set anyway — kept for parity.)
        if key == "__proto__" || !is_forwarded(&key) {
            continue;
        }
        match index.get(&key) {
            Some(&i) => out[i].1 = value,
            None => {
                index.insert(key.clone(), out.len());
                out.push((key, value));
            }
        }
    }
    out
}

// ---- transition-only NAPI bridge (feature `napi-compat`) --------------------

#[cfg(feature = "napi-compat")]
pub mod js;
#[cfg(feature = "napi-compat")]
mod napi;
#[cfg(feature = "napi-compat")]
pub mod port;
#[cfg(feature = "napi-compat")]
pub mod utf16;
#[cfg(feature = "napi-compat")]
pub(crate) mod wire;
