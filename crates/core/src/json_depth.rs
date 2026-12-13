#![forbid(unsafe_code)]

//! Malformed-input depth guard for JSON request bodies (round-7
//! security sweep).
//!
//! Every crate in this workspace enables serde_json's
//! `unbounded_depth` feature (needed by the recorded parity corpora),
//! and Cargo feature unification makes that global: the server's
//! `serde_json::from_slice::<Value>` on a client body therefore has
//! *no* recursion limit. A body like `[[[[…]]]]` nested 100k deep
//! (well inside the 2 MiB axum body limit) recurses in the parser,
//! again in every translator walk, and again when the `Value` is
//! dropped — a stack-overflow abort (process crash), not a catchable
//! error. The oracle is not exposed the same way: V8's `JSON.parse`
//! throws a `RangeError` past its stack limit and the route returns
//! 400 `Invalid JSON body`.
//!
//! The fix is a pre-parse, *iterative* scan of the raw bytes that
//! rejects nesting past [`MAX_JSON_DEPTH`] (serde_json's own default
//! recursion limit, so no legitimately-shaped body is affected: real
//! chat/tool-schema nesting is tens of levels, not hundreds). The
//! server should run [`check_json_depth`] on every client JSON body
//! before `serde_json::from_slice` (see E7 wiring notes); the
//! translator entry points can run [`check_value_depth`] on values
//! that arrived through other paths.

use serde_json::Value;

/// Maximum accepted JSON nesting depth (arrays + objects). Matches
/// serde_json's default recursion limit of 128.
pub const MAX_JSON_DEPTH: usize = 128;

/// Iterative, string-aware depth scan of raw JSON bytes. Returns the
/// maximum nesting depth, or `Err` as soon as it exceeds `max`.
/// Brackets inside strings (and escaped quotes) do not count. This
/// does not validate JSON syntax — the real parser still does that —
/// it only bounds recursion before the parser runs.
pub fn json_depth_exceeds(bytes: &[u8], max: usize) -> bool {
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    for &b in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'[' | b'{' => {
                depth += 1;
                if depth > max {
                    return true;
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    false
}

/// `Ok(())` iff `bytes` nest no deeper than [`MAX_JSON_DEPTH`].
/// Error text matches the oracle chat handler's 400 message so the
/// server can surface it verbatim in the error envelope.
pub fn check_json_depth(bytes: &[u8]) -> Result<(), String> {
    if json_depth_exceeds(bytes, MAX_JSON_DEPTH) {
        Err("Invalid JSON body".to_string())
    } else {
        Ok(())
    }
}

/// Iterative depth check for an already-parsed [`Value`] (explicit
/// stack, so checking a hostile value cannot itself overflow).
/// Depth of a scalar is 0; `[]`/`{}` are 1.
pub fn value_depth_exceeds(value: &Value, max: usize) -> bool {
    let mut stack: Vec<(&Value, usize)> = vec![(value, 0)];
    while let Some((v, depth)) = stack.pop() {
        match v {
            Value::Array(items) => {
                let d = depth + 1;
                if d > max {
                    return true;
                }
                stack.extend(items.iter().map(|i| (i, d)));
            }
            Value::Object(map) => {
                let d = depth + 1;
                if d > max {
                    return true;
                }
                stack.extend(map.values().map(|i| (i, d)));
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_scan_counts_only_structural_brackets() {
        assert!(!json_depth_exceeds(br#"{"a":[1,{"b":"[[{{]]"}]}"#, 4));
        assert!(json_depth_exceeds(br#"{"a":[1,{"b":2}]}"#, 2));
        // Escaped quote does not end the string.
        assert!(!json_depth_exceeds(br#"{"a":"\"[[["}"#, 1));
        // Truncated / unbalanced input never panics or wraps.
        assert!(!json_depth_exceeds(b"]]]}}}", 1));
        assert!(!json_depth_exceeds(b"", 0));
        assert!(json_depth_exceeds(b"[", 0));
    }

    #[test]
    fn deep_nesting_rejected_at_default_limit() {
        let deep = "[".repeat(100_000) + &"]".repeat(100_000);
        assert!(check_json_depth(deep.as_bytes()).is_err());
        let ok = "[".repeat(MAX_JSON_DEPTH) + &"]".repeat(MAX_JSON_DEPTH);
        assert!(check_json_depth(ok.as_bytes()).is_ok());
        let over = "[".repeat(MAX_JSON_DEPTH + 1) + &"]".repeat(MAX_JSON_DEPTH + 1);
        assert!(check_json_depth(over.as_bytes()).is_err());
    }

    #[test]
    fn value_depth_is_iterative() {
        // Build a 10k-deep value iteratively (constructing it via
        // the parser is exactly what check_json_depth prevents;
        // dropping it here recurses in serde_json, so keep the
        // depth moderate for the test process).
        let mut v = Value::Null;
        for _ in 0..500 {
            v = Value::Array(vec![v]);
        }
        assert!(value_depth_exceeds(&v, MAX_JSON_DEPTH));
        assert!(!value_depth_exceeds(&v, 500));
        assert!(!value_depth_exceeds(&serde_json::json!({"a": [1]}), 2));
        assert!(value_depth_exceeds(&serde_json::json!({"a": [1]}), 1));
    }
}
