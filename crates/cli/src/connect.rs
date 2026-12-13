//! `resolveTools` and tool metadata — `cli/src/cli/commands/connectTools.js`.
//!
//! Reference behavior: the JS module at
//! `js/9router/cli/src/cli/commands/connectTools.js` (the `resolveTools`
//! export; the per-tool `paths()`/`apply()`/`show()`/`reset()` writers
//! stay JS — they are `fs`/`os`/`confbox` IO).
//!
//! Semantics, mirroring the recorded JS original
//! (`resolveTools(list)`):
//! - `list` is iterated with the JS iteration protocol: arrays yield
//!   elements, strings yield code points, anything else throws
//!   `TypeError: … is not iterable` (recorded message:
//!   `"list is not iterable"`).
//! - Each element goes through `String(raw).trim().toLowerCase()`; empty
//!   results are skipped. `"all"` expands to every tool id (deduped).
//!   `TOOL_ALIASES` map alternate spellings (`claude-code`, `factory`,
//!   `kilocode`, `pi-coding-agent`, `oh-my-pi`) onto real ids; unknown
//!   ids throw `Unknown tool "<raw>". Supported: …, all` where `<raw>`
//!   is the *untrimmed* `String(raw)`.
//! - Results dedupe by resolved id (first occurrence wins) and emit in
//!   `TOOLS` declaration order as `{id, name, route?, needsModel?}` —
//!   the same data-only projection the wire encoder produced (function
//!   properties never crossed).
//!
//! The module's other pure surfaces are also exposed:

use serde_json::{Map, Value};

// ── tool table ─────────────────────────────────────────────────────────

/// `TOOLS.map((t) => t.id)` in declaration order (`connectTools.js`).
pub const TOOL_IDS: [&str; 9] = [
    "claude", "codex", "opencode", "droid", "crush", "kilo", "cline", "pi", "omp",
];

/// `TOOL_ALIASES` (`connectTools.js`): alternate spellings → real id.
fn tool_alias(id: &str) -> Option<&'static str> {
    match id {
        "claude-code" | "claudecode" => Some("claude"),
        "factory" => Some("droid"),
        "kilocode" => Some("kilo"),
        "pi-coding-agent" => Some("pi"),
        "oh-my-pi" => Some("omp"),
        _ => None,
    }
}

/// drops function-valued properties, leaving `id`, `name`, and the data
/// props (`route`, `needsModel`) in literal order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolInfo {
    pub id: &'static str,
    pub name: &'static str,
    /// Dashboard settings route (`route` prop; absent for tools without
    /// one — `claude`, `kilo`, `omp`).
    pub route: Option<&'static str>,
    /// `needsModel` flag — present only on `omp` (`false`); `None`
    /// models the absent property.
    pub needs_model: Option<bool>,
}

impl ToolInfo {
    fn for_id(id: &str) -> Option<ToolInfo> {
        let (sid, name, route, needs_model) = match id {
            "claude" => ("claude", "Claude Code", None, None),
            "codex" => ("codex", "OpenAI Codex CLI", Some("codex-settings"), None),
            "opencode" => ("opencode", "OpenCode", Some("opencode-settings"), None),
            "droid" => ("droid", "Factory Droid", Some("droid-settings"), None),
            "crush" => ("crush", "Crush", Some("crush-settings"), None),
            "kilo" => ("kilo", "Kilo Code CLI", None, None),
            "cline" => ("cline", "Cline CLI", Some("cline-settings"), None),
            "pi" => ("pi", "Pi", Some("pi-settings"), None),
            "omp" => ("omp", "Oh My Pi", None, Some(false)),
            _ => return None,
        };
        Some(ToolInfo {
            id: sid,
            name,
            route,
            needs_model,
        })
    }

    /// The recorded wire shape `{id, name, route?, needsModel?}` with
    /// literal key order.
    pub fn to_value(&self) -> Value {
        let mut o = Map::new();
        o.insert("id".into(), Value::String(self.id.into()));
        o.insert("name".into(), Value::String(self.name.into()));
        if let Some(r) = self.route {
            o.insert("route".into(), Value::String(r.into()));
        }
        if let Some(n) = self.needs_model {
            o.insert("needsModel".into(), Value::Bool(n));
        }
        Value::Object(o)
    }
}

/// Every known tool in `TOOLS` declaration order.
pub fn tool_infos() -> Vec<ToolInfo> {
    TOOL_IDS
        .iter()
        .filter_map(|id| ToolInfo::for_id(id))
        .collect()
}

/// `CLAUDE_MODELS` (`connectTools.js`): `{flag, envKey}` pairs in
/// literal order — fable, opus, sonnet, haiku.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudeModelEnv {
    pub flag: &'static str,
    pub env_key: &'static str,
}

pub const CLAUDE_MODELS: [ClaudeModelEnv; 4] = [
    ClaudeModelEnv {
        flag: "fable",
        env_key: "ANTHROPIC_DEFAULT_FABLE_MODEL",
    },
    ClaudeModelEnv {
        flag: "opus",
        env_key: "ANTHROPIC_DEFAULT_OPUS_MODEL",
    },
    ClaudeModelEnv {
        flag: "sonnet",
        env_key: "ANTHROPIC_DEFAULT_SONNET_MODEL",
    },
    ClaudeModelEnv {
        flag: "haiku",
        env_key: "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    },
];

// ── JS coercion helpers (plain-JSON domain) ────────────────────────────

/// JS `String(v)` over plain JSON: strings pass through, numbers use
/// V8-exact `Number::toString` (`js-bridge`), booleans `"true"`/`"false"`,
/// `null` → `"null"`, arrays join `ToString` elements with `","`
/// (`null` elements → `""`), objects → `"[object Object]"`.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n
            .as_f64()
            .map(js_values::js::number_to_string)
            .unwrap_or_default(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".into(),
        Value::Array(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for x in items {
                parts.push(if x.is_null() {
                    String::new()
                } else {
                    js_to_string(x)
                });
            }
            parts.join(",")
        }
        Value::Object(_) => "[object Object]".into(),
    }
}

/// JS `String.prototype.trim` — removes the WhiteSpace + LineTerminator
/// set (incl. U+FEFF, which Rust `char::is_whitespace` does not cover).
fn js_trim(s: &str) -> &str {
    fn is_trim(c: char) -> bool {
        matches!(
            c,
            '\u{0009}'..='\u{000D}'
                | '\u{0020}'
                | '\u{00A0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
        )
    }
    s.trim_matches(is_trim)
}

// ── resolveTools ───────────────────────────────────────────────────────

/// `resolveTools(list)` — argv → resolved tool list.
///
/// Port of `resolveTools` (`cli/src/cli/commands/connectTools.js`).
/// `list` is the raw argv value (`&Value` because JS accepts arrays,
/// strings and — via wire markers the typed API rejects — Sets/Maps).
pub fn resolve_tools(list: &Value) -> Result<Vec<ToolInfo>, String> {
    // Materialize iteration elements as owned `Value`s: arrays yield
    // their elements, strings yield one-char strings.
    let elements: Vec<Value> = match list {
        Value::Array(items) => items.clone(),
        Value::String(s) => s.chars().map(|c| Value::String(c.to_string())).collect(),
        _ => return Err("list is not iterable".into()),
    };

    // const ids = new Set(); — insertion-ordered dedupe.
    let mut seen: Vec<&'static str> = Vec::new();
    for raw in &elements {
        // const id = String(raw).trim().toLowerCase();
        let id = js_trim(&js_to_string(raw)).to_lowercase();
        if id.is_empty() {
            continue;
        }
        if id == "all" {
            for t in TOOL_IDS {
                if !seen.contains(&t) {
                    seen.push(t);
                }
            }
            continue;
        }
        // TOOL_ALIASES resolve alternate spellings; anything else must
        // already be a real tool id (lookup in TOOL_IDS declaration
        // order doubles as the "is a known tool" check).
        let resolved =
            tool_alias(&id).or_else(|| TOOL_IDS.iter().copied().find(|t| *t == id.as_str()));
        let Some(real) = resolved else {
            // throw new Error(`Unknown tool "${raw}". Supported: …, all`)
            let raw_str = js_to_string(raw);
            let supported = TOOL_IDS.join(", ");
            return Err(format!(
                "Unknown tool \"{raw_str}\". Supported: {supported}, all"
            ));
        };
        if !seen.contains(&real) {
            seen.push(real);
        }
    }
    // TOOLS.filter((t) => ids.has(t.id)) — TOOLS declaration order.
    Ok(TOOL_IDS
        .iter()
        .filter(|t| seen.contains(t))
        .filter_map(|id| ToolInfo::for_id(id))
        .collect())
}

// ── stripTrailingCommas ────────────────────────────────────────────────

/// `__test__.stripTrailingCommas` (`connectTools.js`): drop trailing
/// commas outside string literals —
/// `text.replace(/("(?:\\.|[^"\\])*")|(,\s*[}\]])/g, (m, str, tail) => str ?? tail)`.
///
/// The JS function calls `text.replace` directly: non-string receivers
/// throw a `TypeError`. The typed API takes `&str`, so the throwing
/// cases are unrepresentable.
pub fn strip_trailing_commas(text: &str) -> String {
    strip_commas(text)
}

/// The regex `("(?:\\.|[^"\\])*")|(,\s*[}\]])` global, hand-rolled on
/// bytes. All syntax is ASCII; UTF-8 continuation bytes are >=0x80 and can
/// never equal `"`/`\`/line-terminators, so byte scanning is safe. The
/// comma tail decodes chars so JS `\s` Unicode spaces (U+00A0 etc.)
/// before `}`/`]` are handled too.
fn strip_commas(text: &str) -> String {
    let b = text.as_bytes();
    let n = b.len();
    let mut out = String::with_capacity(n);
    let mut copied = 0usize; // text[..copied] already emitted
    let mut pos = 0usize; // regex scan position
    loop {
        // find leftmost match at or after pos
        let mut m: Option<(usize, usize, bool)> = None; // (start, end, is_string)
        let mut j = pos;
        while j < n {
            if b[j] == b'"' {
                if let Some(e) = string_literal_end(b, j) {
                    m = Some((j, e, true));
                    break;
                }
                j += 1;
            } else if b[j] == b',' {
                if let Some(e) = comma_tail_end(b, j) {
                    m = Some((j, e, false));
                    break;
                }
                j += 1;
            } else {
                j += 1;
            }
        }
        let Some((start, end, is_string)) = m else {
            break;
        };
        out.push_str(&text[copied..start]);
        if is_string {
            out.push_str(&text[start..end]);
        } else {
            // match = "," + tail; group2 = tail → drop only the comma
            out.push_str(&text[start + 1..end]);
        }
        copied = end;
        pos = end;
    }
    out.push_str(&text[copied..]);
    out
}

/// End (exclusive) of a JS `"(?:\\.|[^"\\])*"` match starting at `start`
/// (b[start] == '"'), or None when unterminated.
fn string_literal_end(b: &[u8], start: usize) -> Option<usize> {
    let n = b.len();
    let mut j = start + 1;
    while j < n {
        match b[j] {
            b'\\' => {
                // \\. — backslash + any char except line terminators
                if j + 1 >= n || matches!(b[j + 1], b'\n' | b'\r') {
                    return None;
                }
                j += 2;
            }
            b'"' => return Some(j + 1),
            _ => j += 1,
        }
    }
    None
}

/// End (exclusive) of a JS `(,\s*[}\]])` match starting at `start`
/// (b[start] == ','), or None when the comma is not trailing.
fn comma_tail_end(b: &[u8], start: usize) -> Option<usize> {
    let n = b.len();
    let mut j = start + 1;
    while j < n {
        if is_js_regex_space(b[j]) {
            j += 1;
        } else if b[j] >= 0x80 {
            // JS \s Unicode spaces: U+00A0 U+1680 U+2000-200A U+2028
            // U+2029 U+202F U+205F U+3000 U+FEFF.
            let rest = std::str::from_utf8(&b[j..]).ok()?;
            let c = rest.chars().next()?;
            if matches!(
                c,
                '\u{00a0}' | '\u{1680}' | '\u{2000}'
                    ..='\u{200a}'
                        | '\u{2028}'
                        | '\u{2029}'
                        | '\u{202f}'
                        | '\u{205f}'
                        | '\u{3000}'
                        | '\u{feff}'
            ) {
                j += c.len_utf8();
            } else {
                break;
            }
        } else {
            break;
        }
    }
    if j < n && (b[j] == b'}' || b[j] == b']') {
        Some(j + 1)
    } else {
        None
    }
}

fn is_js_regex_space(b: u8) -> bool {
    // ASCII subset of JS \s (unicode spaces not handled — see strip_commas).
    matches!(b, b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r' | b' ')
}
