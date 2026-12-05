//! The Rust port of `open-sse/utils/codexToolSchema.js`.
//!
//! `hasUnicodePropertyEscape`: JS regex `/(^|[^\\])(\\\\)*\\[pP]\{/`.
//! `stripCodexUnsupportedPatterns`: copy-on-write recursive schema walk that
//! drops `pattern` strings containing Unicode property escapes (Codex's
//! validator rejects `\p{...}`).
//!
//! `stats.removed++` cannot cross the bridge, so the parity entry point
//! validates the same strict-mode TypeErrors and discards the count;
//! `strip_codex_unsupported_patterns_count` returns `{schema, removed}` for
//! the JS wrapper, which performs the real `stats` mutation.

#![forbid(unsafe_code)]

use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static UNICODE_PROPERTY_ESCAPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|[^\\])(\\\\)*\\[pP]\{").expect("valid regex"));

fn is_undef(v: &Value) -> bool {
    crate::js::is_undefined(v)
}

fn as_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(_) => {
            crate::js::string_units(v).map(|u| String::from_utf16_lossy(&u).to_string())
        }
        _ => None,
    }
}

/// Port of `hasUnicodePropertyEscape` (`open-sse/utils/codexToolSchema.js:28`).
pub fn has_unicode_property_escape(pattern: Value) -> Result<Value, String> {
    Ok(Value::Bool(match as_str(&pattern) {
        Some(s) => UNICODE_PROPERTY_ESCAPE.is_match(&s),
        None => false,
    }))
}

/// `stats.removed++` failure modes (V8, strict mode): reading `.removed` of
/// `null` throws a read error; writing a new property on a primitive throws
/// "Cannot create property"; `undefined` hits the default param.
fn stats_read_error(stats: &Value) -> Option<String> {
    match stats {
        Value::Null => {
            Some("TypeError: Cannot read properties of null (reading 'removed')".to_string())
        }
        Value::Number(n) => Some(format!(
            "TypeError: Cannot create property 'removed' on number '{}'",
            crate::js::number_to_string(n.as_f64().unwrap_or(f64::NAN))
        )),
        Value::String(s) => Some(format!(
            "TypeError: Cannot create property 'removed' on string '{}'",
            s
        )),
        Value::Bool(b) => Some(format!(
            "TypeError: Cannot create property 'removed' on boolean '{}'",
            b
        )),
        Value::Object(_) => {
            // `$num`/`$utf16` markers revive to number/string primitives.
            if let Some(n) = crate::js::as_number(stats)
                && stats.get("$num").is_some()
            {
                return Some(format!(
                    "TypeError: Cannot create property 'removed' on number '{}'",
                    crate::js::number_to_string(n)
                ));
            }
            if crate::js::string_units(stats).is_some() {
                let s = as_str(stats).unwrap_or_default();
                return Some(format!(
                    "TypeError: Cannot create property 'removed' on string '{}'",
                    s
                ));
            }
            None
        }
        _ => None,
    }
}

/// Port of `stripNode` (`open-sse/utils/codexToolSchema.js:34`).
/// Returns `(value, changed, removed_count)`.
fn strip_node(node: &Value, removed: &mut u64) -> (Value, bool) {
    match node {
        Value::Array(items) => {
            let mut changed = false;
            let mut next = Vec::with_capacity(items.len());
            for item in items {
                let (cleaned, c) = strip_node(item, removed);
                if c {
                    changed = true;
                }
                next.push(cleaned);
            }
            (
                if changed {
                    Value::Array(next)
                } else {
                    node.clone()
                },
                changed,
            )
        }
        Value::Object(map) => {
            if map.is_empty() {
                return (node.clone(), false);
            }
            let mut changed = false;
            let mut next = serde_json::Map::new();
            for (key, value) in map {
                if key == "pattern" && has_unicode_property_escape_inner(value) {
                    *removed += 1;
                    changed = true;
                    continue;
                }
                // `key === "properties" && value && typeof value === "object" && !Array.isArray(value)`
                if key == "properties" {
                    // Exclude wire string markers — JS sees a string primitive,
                    // not an object, so it takes the generic path.
                    if let Value::Object(props) = value {
                        if crate::js::string_units(value).is_some() {
                            let (cleaned, c) = strip_node(value, removed);
                            if c {
                                changed = true;
                            }
                            next.insert(key.clone(), cleaned);
                            continue;
                        }
                        let mut props_changed = false;
                        let mut next_props = serde_json::Map::new();
                        for (prop_name, prop_schema) in props {
                            let (cleaned, c) = strip_node(prop_schema, removed);
                            if c {
                                props_changed = true;
                            }
                            next_props.insert(prop_name.clone(), cleaned);
                        }
                        if props_changed {
                            changed = true;
                            next.insert(key.clone(), Value::Object(next_props));
                        } else {
                            next.insert(key.clone(), value.clone());
                        }
                        continue;
                    }
                }
                let (cleaned, c) = strip_node(value, removed);
                if c {
                    changed = true;
                }
                next.insert(key.clone(), cleaned);
            }
            (
                if changed {
                    Value::Object(next)
                } else {
                    node.clone()
                },
                changed,
            )
        }
        _ => (node.clone(), false),
    }
}

fn has_unicode_property_escape_inner(v: &Value) -> bool {
    match as_str(v) {
        Some(s) => UNICODE_PROPERTY_ESCAPE.is_match(&s),
        None => false,
    }
}

/// Port of `stripCodexUnsupportedPatterns` (`open-sse/utils/codexToolSchema.js:78`).
/// Returns the stripped schema; replicates the strict-mode TypeError that
/// `stats.removed++` raises when `stats` is a primitive and a pattern was
/// removed. The mutation itself is applied by the JS wrapper.
pub fn strip_codex_unsupported_patterns(schema: Value, stats: Value) -> Result<Value, String> {
    let mut removed = 0u64;
    let (out, _) = strip_node(&schema, &mut removed);
    if removed > 0
        && !is_undef(&stats)
        && let Some(e) = stats_read_error(&stats)
    {
        return Err(e);
    }
    Ok(out)
}

/// Count-returning variant for the JS wrapper (which owns the `stats`
/// object and must perform `stats.removed += n` itself).
pub fn strip_codex_unsupported_patterns_count(schema: Value) -> Result<Value, String> {
    let mut removed = 0u64;
    let (out, _) = strip_node(&schema, &mut removed);
    Ok(serde_json::json!({ "schema": out, "removed": removed }))
}
