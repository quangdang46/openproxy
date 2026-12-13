#![forbid(unsafe_code)]

//! Pure helpers ported from `src/lib/tunnel/shared/state.js`
//! (`SHORT_ID_CHARS`/`SHORT_ID_LENGTH`, `generateShortId`'s index
//! rule); tunnel state file IO and DNS/internet probes stay JS.

/// `SHORT_ID_LENGTH = 6` (`state.js:8`).
pub const SHORT_ID_LENGTH: usize = 6;
/// `SHORT_ID_CHARS` (`state.js:9`, 31 chars, no `o`/`0`/`1`/`l`).
pub const SHORT_ID_CHARS: &str = "abcdefghijklmnpqrstuvwxyz23456789";

/// `generateShortId()` char pick (`state.js:33`):
/// `chars[floor(random() * len)]` for each of 6 positions.
/// Randomness is injected (JS `Math.random`); values ≥ 1 clamp to
/// the last char exactly like the floored index would overflow —
/// JS would yield `undefined`→"" there, unreachable for a real rng.
pub fn short_id_from_units(units: &[f64]) -> String {
    let chars: Vec<char> = SHORT_ID_CHARS.chars().collect();
    units
        .iter()
        .take(SHORT_ID_LENGTH)
        .filter_map(|&u| {
            let idx = (u * chars.len() as f64).floor();
            if idx >= 0.0 && (idx as usize) < chars.len() {
                Some(chars[idx as usize])
            } else {
                None
            }
        })
        .collect()
}
