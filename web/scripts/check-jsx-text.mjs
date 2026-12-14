#!/usr/bin/env node
/**
 * check-jsx-text.mjs — JSX text-node i18n guard (round 44).
 *
 * How i18n works here (web/src/i18n/runtime.ts): the English source
 * string is the key. The runtime walks DOM text nodes, trims each
 * one, and looks the trimmed text up in the locale map; a miss falls
 * back to the English literal, so an untranslated JSX text node
 * degrades to English rather than blank/crash — but it is still a
 * gap. check-i18n.mjs already requires every explicit translate()
 * literal (round 23), every static JSX attribute literal
 * (placeholder/title/aria-label/aria-description/alt/label, round
 * 42) and every static label:/title: object-prop literal (round 43)
 * to be a core key (web/scripts/i18n-core-keys.json, translated in
 * every locale). Raw JSX text — the largest tier — was never
 * scanned: the round 44 audit found hundreds of eligible text nodes
 * missing from core (full sentences, labels, and fragments around
 * {expressions} such as "? This cannot be undone.").
 *
 * This guard scans JSX text nodes in web/src (all .tsx, and .jsx if
 * any appear), normalizes them the way JSX + the runtime do (JSX
 * line-whitespace collapsing, HTML entity decoding, trim), and
 * requires each eligible literal to be a core key — except the
 * pre-existing findings pinned in
 * web/scripts/i18n-jsx-text-baseline.json. The baseline is a
 * ratchet, not an allowlist for new copy:
 *   - a missing literal that is NOT in the baseline fails (new
 *     hardcoded JSX text must be added to core and translated in
 *     every locale instead);
 *   - a baseline entry that is no longer a missing eligible literal
 *     (promoted to core, reworded, or removed) fails as stale until
 *     it is deleted from the baseline in the same change, so the
 *     baseline can only shrink;
 *   - JSX_TEXT_BASELINE_MAX below pins the baseline size at its
 *     round-44 count, so growing the baseline file alone also fails.
 * `--prune-baseline` rewrites the baseline dropping stale entries;
 * it never adds entries and refuses to run while new missing
 * literals exist.
 *
 * Excluded as not translatable UI copy (mirroring the runtime and
 * the earlier tiers' proper/technical-token skips):
 *   - text under a data-i18n-skip ancestor (the runtime's own skip,
 *     e.g. Monaco), under aria-hidden="true"/{true} (decorative,
 *     incl. Material Symbols ligatures), or under an element whose
 *     class/className contains material-symbols (icon ligature
 *     identifiers, also guarded by check-icon-subset.mjs);
 *   - text whose direct parent is a runtime skipTag (script, style,
 *     code, pre, colgroup, table, thead, tbody, tfoot, tr, select,
 *     datalist, optgroup — runtime.ts processTextNode);
 *   - literals with no ASCII letter (punctuation, symbols, numbers,
 *     emoji-only), URLs, hostnames, emails, paths, version strings,
 *     identifier-shaped tokens (camelCase, snake_case, trailing
 *     underscore, !search-syntax), pure shell commands, and the
 *     exact unit/format/brand tokens in NON_COPY_TOKENS below.
 *
 * Round 45 adds the expression-children tier the round-44 audit
 * left as follow-up (~125 unique missing ternary-branch strings,
 * mostly icon ligatures): string literals in render position
 * inside a JSX expression container — the leaves of the
 * container's conditional/logical tree. Precisely, a string (or
 * no-substitution template) literal is scanned when it is reached
 * from the container root by recursing only through:
 *   - conditional branches (cond ? "Save" : "Cancel", nested
 *     either side; the test position is never scanned, so
 *     status === "active" ? … does not scan "active");
 *   - logical branches: the right side of &&, both sides of
 *     || and ?? (the left side of && is a condition, not copy);
 *   - parentheses, `as`/`satisfies` and non-null `!` wrappers;
 *   - or is the container root itself ({"Save"} — same render
 *     leaf, zero missing at introduction).
 * The same ancestor exclusions (data-i18n-skip, aria-hidden,
 * material-symbols icon class), direct-parent skipTags and
 * isCopyCandidate eligibility apply, so icon ligatures
 * ({copied ? "check" : "content_copy"} inside a
 * material-symbols element, snake_case names anywhere) and
 * non-copy tokens (URLs, paths, brands, units) are excluded by
 * the same rules as JSX text, not a second list. Eligible
 * literals missing from core are pinned in the separate
 * shrink-only web/scripts/i18n-jsx-ternary-baseline.json with
 * the same ratchet semantics (sorted, stale fails, ceiling
 * below, --prune-baseline prunes both baselines). Round-45
 * audit: 188 eligible unique literals, 92 in core, 96 missing
 * (ternary/logical alone 187/91/96; the one plain {"…"} leaf is
 * in core), cross-validated against the TypeScript compiler AST
 * (identical missing set).
 *
 * Round 46 adds the attribute-branch tier that audit left as
 * follow-up: string leaves in render position inside an
 * expression value of a runtime-translated attribute
 * (placeholder/title/aria-label/aria-description/alt/label —
 * web/src/i18n/trackedAttributes.ts, the round-42 static tier's
 * attribute set), e.g. title={cond ? "Save" : "Cancel"},
 * placeholder={label || "Search"}, aria-label={title ? undefined
 * : "Dialog"}. The leaf rules are exactly the expression-children
 * tier's (conditional/logical branches, parentheses/as/!
 * wrappers, test position and call arguments unscanned), via the
 * shared jsxExpressionStringLeaves. A plain single-literal value
 * (title={"Save"}, title={`Save`}) stays with the round-42 static
 * tier in check-i18n.mjs, which already requires it in core with
 * no baseline; a parenthesized/wrapped plain literal
 * (title={("Save")}) escapes that tier's regexes, so it is
 * scanned here. Eligibility is isCopyCandidate as everywhere.
 * The only ancestor exclusion is data-i18n-skip (self or
 * ancestor), mirroring runtime.ts processAttributes, which —
 * unlike text nodes — does not skip aria-hidden, icon-class or
 * skipTag elements, so their attribute copy is still translated
 * at runtime and must be in core. Component props named like
 * tracked attributes (Modal title={cond ? … : …}) are scanned
 * too, as in the static tier: they render as heading/aria copy.
 * .astro attribute branches are the same tier in
 * check-astro-text.mjs (shared leaf helper, core required, no
 * baseline — none existed at introduction). Round-46 audit
 * numbers are in the JSX_ATTR_BRANCH_BASELINE_MAX comment below;
 * every missing literal was promoted to core in the same round,
 * so the baseline starts empty with a zero ceiling.
 *
 * Still not scanned (add those strings to core by hand, as with
 * dynamic translate()/attribute values in check-i18n.mjs):
 * branch strings in non-tracked attributes/props (className,
 * variant, role, heading=, description=, … — the round-45 audit
 * counted 94 unique copy-candidate branch strings missing from
 * core across ALL attributes, many of them such non-copy
 * role/variant/icon/className tokens), label:/title: object-prop
 * branch values ({ label: cond ? "Save" : "Cancel" }),
 * template literals with substitutions and their ${…} branches,
 * strings nested in calls/callbacks/arrays/objects inside a
 * container ({items.map(…)}, {translate(cond ? … : …)} — the
 * translate() tier covers the latter), concatenation operands
 * ({cond ? "Prefix " + name : …}), strings in .ts files beyond
 * the label:/title: tier, and .astro template text.
 *
 * The scanner is a small hand-written JSX lexer (Node built-ins
 * only, like the other guards; no parser dependency). It tracks
 * code / tag / children / template contexts so strings, comments,
 * regex literals, generics and comparisons are not mistaken for
 * JSX text. Its inventory was cross-checked against the TypeScript
 * compiler AST at introduction (round 44).
 *
 * Run: `node scripts/check-jsx-text.mjs` (from web/, or anywhere —
 * paths resolve relative to this file), `pnpm check:jsx-text`, or
 * via the web unit tests (web/tests/i18nJsxText.test.ts, which also
 * proves planted strings and stale baseline entries fail). Wired
 * into `pnpm test` next to check-i18n, like the other i18n guard.
 */

import { readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const WEB_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Ratchet ceiling for the baseline: the round-44 count of eligible
 * JSX text literals missing from core. Lower it (or leave it) as
 * entries are promoted to core and pruned; never raise it to make
 * new hardcoded text pass — translate the string instead. Round 47
 * promoted the last 92 entries to core (translated into every
 * locale), so the baseline is empty and the ceiling is zero — any
 * new hardcoded JSX text fails until it is translated.
 */
export const JSX_TEXT_BASELINE_MAX = 0;

/**
 * Ratchet ceiling for the ternary/logical baseline: the round-45
 * count of eligible JSX expression-children string literals
 * missing from core (96, then 95 after 'Create snapshot' was
 * promoted in round-45 batch 1, then 94 in round 46 when 'All
 * models operational' was promoted via the attribute-branch
 * tier below). Same shrink-only rule as above.
 */
export const JSX_TERNARY_BASELINE_MAX = 0;

/**
 * Ratchet ceiling for the attribute-branch baseline (round 46):
 * the audit found 78 eligible literals, 32 in core and 46
 * missing (cross-validated against the TypeScript compiler AST:
 * 79 render-position leaves, minus 'Administrator required'
 * inside a data-i18n-skip region, identical set); all 46 were
 * promoted to core and translated into every locale in round 46
 * (3 are example model IDs kept identical everywhere), so the
 * baseline is empty and the ceiling is zero — any new hardcoded
 * attribute-branch copy fails until it is translated. Never
 * raise it to make new copy pass.
 */
export const JSX_ATTR_BRANCH_BASELINE_MAX = 0;

/**
 * Attributes the runtime translates (trackedAttributes.ts
 * TRANSLATABLE_ATTRIBUTES; keep in sync — check-i18n.mjs's static
 * attribute tier duplicates the same list).
 */
export const TRANSLATABLE_ATTRIBUTES = new Set([
  "placeholder", "title", "aria-label", "aria-description", "alt", "label",
]);

/** Exact unit / format / protocol / brand tokens that are not copy. */
export const NON_COPY_TOKENS = new Set([
  // units and metric abbreviations
  "ms", "s", "v", "ctx", "dims", "KB", "TTFT",
  // format / protocol identifiers
  "json", "srt", "vtt", "stdio", "regex",
  // brand names rendered verbatim
  "OpenAI", "9Remote", "9English",
]);

/** Direct-parent tags the runtime never translates (runtime.ts). */
const SKIP_TAGS = new Set([
  "script", "style", "code", "pre",
  "colgroup", "table", "thead", "tbody", "tfoot", "tr",
  "select", "datalist", "optgroup",
]);

const NAMED_ENTITIES = {
  amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: "\u00a0",
  ldquo: "\u201c", rdquo: "\u201d", lsquo: "\u2018", rsquo: "\u2019",
  mdash: "\u2014", ndash: "\u2013", hellip: "\u2026", middot: "\u00b7",
  rarr: "\u2192", larr: "\u2190", copy: "\u00a9", reg: "\u00ae",
  trade: "\u2122", deg: "\u00b0", times: "\u00d7", divide: "\u00f7",
  plusmn: "\u00b1", le: "\u2264", ge: "\u2265", ne: "\u2260",
  check: "\u2713", cross: "\u2717",
};

export function decodeEntities(text) {
  return text.replace(/&(#x[0-9a-fA-F]+|#\d+|[a-zA-Z][a-zA-Z0-9]*);/g, (m, body) => {
    if (body.startsWith("#x") || body.startsWith("#X")) {
      const n = parseInt(body.slice(2), 16);
      return Number.isFinite(n) ? String.fromCodePoint(n) : m;
    }
    if (body.startsWith("#")) {
      const n = parseInt(body.slice(1), 10);
      return Number.isFinite(n) ? String.fromCodePoint(n) : m;
    }
    return NAMED_ENTITIES[body] ?? m;
  });
}

/**
 * JSX whitespace collapsing + entity decoding + trim: the exact
 * string the runtime looks up for a raw JSX text chunk.
 */
export function normalizeJsxText(raw) {
  const collapsed = raw.includes("\n")
    ? raw.split("\n").map((line) => line.trim()).filter(Boolean).join(" ")
    : raw;
  return decodeEntities(collapsed).trim();
}

/** Is this normalized literal translatable UI copy worth guarding? */
export function isCopyCandidate(text) {
  if (!/[A-Za-z]/.test(text)) return false; // punctuation/symbol/number/emoji only
  if (NON_COPY_TOKENS.has(text)) return false;
  if (/^[a-z][a-z0-9+.-]*:\/\//i.test(text)) return false; // URL
  if (/^www\./i.test(text)) return false;
  if (/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(text)) return false; // email
  if (/^[a-z0-9-]+(\.[a-z0-9-]+)+$/i.test(text)) return false; // hostname / file name
  if (!/\s/.test(text) && text.includes("/")) return false; // path / endpoint
  if (/^(~|\$[A-Z_]+|%[A-Z_]+%)/.test(text) && !/\s/.test(text)) return false; // ~/… $HOME/… %APPDATA%/…
  if (/^v?\d+(\.\d+){1,3}([-+][0-9A-Za-z.-]+)?$/.test(text)) return false; // version
  if (/^[a-z]+(_[a-z0-9]+)+$/.test(text)) return false; // snake_case identifier
  if (/^[a-z]+[A-Z][A-Za-z0-9]*$/.test(text)) return false; // camelCase identifier
  if (/^[a-z]+_$/.test(text)) return false; // identifier prefix example (ddo_)
  if (/^![a-z][a-z-]*$/.test(text)) return false; // !search-syntax example
  // Pure shell command (no leading prose): cargo run -- --port 4623
  if (/^(cargo|npm|pnpm|npx|bun|node|pip|pip3|brew|apt|apt-get|curl|wget|git|docker|go|python3?)\s+\S/.test(text)
      && /(^|\s)(--?[a-z]|\||&&)/.test(text)) return false;
  return true;
}

function walkSrc(dir, out = []) {
  for (const entry of readdirSync(dir)) {
    const p = path.join(dir, entry);
    if (statSync(p).isDirectory()) walkSrc(p, out);
    else if (/\.(tsx|jsx)$/.test(entry)) out.push(p);
  }
  return out;
}

const KEYWORDS_BEFORE_EXPR = new Set([
  "return", "case", "typeof", "void", "delete", "in", "of",
  "instanceof", "new", "yield", "await", "else", "do", "throw",
]);

// --- JSX expression-children string leaves (round 45) ---
//
// jsxExpressionStringLeaves(raw) parses one JSX expression
// container's source (the text between { and }) with a small
// tokenizer + recursive-descent parser over the conditional /
// logical tree, returning [{ text, offset }] for every string
// leaf in render position (see the header for the exact scope).
// Anything that is not a pure leaf in that tree — call arguments,
// template substitutions, object/array contents, comparisons,
// concatenation operands, JSX elements (whose own text and
// expression children the main lexer scans separately) — is
// skipped as an opaque subexpression. Records are speculative:
// when a subexpression turns out to be a ternary test, an &&
// condition, or a non-pure operand, its records roll back.

/** Decode one escape sequence at s[i] === "\\". */
function readEscape(s, i) {
  const c = s[i + 1];
  if (c === undefined) return { text: "\\", length: 1 };
  const simple = { n: "\n", r: "\r", t: "\t", b: "\b", f: "\f", v: "\v" };
  if (simple[c] !== undefined) return { text: simple[c], length: 2 };
  if (c === "\n") return { text: "", length: 2 }; // line continuation
  if (c === "\r") return { text: "", length: s[i + 2] === "\n" ? 3 : 2 };
  if (c === "0" && !/[0-9]/.test(s[i + 2] ?? "")) return { text: "\0", length: 2 };
  if (c === "x" && /^[0-9a-fA-F]{2}$/.test(s.slice(i + 2, i + 4)))
    return { text: String.fromCharCode(parseInt(s.slice(i + 2, i + 4), 16)), length: 4 };
  if (c === "u") {
    if (s[i + 2] === "{") {
      const close = s.indexOf("}", i + 3);
      if (close !== -1) {
        const n = parseInt(s.slice(i + 3, close), 16);
        if (Number.isFinite(n) && n <= 0x10ffff)
          return { text: String.fromCodePoint(n), length: close - i + 1 };
      }
    } else if (/^[0-9a-fA-F]{4}$/.test(s.slice(i + 2, i + 6))) {
      return { text: String.fromCharCode(parseInt(s.slice(i + 2, i + 6), 16)), length: 6 };
    }
  }
  return { text: c, length: 2 };
}

/** End index just past the quoted string starting at s[pos]. */
function skipQuoted(s, pos) {
  const quote = s[pos];
  let i = pos + 1;
  while (i < s.length && s[i] !== quote) {
    if (s[i] === "\\") i++;
    i++;
  }
  return Math.min(s.length, i + 1);
}

/** Decoded value of a quoted string's body (without the quotes). */
function decodeStringBody(body) {
  let out = "";
  for (let i = 0; i < body.length; i++) {
    if (body[i] === "\\") {
      const esc = readEscape(body, i);
      out += esc.text;
      i += esc.length - 1;
    } else out += body[i];
  }
  return out;
}

/** End index just past the regex literal starting at s[pos]. */
function skipRegexLiteral(s, pos) {
  let i = pos + 1;
  let inClass = false;
  while (i < s.length && s[i] !== "\n") {
    const c = s[i];
    if (c === "\\") { i += 2; continue; }
    if (c === "[") inClass = true;
    else if (c === "]") inClass = false;
    else if (c === "/" && !inClass) { i++; break; }
    i++;
  }
  while (i < s.length && /[a-z]/i.test(s[i])) i++; // flags
  return i;
}

/**
 * Skip the template literal at s[pos] === "`". Returns its end
 * index and, when it has no substitutions, its decoded value
 * (a render leaf like a quoted string); otherwise value is null.
 */
function skipTemplateLiteral(s, pos) {
  let i = pos + 1;
  let value = "";
  let hasSubstitution = false;
  while (i < s.length) {
    const c = s[i];
    if (c === "\\") {
      const esc = readEscape(s, i);
      value += esc.text;
      i += esc.length;
      continue;
    }
    if (c === "`") return { end: i + 1, value: hasSubstitution ? null : value };
    if (c === "$" && s[i + 1] === "{") {
      hasSubstitution = true;
      i = skipBalancedBraces(s, i + 1);
      continue;
    }
    value += c === "\r" ? "\n" : c; // template CRLF normalization
    i += c === "\r" && s[i + 1] === "\n" ? 2 : 1;
  }
  return { end: i, value: null };
}

/**
 * End index just past the } matching the { at s[pos], skipping
 * strings, templates, comments, regexes and nested JSX elements
 * so braces inside them do not unbalance the count.
 */
function skipBalancedBraces(s, pos) {
  let i = pos + 1;
  let depth = 1;
  let prevValue = false;
  while (i < s.length && depth > 0) {
    const c = s[i];
    if (/\s/.test(c)) { i++; continue; }
    if (c === "/" && s[i + 1] === "/") {
      while (i < s.length && s[i] !== "\n") i++;
      continue;
    }
    if (c === "/" && s[i + 1] === "*") {
      i += 2;
      while (i < s.length && !(s[i] === "*" && s[i + 1] === "/")) i++;
      i = Math.min(s.length, i + 2);
      continue;
    }
    if (c === '"' || c === "'") { i = skipQuoted(s, i); prevValue = true; continue; }
    if (c === "`") { i = skipTemplateLiteral(s, i).end; prevValue = true; continue; }
    if (c === "{") { depth++; i++; prevValue = false; continue; }
    if (c === "}") { depth--; i++; prevValue = true; continue; }
    if (c === "<" && !prevValue && /[A-Za-z>]/.test(s[i + 1] ?? "")) {
      const end = skipJsxElement(s, i);
      if (end > i) { i = end; prevValue = true; continue; }
    }
    if (c === "/" && !prevValue && s[i + 1] !== "=") {
      i = skipRegexLiteral(s, i);
      prevValue = true;
      continue;
    }
    if (/[A-Za-z_$]/.test(c)) {
      const start = i;
      while (i < s.length && /[\w$]/.test(s[i])) i++;
      prevValue = !KEYWORDS_BEFORE_EXPR.has(s.slice(start, i));
      continue;
    }
    if (/[0-9]/.test(c)) {
      while (i < s.length && /[\w.]/.test(s[i])) i++;
      prevValue = true;
      continue;
    }
    if (/[)\]]/.test(c)) { i++; prevValue = true; continue; }
    i++;
    prevValue = false;
  }
  return i;
}

/**
 * End index just past the JSX element at s[pos] === "<", or -1
 * when what follows is not a valid element (generic, comparison).
 * The element is opaque here: the main lexer scans its text and
 * expression children itself, so nothing inside is a leaf of the
 * outer container.
 */
function skipJsxElement(s, pos) {
  let i = pos + 1;
  if (s[i] === ">") {
    i++; // fragment <>
  } else {
    const m = /^[A-Za-z][\w$.-]*/.exec(s.slice(i));
    if (!m) return -1;
    i += m[0].length;
    if (!/[\s>/]/.test(s[i] ?? "")) return -1;
    // Attribute list through > or />.
    for (;;) {
      while (i < s.length && /\s/.test(s[i])) i++;
      if (s[i] === "/" && s[i + 1] === "/") {
        while (i < s.length && s[i] !== "\n") i++;
        continue;
      }
      if (s[i] === "/" && s[i + 1] === "*") {
        i += 2;
        while (i < s.length && !(s[i] === "*" && s[i + 1] === "/")) i++;
        i = Math.min(s.length, i + 2);
        continue;
      }
      if (s[i] === "/" && s[i + 1] === ">") return i + 2;
      if (s[i] === ">") { i++; break; }
      if (i >= s.length || s[i] === "<" || s[i] === ";" || s[i] === ")") return -1;
      if (s[i] === "{") { i = skipBalancedBraces(s, i); continue; }
      const name = /^[^\s=/>{/]+/.exec(s.slice(i));
      if (!name) return -1;
      i += name[0].length;
      while (i < s.length && /\s/.test(s[i])) i++;
      if (s[i] !== "=") continue; // boolean attribute
      i++;
      while (i < s.length && /\s/.test(s[i])) i++;
      if (s[i] === '"' || s[i] === "'") i = skipQuoted(s, i);
      else if (s[i] === "{") i = skipBalancedBraces(s, i);
      else return -1;
    }
  }
  // Children through the matching closing tag.
  while (i < s.length) {
    if (s[i] === "<" && s[i + 1] === "/") {
      const close = s.indexOf(">", i);
      return close === -1 ? -1 : close + 1;
    }
    if (s[i] === "{") { i = skipBalancedBraces(s, i); continue; }
    if (s[i] === "<") {
      const end = skipJsxElement(s, i);
      i = end > i ? end : i + 1;
      continue;
    }
    i++;
  }
  return -1;
}

const OPERATORS = [
  ">>>=", "...", "===", "!==", "**=", "<<=", ">>=", "&&=", "||=", "??=",
  "=>", "==", "!=", "<=", ">=", "&&", "||", "??", "?.", "++", "--",
  "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "**", "<<", ">>>", ">>",
];

/**
 * Tokenize one expression container's source. Strings and
 * no-substitution templates carry their decoded value; templates
 * with substitutions, regexes and JSX elements are opaque
 * single tokens.
 */
function tokenizeExpression(raw) {
  const tokens = [];
  const n = raw.length;
  let i = 0;
  let prevValue = false;
  while (i < n) {
    const c = raw[i];
    if (/\s/.test(c)) { i++; continue; }
    if (c === "/" && raw[i + 1] === "/") {
      while (i < n && raw[i] !== "\n") i++;
      continue;
    }
    if (c === "/" && raw[i + 1] === "*") {
      i += 2;
      while (i < n && !(raw[i] === "*" && raw[i + 1] === "/")) i++;
      i = Math.min(n, i + 2);
      continue;
    }
    if (c === '"' || c === "'") {
      const end = skipQuoted(raw, i);
      tokens.push({ type: "string", value: decodeStringBody(raw.slice(i + 1, end - 1)), pos: i });
      i = end;
      prevValue = true;
      continue;
    }
    if (c === "`") {
      const { end, value } = skipTemplateLiteral(raw, i);
      tokens.push({ type: "template", value, pos: i });
      i = end;
      prevValue = true;
      continue;
    }
    if (c === "<" && !prevValue && /[A-Za-z>]/.test(raw[i + 1] ?? "")) {
      const end = skipJsxElement(raw, i);
      if (end > i) {
        tokens.push({ type: "jsx", value: null, pos: i });
        i = end;
        prevValue = true;
        continue;
      }
    }
    if (c === "/" && !prevValue && raw[i + 1] !== "=") {
      tokens.push({ type: "regex", value: null, pos: i });
      i = skipRegexLiteral(raw, i);
      prevValue = true;
      continue;
    }
    if (/[A-Za-z_$]/.test(c)) {
      const start = i;
      while (i < n && /[\w$]/.test(raw[i])) i++;
      const word = raw.slice(start, i);
      tokens.push({ type: "ident", value: word, pos: start });
      prevValue = !KEYWORDS_BEFORE_EXPR.has(word) && word !== "function" && word !== "class";
      continue;
    }
    if (/[0-9]/.test(c) || (c === "." && /[0-9]/.test(raw[i + 1] ?? ""))) {
      const start = i;
      while (i < n && /[\w.]/.test(raw[i])) i++;
      tokens.push({ type: "number", value: null, pos: start });
      prevValue = true;
      continue;
    }
    let op = null;
    for (const candidate of OPERATORS) {
      if (!raw.startsWith(candidate, i)) continue;
      // ?. followed by a digit is ternary ? with a .5 branch.
      if (candidate === "?." && /[0-9]/.test(raw[i + 2] ?? "")) continue;
      op = candidate;
      break;
    }
    if (!op) op = c;
    tokens.push({ type: "punct", value: op, pos: i });
    i += op.length;
    prevValue = op === ")" || op === "]" || op === "}" || op === "++" || op === "--";
  }
  return tokens;
}

const BINARY_OPS = new Set([
  "===", "!==", "==", "!=", "<", ">", "<=", ">=",
  "+", "-", "*", "/", "%", "**", "&", "|", "^", "<<", ">>", ">>>",
]);
const ASSIGNMENT_OPS = new Set([
  "=", "+=", "-=", "*=", "/=", "%=", "**=", "&=", "|=", "^=",
  "<<=", ">>=", ">>>=", "&&=", "||=", "??=",
]);

/**
 * String leaves in render position in one JSX expression
 * container's source: [{ text, offset }] with text trimmed (the
 * runtime lookup form) and empty leaves dropped. Eligibility
 * (isCopyCandidate) and ancestor exclusions are the caller's
 * job, shared with the JSX-text tier. Exported for tests.
 */
export function jsxExpressionStringLeaves(raw) {
  const tokens = tokenizeExpression(raw);
  const records = [];
  let pos = 0;
  const peek = () => tokens[pos];
  const atPunct = (v) => peek()?.type === "punct" && peek().value === v;
  const atIdent = (v) => peek()?.type === "ident" && peek().value === v;

  function skipBalancedTokens(open, close) {
    let depth = 0;
    while (pos < tokens.length) {
      const t = tokens[pos++];
      if (t.type === "punct" && t.value === open) depth++;
      else if (t.type === "punct" && t.value === close && --depth === 0) return;
    }
  }
  function skipBalancedAngles() {
    let depth = 0;
    while (pos < tokens.length) {
      const t = tokens[pos++];
      if (t.type !== "punct") continue;
      if (t.value === "<" || t.value === "<<") depth += t.value.length;
      else if (/^>+$/.test(t.value)) {
        depth -= t.value.length;
        if (depth <= 0) return;
      }
    }
  }
  function skipArrowBody() {
    if (atPunct("{")) skipBalancedTokens("{", "}");
    else parseConditional(false);
  }
  function skipFunctionLike() {
    pos++; // function / class
    while (pos < tokens.length) {
      if (atPunct("{")) { skipBalancedTokens("{", "}"); return; }
      if (atPunct("(")) { skipBalancedTokens("(", ")"); continue; }
      if (atPunct("[") ) { skipBalancedTokens("[", "]"); continue; }
      const t = peek();
      if (t.type === "punct" && [",", ")", "]", ":", "?", "&&", "||", "??", ";"].includes(t.value)) return;
      pos++;
    }
  }
  function skipTypeAtom() {
    const t = peek();
    if (!t) return;
    if (t.type === "ident") {
      pos++;
      while (atPunct(".")) {
        pos++;
        if (peek()?.type === "ident") pos++;
      }
    } else if (t.type === "string" || t.type === "number" || t.type === "template") {
      pos++;
    } else if (atPunct("{")) skipBalancedTokens("{", "}");
    else if (atPunct("(")) skipBalancedTokens("(", ")");
    else if (atPunct("[")) skipBalancedTokens("[", "]");
    else if (atPunct("-")) {
      pos++;
      if (peek()?.type === "number") pos++;
    } else return;
    while (atPunct("[") || atPunct("<")) {
      if (atPunct("[")) skipBalancedTokens("[", "]");
      else skipBalancedAngles();
    }
  }
  function skipType() {
    for (;;) {
      while (atIdent("keyof") || atIdent("readonly") || atIdent("unique") || atIdent("infer")) pos++;
      skipTypeAtom();
      if (atPunct("|") || atPunct("&")) { pos++; continue; }
      return;
    }
  }

  // Continuations after a primary: member/call/index/tagged
  // template, binary and assignment operators make the primary
  // non-pure (its records roll back); as/satisfies/non-null
  // wrappers preserve the rendered value.
  function parseTail(mark) {
    for (;;) {
      if (atPunct(".") || atPunct("?.")) {
        records.length = mark;
        pos++;
        if (peek()?.type === "ident") pos++;
        continue;
      }
      if (atPunct("[") || atPunct("(")) {
        records.length = mark;
        if (atPunct("[")) skipBalancedTokens("[", "]");
        else skipBalancedTokens("(", ")");
        continue;
      }
      if (peek()?.type === "template") {
        records.length = mark;
        pos++;
        continue;
      }
      if (atPunct("!")) { pos++; continue; } // non-null assertion
      if (atPunct("++") || atPunct("--")) {
        records.length = mark;
        pos++;
        continue;
      }
      if (atIdent("as") || atIdent("satisfies")) {
        pos++;
        skipType();
        continue;
      }
      if (atIdent("instanceof") || atIdent("in")) {
        records.length = mark;
        pos++;
        parseOperand(false);
        continue;
      }
      const t = peek();
      if (t?.type === "punct" && ASSIGNMENT_OPS.has(t.value)) {
        records.length = mark;
        pos++;
        parseConditional(false); // assignment RHS may be a conditional
        continue;
      }
      if (t?.type === "punct" && BINARY_OPS.has(t.value)) {
        records.length = mark;
        pos++;
        parseOperand(false);
        continue;
      }
      return;
    }
  }

  function parsePrimary(render) {
    const t = peek();
    if (!t) return;
    if (t.type === "string" || t.type === "template") {
      pos++;
      if (render && t.value !== null) records.push({ text: t.value, offset: t.pos });
      return;
    }
    if (t.type === "number" || t.type === "regex" || t.type === "jsx") {
      pos++;
      return;
    }
    if (t.type === "ident") {
      if (t.value === "function" || t.value === "class") { skipFunctionLike(); return; }
      pos++;
      if (atPunct("=>")) { pos++; skipArrowBody(); }
      return;
    }
    if (atPunct("(")) {
      const save = pos;
      const mark = records.length;
      pos++;
      parseConditional(render);
      if (atPunct(")")) {
        pos++;
        if (atPunct("=>")) { // arrow parameters, not a grouping
          records.length = mark;
          pos++;
          skipArrowBody();
        }
        return;
      }
      // Not a plain grouping (typed/destructured parameters, …):
      // rescan as an opaque parenthesized span.
      pos = save;
      records.length = mark;
      skipBalancedTokens("(", ")");
      if (atPunct("=>")) { pos++; skipArrowBody(); }
      return;
    }
    if (atPunct("[")) { skipBalancedTokens("[", "]"); return; }
    if (atPunct("{")) { skipBalancedTokens("{", "}"); return; }
    if (atPunct("<")) { // generic arrow / type assertion
      skipBalancedAngles();
      parseOperand(render);
      return;
    }
    pos++; // defensive: always make progress
  }

  function parseOperand(render) {
    const t = peek();
    if (!t) return;
    if (
      (t.type === "punct" && ["!", "~", "+", "-", "++", "--", "..."].includes(t.value))
      || (t.type === "ident"
        && ["typeof", "void", "delete", "await", "yield", "new"].includes(t.value))
    ) {
      pos++;
      parseOperand(false);
      parseTail(records.length);
      return;
    }
    const mark = records.length;
    parsePrimary(render);
    parseTail(mark);
  }

  function parseAnd(render) {
    let mark = records.length;
    parseOperand(render);
    while (atPunct("&&")) {
      records.length = mark; // left of && is a condition, not copy
      pos++;
      mark = records.length;
      parseOperand(render);
    }
  }
  function parseOr(render) {
    parseAnd(render);
    while (atPunct("||") || atPunct("??")) {
      pos++;
      parseAnd(render);
    }
  }
  function parseConditional(render) {
    const mark = records.length;
    parseOr(render);
    if (atPunct("?")) {
      records.length = mark; // the test position is not copy
      pos++;
      parseConditional(render);
      if (atPunct(":")) pos++;
      parseConditional(render);
      return;
    }
    if (atPunct(",")) { // comma expression renders its last operand
      records.length = mark;
      pos++;
      parseConditional(render);
    }
  }

  parseConditional(true);
  return records
    .map(({ text, offset }) => ({ text: text.trim(), offset }))
    .filter(({ text }) => text);
}

/**
 * Attribute-branch leaves of one attribute expression value
 * (round 46): [{ text, offset }] for every eligible string leaf
 * in render position of a runtime-translated attribute, or []
 * for a non-tracked attribute and for a plain single-literal
 * value (title={"Save"} / title={`Save`}), which the round-42
 * static tier in check-i18n.mjs already requires in core.
 * Parenthesized/wrapped plain literals escape that tier's
 * regexes and are scanned here. Shared with check-astro-text.mjs
 * so the JSX and Astro attribute-branch tiers cannot drift.
 * Ancestor exclusion (data-i18n-skip) is the caller's job.
 */
export function attributeBranchLeaves(name, raw) {
  if (!TRANSLATABLE_ATTRIBUTES.has(name)) return [];
  const trimmed = raw.trim();
  if (/^(['"])(?:\\.|(?!\1)[\s\S])*\1$/.test(trimmed)) return [];
  if (/^`[^`$]*`$/.test(trimmed)) return [];
  return jsxExpressionStringLeaves(raw).filter(({ text }) => isCopyCandidate(text));
}

/**
 * Scan one TSX/JSX source string. Returns [{ text, line }] for every
 * eligible JSX text literal (normalized, copy candidates only,
 * exclusions applied). Exported for tests.
 */
export function scanJsxTextSource(src) {
  return scanJsxSource(src).text;
}

/**
 * Scan one TSX/JSX source string. Returns [{ text, line }] for every
 * eligible JSX expression-children string literal in render
 * position (ternary/logical branches and plain {"…"} leaves;
 * trimmed, copy candidates only, same exclusions as JSX text).
 * Exported for tests.
 */
export function scanJsxTernarySource(src) {
  return scanJsxSource(src).ternary;
}

/**
 * Scan one TSX/JSX source string. Returns [{ text, line }] for
 * every eligible attribute-branch string literal (round 46:
 * render-position leaves of placeholder/title/aria-label/
 * aria-description/alt/label expression values; trimmed, copy
 * candidates only, data-i18n-skip self/ancestor exclusion only,
 * mirroring runtime processAttributes). Exported for tests.
 */
export function scanJsxAttrBranchSource(src) {
  return scanJsxSource(src).attrBranch;
}

function scanJsxSource(src) {
  const found = [];
  const foundTernary = [];
  const foundAttrBranch = [];
  const n = src.length;
  let i = 0;
  // Element contexts for inherited exclusions (data-i18n-skip,
  // aria-hidden, icon class). skipTag applies to the direct parent
  // only, matching the runtime.
  const elements = [];

  const lineStarts = [0];
  for (let k = 0; k < n; k++) if (src[k] === "\n") lineStarts.push(k + 1);
  const lineAt = (pos) => {
    let lo = 0;
    let hi = lineStarts.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (lineStarts[mid] <= pos) lo = mid;
      else hi = mid - 1;
    }
    return lo + 1;
  };

  function record(raw, start) {
    const text = normalizeJsxText(raw);
    if (!text || !isCopyCandidate(text)) return;
    const parent = elements[elements.length - 1];
    if (parent?.excluded) return;
    if (parent && SKIP_TAGS.has(parent.tag)) return;
    found.push({ text, line: lineAt(start) });
  }

  // Expression container in children position: scan its
  // render-position string leaves under the same exclusions and
  // eligibility as raw JSX text. Nested containers (inside JSX
  // elements in branches, map callbacks, …) are reached by the
  // main lexer recursion and recorded from their own scanChildren.
  function recordTernary(raw, start) {
    const parent = elements[elements.length - 1];
    if (parent?.excluded) return;
    if (parent && SKIP_TAGS.has(parent.tag)) return;
    for (const { text, offset } of jsxExpressionStringLeaves(raw)) {
      if (!isCopyCandidate(text)) continue;
      foundTernary.push({ text, line: lineAt(start + offset) });
    }
  }

  // --- low-level skippers (assume src[i] is the opener) ---
  function skipLineComment() {
    while (i < n && src[i] !== "\n") i++;
  }
  function skipBlockComment() {
    i += 2;
    while (i < n && !(src[i] === "*" && src[i + 1] === "/")) i++;
    i = Math.min(n, i + 2);
  }
  function skipString(quote) {
    i++;
    while (i < n && src[i] !== quote) {
      if (src[i] === "\\") i++;
      i++;
    }
    i = Math.min(n, i + 1);
  }
  function skipRegex() {
    i++; // opening /
    let inClass = false;
    while (i < n && src[i] !== "\n") {
      const c = src[i];
      if (c === "\\") { i += 2; continue; }
      if (c === "[") inClass = true;
      else if (c === "]") inClass = false;
      else if (c === "/" && !inClass) { i++; break; }
      i++;
    }
    while (i < n && /[a-z]/i.test(src[i])) i++; // flags
  }
  function skipTemplate() {
    i++; // opening backtick
    while (i < n) {
      if (src[i] === "\\") { i += 2; continue; }
      if (src[i] === "`") { i++; return; }
      if (src[i] === "$" && src[i + 1] === "{") {
        i += 2;
        scanCode(true);
        if (src[i] === "}") i++;
        continue;
      }
      i++;
    }
  }

  /**
   * Scan JS/TS code. With endAtBrace, stop (without consuming) at
   * the unmatched } that closes the expression container the
   * caller opened. prev tracks whether a value just ended, which
   * decides JSX-vs-comparison and regex-vs-division.
   */
  function scanCode(endAtBrace) {
    let depth = 0;
    let prevValue = false; // last significant token can end an expression
    while (i < n) {
      const c = src[i];
      if (/\s/.test(c)) { i++; continue; }
      if (c === "/" && src[i + 1] === "/") { skipLineComment(); continue; }
      if (c === "/" && src[i + 1] === "*") { skipBlockComment(); continue; }
      if (c === "}" && depth === 0 && endAtBrace) return;
      if (c === "{" ) { depth++; i++; prevValue = false; continue; }
      if (c === "}") { depth--; i++; prevValue = true; continue; }
      if (c === '"' || c === "'") { skipString(c); prevValue = true; continue; }
      if (c === "`") { skipTemplate(); prevValue = true; continue; }
      if (c === "/" && !prevValue && src[i + 1] !== "=") {
        skipRegex(); prevValue = true; continue;
      }
      if (c === "<" && !prevValue && /[A-Za-z>]/.test(src[i + 1] ?? "")) {
        if (tryParseElement()) { prevValue = true; continue; }
        // Not JSX after all (e.g. generic <T,>): fall through as operator.
      }
      if (/[A-Za-z_$]/.test(c)) {
        const start = i;
        while (i < n && /[\w$]/.test(src[i])) i++;
        const word = src.slice(start, i);
        prevValue = !KEYWORDS_BEFORE_EXPR.has(word);
        continue;
      }
      if (/[0-9]/.test(c)) {
        while (i < n && /[\w.]/.test(src[i])) i++;
        prevValue = true;
        continue;
      }
      // Operators / punctuation. ) and ] end a value; the rest do not.
      // Consume a run of operator chars so <=, =>, &&, ... stay one token.
      if (/[)\]]/.test(c)) { i++; prevValue = true; continue; }
      if (/[(\[,;:.?]/.test(c)) { i++; prevValue = false; continue; }
      const start = i;
      while (i < n && /[+\-*/%=!<>&|^~]/.test(src[i])) i++;
      if (i === start) i++; // unknown char: always make progress
      // ++/-- postfix keep value-ness; other operators reset it.
      const op = src.slice(start, i);
      prevValue = (op === "++" || op === "--") ? prevValue : false;
    }
  }

  /**
   * Try to parse a JSX element at src[i] === "<". Returns false
   * (consuming nothing) when what follows is not a valid tag open
   * (generic parameter list, comparison, ...).
   */
  function tryParseElement() {
    let j = i + 1;
    let tag = "";
    let fragment = false;
    if (src[j] === ">") {
      fragment = true; // fragment <>: no attributes follow
      j++;
    } else {
      const m = /^[A-Za-z][\w$.-]*/.exec(src.slice(j));
      if (!m) return false;
      tag = m[0];
      j += tag.length;
      // After the tag name must come whitespace, > or /> — anything
      // else (",", "=", "extends" handled by whitespace+attr scan
      // failing below) means this was not JSX.
      if (!/[\s>/]/.test(src[j] ?? "")) return false;
    }
    // Validate the attribute list shape before committing, so a
    // generic like <T extends Foo> in a type position that reached
    // here is rejected instead of swallowing following code.
    // (Attribute values may contain > inside strings/braces, so
    // this is a shallow scan; the real parse below re-walks it.)
    if (!fragment && !looksLikeTag(j)) return false;

    i = j;
    const attrs = fragment
      ? { names: new Set(), ariaHidden: false, iconClass: false, attrBranch: [], selfClosing: false }
      : parseAttributes(); // consumes up to > or />
    const parent = elements[elements.length - 1];
    // Attribute copy is excluded only by data-i18n-skip (self or
    // ancestor), exactly like runtime processAttributes; the
    // aria-hidden/icon exclusions below are text-node rules.
    const i18nSkip = Boolean(parent?.i18nSkip || attrs.names.has("data-i18n-skip"));
    if (!i18nSkip) foundAttrBranch.push(...attrs.attrBranch);
    if (attrs.selfClosing) return true;

    const excluded = Boolean(
      parent?.excluded
      || attrs.names.has("data-i18n-skip")
      || attrs.ariaHidden
      || attrs.iconClass,
    );
    elements.push({ tag, excluded, i18nSkip });
    scanChildren(tag);
    elements.pop();
    return true;
  }

  /** Shallow check: from just after the tag name, a > or /> closes
   *  the tag before any character that cannot appear in attributes. */
  function looksLikeTag(j) {
    let depth = 0;
    while (j < n) {
      const c = src[j];
      // Comments may sit between attributes (DashboardLayout) and
      // contain characters that would otherwise end the tag scan.
      if (depth === 0 && c === "/" && src[j + 1] === "/") {
        while (j < n && src[j] !== "\n") j++;
        continue;
      }
      if (depth === 0 && c === "/" && src[j + 1] === "*") {
        j += 2;
        while (j < n && !(src[j] === "*" && src[j + 1] === "/")) j++;
        j = Math.min(n, j + 2);
        continue;
      }
      if (depth === 0) {
        if (c === ">") return true;
        if (c === "/" && src[j + 1] === ">") return true;
        if (c === "<" || c === ";" || c === ")") return false;
      }
      if (c === '"' || c === "'") {
        const q = c;
        j++;
        while (j < n && src[j] !== q) { if (src[j] === "\\") j++; j++; }
      } else if (c === "`") {
        j++;
        while (j < n && src[j] !== "`") { if (src[j] === "\\") j++; j++; }
      } else if (c === "{") depth++;
      else if (c === "}") { if (depth === 0) return false; depth--; }
      j++;
    }
    return false;
  }

  /** Parse attributes from i (just after tag name) through > or />. */
  function parseAttributes() {
    const names = new Set();
    const attrBranch = [];
    let ariaHidden = false;
    let iconClass = false;
    while (i < n) {
      while (i < n && /\s/.test(src[i])) i++;
      if (src[i] === "/" && src[i + 1] === "/") { skipLineComment(); continue; }
      if (src[i] === "/" && src[i + 1] === "*") { skipBlockComment(); continue; }
      if (src[i] === "/" && src[i + 1] === ">") { i += 2; return { names, ariaHidden, iconClass, attrBranch, selfClosing: true }; }
      if (src[i] === ">") { i++; return { names, ariaHidden, iconClass, attrBranch, selfClosing: false }; }
      if (src[i] === "{") { // spread {...props}
        i++;
        scanCode(true);
        if (src[i] === "}") i++;
        continue;
      }
      const m = /^[^\s=/>{]+/.exec(src.slice(i));
      if (!m) { i++; continue; } // defensive: always progress
      const name = m[0];
      names.add(name);
      i += name.length;
      while (i < n && /\s/.test(src[i])) i++;
      if (src[i] !== "=") continue; // boolean attribute
      i++;
      while (i < n && /\s/.test(src[i])) i++;
      let value = null; // literal string value, when statically known
      let rawExpr = null;
      if (src[i] === '"' || src[i] === "'") {
        const q = src[i];
        const start = ++i;
        while (i < n && src[i] !== q) i++;
        value = src.slice(start, i);
        if (i < n) i++;
      } else if (src[i] === "{") {
        const start = i;
        i++;
        scanCode(true);
        rawExpr = src.slice(start + 1, i);
        if (src[i] === "}") i++;
        const lit = /^\s*(["'])([\s\S]*)\1\s*$/.exec(rawExpr);
        if (lit) value = lit[2];
        // Attribute-branch copy (round 46); recorded by the caller
        // once the element's own data-i18n-skip (which may follow
        // this attribute) is known.
        for (const leaf of attributeBranchLeaves(name, rawExpr)) {
          attrBranch.push({ text: leaf.text, line: lineAt(start + 1 + leaf.offset) });
        }
      }
      if (name === "aria-hidden"
          && (value === "true" || /^\s*true\s*$/.test(rawExpr ?? ""))) {
        ariaHidden = true;
      }
      if ((name === "className" || name === "class")
          && ((value ?? "").includes("material-symbols")
              || (rawExpr ?? "").includes("material-symbols"))) {
        iconClass = true;
      }
    }
    return { names, ariaHidden, iconClass, attrBranch, selfClosing: true };
  }

  function scanChildren(tag) {
    while (i < n) {
      if (src[i] === "<" && src[i + 1] === "/") {
        // Closing tag: consume through > and return to the caller.
        while (i < n && src[i] !== ">") i++;
        if (i < n) i++;
        return;
      }
      if (src[i] === "{") {
        const exprStart = i + 1;
        i++;
        scanCode(true);
        const rawExpr = src.slice(exprStart, i);
        if (src[i] === "}") i++;
        recordTernary(rawExpr, exprStart);
        continue;
      }
      if (src[i] === "<") {
        if (tryParseElement()) continue;
        // A literal < in text is invalid JSX; treat as text and move on.
        record("<", i);
        i++;
        continue;
      }
      const start = i;
      while (i < n && src[i] !== "<" && src[i] !== "{") i++;
      record(src.slice(start, i), start);
    }
  }

  scanCode(false);
  return { text: found, ternary: foundTernary, attrBranch: foundAttrBranch };
}

/**
 * Eligible literals of one tier under srcDir:
 * Map literal -> first "relative/path.tsx:line".
 */
function tierLiterals(srcDir, scanSource) {
  const found = new Map();
  for (const file of walkSrc(srcDir).sort()) {
    const src = readFileSync(file, "utf8");
    for (const { text, line } of scanSource(src)) {
      if (!found.has(text)) found.set(text, `${path.relative(srcDir, file)}:${line}`);
    }
  }
  return found;
}

export function jsxTextLiterals(srcDir) {
  return tierLiterals(srcDir, scanJsxTextSource);
}

export function jsxTernaryLiterals(srcDir) {
  return tierLiterals(srcDir, scanJsxTernarySource);
}

export function jsxAttrBranchLiterals(srcDir) {
  return tierLiterals(srcDir, scanJsxAttrBranchSource);
}

/**
 * Shared shrink-only baseline ratchet for both tiers. Returns
 * { errors, stats, missing, stale } where missing is a Map of
 * literal -> first location for literals not in core, and stale
 * is the sorted list of baseline entries no longer missing.
 */
export function checkBaselineTier({
  literals, coreKeysPath, baselinePath, baselineFile, baselineMax,
  kind, baselineKind, translateHint,
}) {
  const errors = [];
  const coreKeys = JSON.parse(readFileSync(coreKeysPath, "utf8"));
  const coreSet = new Set(coreKeys);

  let baseline = [];
  try {
    baseline = JSON.parse(readFileSync(baselinePath, "utf8"));
  } catch (e) {
    errors.push(`${baselineFile}: ${e.message}`);
  }
  if (!Array.isArray(baseline) || baseline.some((k) => typeof k !== "string" || !k || k !== k.trim())) {
    errors.push(`${baselineFile}: must be an array of non-empty trimmed strings`);
    baseline = [];
  }
  if (new Set(baseline).size !== baseline.length)
    errors.push(`${baselineFile}: duplicate baseline entries`);
  const sorted = [...baseline].sort();
  if (baseline.some((k, idx) => k !== sorted[idx]))
    errors.push(`${baselineFile}: entries must be sorted (reviewable diffs, shrink-only)`);
  if (baseline.length > baselineMax)
    errors.push(
      `${baselineFile}: ${baseline.length} entries exceeds the ratchet ceiling ` +
        `${baselineMax} — the baseline only shrinks; ${translateHint} ` +
        `(add it to i18n-core-keys.json and every locale) instead of baselining it`,
    );
  const baselineSet = new Set(baseline);

  const missing = new Map();
  for (const [literal, where] of literals) {
    if (!coreSet.has(literal)) missing.set(literal, where);
  }

  for (const [literal, where] of [...missing.entries()].sort(([a], [b]) => a.localeCompare(b))) {
    if (!baselineSet.has(literal))
      errors.push(
        `${kind} ${JSON.stringify(literal)} (${where}) is not a core key — add it to ` +
          `i18n-core-keys.json and translate it in every locale (do not add it to the ` +
          `${baselineKind} baseline; the baseline only shrinks)`,
      );
  }
  const stale = baseline.filter((literal) => !missing.has(literal)).sort();
  for (const literal of stale) {
    errors.push(
      `${baselineFile}: stale entry ${JSON.stringify(literal)} is no longer a ` +
        `missing ${kind} literal (promoted to core, reworded, or removed) — delete it ` +
        `from the baseline in the same change (or run --prune-baseline)`,
    );
  }

  return {
    errors,
    missing,
    stale,
    stats: {
      literals: literals.size,
      inCore: literals.size - missing.size,
      missing: missing.size,
      baseline: baseline.length,
      baselineMax,
    },
  };
}

/**
 * Run the JSX-text guard. Paths default to the real tree; tests
 * override srcDir / baselinePath to prove planted strings fail.
 */
export function checkJsxText({
  srcDir = path.join(WEB_ROOT, "src"),
  coreKeysPath = path.join(WEB_ROOT, "scripts", "i18n-core-keys.json"),
  baselinePath = path.join(WEB_ROOT, "scripts", "i18n-jsx-text-baseline.json"),
  // Test-only override for planted-baseline tests once a ceiling is 0.
  baselineMax = JSX_TEXT_BASELINE_MAX,
} = {}) {
  return checkBaselineTier({
    literals: jsxTextLiterals(srcDir),
    coreKeysPath,
    baselinePath,
    baselineFile: "i18n-jsx-text-baseline.json",
    baselineMax,
    kind: "JSX text",
    baselineKind: "JSX-text",
    translateHint: "translate new JSX text",
  });
}

/**
 * Run the JSX ternary/logical string guard (round 45). Same
 * options and return shape as checkJsxText.
 */
export function checkJsxTernary({
  srcDir = path.join(WEB_ROOT, "src"),
  coreKeysPath = path.join(WEB_ROOT, "scripts", "i18n-core-keys.json"),
  baselinePath = path.join(WEB_ROOT, "scripts", "i18n-jsx-ternary-baseline.json"),
  // Test-only override for planted-baseline tests once a ceiling is 0.
  baselineMax = JSX_TERNARY_BASELINE_MAX,
} = {}) {
  return checkBaselineTier({
    literals: jsxTernaryLiterals(srcDir),
    coreKeysPath,
    baselinePath,
    baselineFile: "i18n-jsx-ternary-baseline.json",
    baselineMax,
    kind: "JSX ternary/logical string",
    baselineKind: "JSX-ternary",
    translateHint: "translate new JSX expression copy",
  });
}

/**
 * Run the JSX attribute-branch string guard (round 46). Same
 * options and return shape as checkJsxText. The baseline starts
 * empty (every round-46 finding was promoted to core), so this
 * is effectively a require-core tier with the shrink-only
 * ratchet kept for pattern consistency.
 */
export function checkJsxAttrBranch({
  srcDir = path.join(WEB_ROOT, "src"),
  coreKeysPath = path.join(WEB_ROOT, "scripts", "i18n-core-keys.json"),
  baselinePath = path.join(WEB_ROOT, "scripts", "i18n-jsx-attr-branch-baseline.json"),
  // Test-only override for planted-baseline tests once a ceiling is 0.
  baselineMax = JSX_ATTR_BRANCH_BASELINE_MAX,
} = {}) {
  return checkBaselineTier({
    literals: jsxAttrBranchLiterals(srcDir),
    coreKeysPath,
    baselinePath,
    baselineFile: "i18n-jsx-attr-branch-baseline.json",
    baselineMax,
    kind: "JSX attribute-branch string",
    baselineKind: "JSX-attr-branch",
    translateHint: "translate new JSX attribute-branch copy",
  });
}

function main() {
  const prune = process.argv.includes("--prune-baseline");
  const tiers = [
    {
      label: "jsx-text",
      noun: "eligible JSX text literals",
      baselineFile: "i18n-jsx-text-baseline.json",
      newMissingPrefix: "JSX text ",
      ...checkJsxText(),
    },
    {
      label: "jsx-ternary",
      noun: "eligible JSX ternary/logical string literals",
      baselineFile: "i18n-jsx-ternary-baseline.json",
      newMissingPrefix: "JSX ternary/logical string ",
      ...checkJsxTernary(),
    },
    {
      label: "jsx-attr-branch",
      noun: "eligible JSX attribute-branch string literals",
      baselineFile: "i18n-jsx-attr-branch-baseline.json",
      newMissingPrefix: "JSX attribute-branch string ",
      ...checkJsxAttrBranch(),
    },
  ];
  for (const { label, noun, stats } of tiers) {
    console.log(
      `${label}: ${stats.literals} ${noun}, ${stats.inCore} in core, ` +
        `${stats.missing} missing (baseline ${stats.baseline}/${stats.baselineMax})`,
    );
  }
  const errors = tiers.flatMap((tier) => tier.errors);
  if (prune) {
    const newMissing = tiers.flatMap((tier) =>
      tier.errors.filter((e) => e.startsWith(tier.newMissingPrefix)));
    if (newMissing.length) {
      console.error(`\ncheck-jsx-text --prune-baseline refused: ${newMissing.length} new missing literal(s) must be translated first:`);
      for (const e of newMissing) console.error(`  - ${e}`);
      process.exit(1);
    }
    for (const tier of tiers) {
      const baselinePath = path.join(WEB_ROOT, "scripts", tier.baselineFile);
      const kept = JSON.parse(readFileSync(baselinePath, "utf8"))
        .filter((literal) => tier.missing.has(literal))
        .sort();
      writeFileSync(baselinePath, `${JSON.stringify(kept, null, 1)}\n`);
      console.log(
        `${tier.label}: pruned ${tier.stale.length} stale baseline ` +
          `entr${tier.stale.length === 1 ? "y" : "ies"}; baseline now ${kept.length}.`,
      );
    }
    return;
  }
  if (errors.length) {
    console.error(`\ncheck-jsx-text FAILED (${errors.length} error(s)):`);
    for (const e of errors) console.error(`  - ${e}`);
    process.exit(1);
  }
  console.log("\ncheck-jsx-text OK: no new hardcoded JSX text, ternary/logical or attribute-branch strings; baseline ratchets unchanged.");
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
