#!/usr/bin/env node
/**
 * check-i18n-residual.mjs — residual i18n guard (round 47):
 * hardcoded user-visible strings in the expression forms and
 * copy positions the earlier tiers do not scan.
 *
 * Earlier tiers (see check-i18n.mjs / check-jsx-text.mjs /
 * check-astro-text.mjs headers): explicit translate() literals,
 * static tracked-attribute literals (round 42), static
 * label:/title: object-prop literals (round 43), JSX text
 * (round 44), JSX expression-children branch strings (round 45),
 * tracked-attribute branch strings (round 46), Astro template
 * text + attribute branches (rounds 45-46). The round-46 header
 * listed the residuals this guard now covers, in three
 * expression forms, each pinned in its own shrink-only baseline
 * with the exact check-jsx-text.mjs ratchet semantics (shared
 * checkBaselineTier: new missing literal fails, stale baseline
 * entry fails, ceiling below pins the baseline size,
 * --prune-baseline only drops stale entries):
 *
 *   branch   string leaves in render position of a
 *            conditional/logical tree (cond ? "Save" : "Cancel",
 *            label || "Search", x && "Shown", parenthesized /
 *            as / ! wrapped plain literals) in copy positions
 *            other than the two already guarded (JSX children,
 *            tracked attributes): copy-bearing object props
 *            ({ label: cond ? …, description: …, text: …,
 *            message: …, hint: … }), non-tracked copy attributes
 *            (message={…}, hint={…}, description={…}, …), and
 *            UI-sink call arguments (notify.success/error/info/
 *            warning, alert, confirm, translate, and React state
 *            setters named set*Error/set*Message/set*Warning).
 *            Branch strings inside a template substitution in
 *            one of those positions (`… ${cond ? "found" :
 *            "not found"}`) count here too.
 *   template template literals with substitutions whose static
 *            text is copy, in any copy position above plus JSX
 *            children and tracked attributes (where branch
 *            strings are already guarded but a composed template
 *            never matches a literal-map key, so it stays English
 *            in every locale). The pinned form replaces each
 *            substitution with {…}: `Delete ${name}?` pins as
 *            "Delete {…}?". Promotion means restructuring the
 *            call site (translate the composed variants, split
 *            fragments), not adding the pattern to core.
 *   concat   string concatenation building copy ("Failed: " +
 *            err, all-static pieces joined) in the same copy
 *            positions, pinned in the same {…} pattern form.
 *
 * Template/concat are additionally scanned in return statements
 * and variable declarations — the positions the round-47 audit
 * found real composed copy in (`return "Your session expired.
 * Sign in again to " + what + "."`) — but only under a stricter
 * prose rule, because those positions do not by themselves prove
 * user visibility: the pattern must contain whitespace-separated
 * prose words and must not look like a URL/path/data-URI/config
 * assignment/shell fragment (see isProsePattern). Branch strings
 * in return/variable positions are NOT scanned: the audit found
 * them dominated by enum/status tokens (cond ? "configured" :
 * "other"), so that remains a documented residual, as do static
 * strings in the expanded copy positions (description: "…",
 * notify.error("…"), setError("…") — only their branch/
 * template/concat forms are guarded here; static label:/title:
 * and tracked attributes were already guarded), string arrays,
 * assignments, .push() copy, throw/Error messages, console.*,
 * className templates, and .astro frontmatter (the Layout
 * default title is the known instance; .astro template text and
 * attribute branches are check-astro-text.mjs's tiers).
 *
 * Eligibility is isCopyCandidate from check-jsx-text.mjs (URLs,
 * hostnames, paths, versions, identifier-shaped tokens, shell
 * commands, unit/brand tokens excluded there), plus the pattern
 * rules above. JSX-child findings keep the ternary tier's
 * ancestor exclusions (data-i18n-skip, aria-hidden,
 * material-symbols icon class, direct-parent runtime skipTags);
 * attribute findings keep the attribute tier's data-i18n-skip
 * self/ancestor exclusion. Two exact patterns are allowlisted
 * in NON_COPY_PATTERNS because their composed variants are
 * already core keys pinned by another test (Monaco skip-link).
 *
 * Round-47 audit: branch 114 eligible unique literals, 24 in
 * core, 90 missing; template 175 eligible patterns, all missing
 * (patterns are never core keys); concat 4 eligible patterns,
 * all missing. The scanner is a small hand-written JSX-aware
 * lexer + anchor extraction + expression parser (Node built-ins
 * only, like the other guards; no parser dependency). Its
 * inventory was cross-checked against the TypeScript compiler
 * AST at introduction (round 47): identical branch set, and
 * template/concat sets identical after the prose/non-copy
 * pattern exclusions above (plus one template+conditional
 * concatenation the AST audit's string-operand rule missed).
 *
 * Run: `node scripts/check-i18n-residual.mjs` (from web/, or
 * anywhere), `pnpm check:i18n-residual`, or via the web unit
 * tests (web/tests/i18nResidualText.test.ts). Wired into
 * `pnpm test` next to the other i18n guards.
 */

import { readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  checkBaselineTier,
  isCopyCandidate,
  TRANSLATABLE_ATTRIBUTES,
} from "./check-jsx-text.mjs";

const WEB_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Ratchet ceilings: the round-47 counts of eligible literals
 * missing from core per form. Lower as entries are promoted /
 * restructured and pruned; never raise to make new copy pass.
 */
export const RESIDUAL_BRANCH_BASELINE_MAX = 90;
export const RESIDUAL_TEMPLATE_BASELINE_MAX = 175;
export const RESIDUAL_CONCAT_BASELINE_MAX = 4;

/**
 * Exact composed patterns that are not untranslated copy: their
 * substitutions range over a closed set whose composed variants
 * are already core keys, pinned by web/tests/monacoAriaSkip.test.ts
 * (MonacoEditor skip-link / Translator step ariaLabels).
 */
export const NON_COPY_PATTERNS = new Set([
  "Skip past {…}",
  "{…} editor",
]);

/** Object props whose value renders as copy (config/status objects). */
export const COPY_OBJECT_PROPS = new Set([
  "label", "title", "description", "message", "text", "hint",
  "heading", "subheading", "subtitle", "caption", "placeholder",
  "tooltip", "ariaLabel", "headline", "body", "emptyText",
  "helperText", "header", "footer", "alt",
]);

/** JSX attributes / component props whose value renders as copy. */
export const COPY_ATTRIBUTES = new Set([
  ...TRANSLATABLE_ATTRIBUTES,
  "message", "hint", "description", "heading", "subheading",
  "subtitle", "caption", "text", "emptyText", "helperText",
  "header", "footer", "tooltip",
]);

const SINK_IDENTS = new Set(["translate", "alert", "confirm"]);
const SINK_SETTER = /^set(?:[A-Z]\w*)?(?:Error|Message|Warning)$/;
const NOTIFY_METHODS = new Set(["success", "error", "info", "warning"]);

/** Direct-parent tags the runtime never translates (runtime.ts). */
const SKIP_TAGS = new Set([
  "script", "style", "code", "pre",
  "colgroup", "table", "thead", "tbody", "tfoot", "tr",
  "select", "datalist", "optgroup",
]);

const KEYWORDS_BEFORE_EXPR = new Set([
  "return", "case", "typeof", "void", "delete", "in", "of",
  "instanceof", "new", "yield", "await", "else", "do", "throw",
]);

/**
 * Is a composed pattern (template/concat, {…} placeholders)
 * non-copy by shape alone, whatever the position? URLs, data
 * URIs and absolute/home paths are identifiers, not copy.
 */
export function isNonCopyPattern(pattern) {
  if (NON_COPY_PATTERNS.has(pattern)) return true;
  if (pattern.includes("://")) return true; // URL
  if (/^data:/i.test(pattern)) return true; // data URI
  if (/^(\/|~\/|\.\/|\.\.\/)/.test(pattern)) return true; // path
  return false;
}

/**
 * Stricter eligibility for return/variable positions, which do
 * not prove user visibility: whitespace-separated prose words,
 * single line, and not a config assignment (KEY=…), shell
 * fragment (--flag …, npm install -g …) or path join ({…}/…).
 */
export function isProsePattern(pattern) {
  if (isNonCopyPattern(pattern)) return false;
  if (pattern.includes("\n")) return false; // code/config snippet
  if (pattern.includes("=")) return false; // env/config assignment
  if (pattern.startsWith("{…}/")) return false; // path join
  if (/^--?[a-z]/i.test(pattern)) return false; // shell flag fragment
  if (/^(cargo|npm|pnpm|npx|bun|node|pip|pip3|brew|apt|apt-get|curl|wget|git|docker|go|python3?)\s+\S/.test(pattern)
      && /(^|\s)(--?[a-z]|\||&&)/.test(pattern)) return false; // shell command
  // At least two prose words and some whitespace (a filename or
  // identifier like openproxy-db-{…}.json has no whitespace;
  // "Showing {…}-{…} of {…}" and "Pool: {…} (inactive/missing)"
  // are prose despite the punctuation around the placeholders).
  if (!/\s/.test(pattern)) return false;
  const words = pattern.replaceAll("{…}", " ").match(/[A-Za-z]{2,}/g) ?? [];
  return words.length >= 2;
}

/** Copy-position eligibility for a composed pattern + its static parts. */
function isCopyPattern(pattern, parts) {
  if (isNonCopyPattern(pattern)) return false;
  return parts.some((part) => isCopyCandidate(part.trim()));
}

function walkSrc(dir, out = []) {
  for (const entry of readdirSync(dir)) {
    const p = path.join(dir, entry);
    if (statSync(p).isDirectory()) walkSrc(p, out);
    else if (/\.(ts|tsx|jsx)$/.test(entry)) out.push(p);
  }
  return out;
}

// --- lexer ---
//
// Produces a flat token stream for code positions (JSX text and
// static attribute values are opaque and produce no tokens;
// JSX expression containers emit { } punct tokens around their
// contents so anchor slicing stays balanced) plus regions for
// JSX children/attribute containers with their exclusion flags.
// Template tokens carry their decoded static parts and each
// substitution's own token array.

function readEscape(s, i) {
  const c = s[i + 1];
  if (c === undefined) return { text: "\\", length: 1 };
  const simple = { n: "\n", r: "\r", t: "\t", b: "\b", f: "\f", v: "\v" };
  if (simple[c] !== undefined) return { text: simple[c], length: 2 };
  if (c === "\n") return { text: "", length: 2 };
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

const OPERATORS = [
  ">>>=", "...", "===", "!==", "**=", "<<=", ">>=", "&&=", "||=", "??=",
  "=>", "==", "!=", "<=", ">=", "&&", "||", "??", "?.", "++", "--",
  "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "**", "<<", ">>>", ">>",
];

function lexSource(src) {
  const tokens = [];
  const regions = []; // { kind, name, start, end, element, ancestorSkip }
  const elements = [];
  const n = src.length;
  let i = 0;

  function skipLineComment() {
    while (i < n && src[i] !== "\n") i++;
  }
  function skipBlockComment() {
    i += 2;
    while (i < n && !(src[i] === "*" && src[i + 1] === "/")) i++;
    i = Math.min(n, i + 2);
  }
  function readQuoted(quote) {
    const pos = i;
    i++;
    let value = "";
    while (i < n && src[i] !== quote) {
      if (src[i] === "\\") {
        const esc = readEscape(src, i);
        value += esc.text;
        i += esc.length;
      } else {
        value += src[i];
        i++;
      }
    }
    i = Math.min(n, i + 1);
    return { type: "string", value, pos };
  }
  function skipRegex() {
    const pos = i;
    i++;
    let inClass = false;
    while (i < n && src[i] !== "\n") {
      const c = src[i];
      if (c === "\\") { i += 2; continue; }
      if (c === "[") inClass = true;
      else if (c === "]") inClass = false;
      else if (c === "/" && !inClass) { i++; break; }
      i++;
    }
    while (i < n && /[a-z]/i.test(src[i])) i++;
    return { type: "regex", value: null, pos };
  }
  function readTemplate() {
    const pos = i;
    i++; // opening backtick
    const parts = [];
    const subs = [];
    let part = "";
    while (i < n) {
      const c = src[i];
      if (c === "\\") {
        const esc = readEscape(src, i);
        part += esc.text;
        i += esc.length;
        continue;
      }
      if (c === "`") { i++; break; }
      if (c === "$" && src[i + 1] === "{") {
        parts.push(part);
        part = "";
        i += 2;
        const sub = [];
        scanCode(true, sub);
        subs.push(sub);
        if (src[i] === "}") i++;
        continue;
      }
      part += c === "\r" ? "\n" : c;
      i += c === "\r" && src[i + 1] === "\n" ? 2 : 1;
    }
    parts.push(part);
    return { type: "template", value: subs.length ? null : parts[0], parts, subs, pos };
  }

  /**
   * Lex JS/TS code into sink. With endAtBrace, stop (without
   * consuming) at the unmatched } closing the caller's container.
   */
  function scanCode(endAtBrace, sink) {
    let depth = 0;
    let prevValue = false;
    while (i < n) {
      const c = src[i];
      if (/\s/.test(c)) { i++; continue; }
      if (c === "/" && src[i + 1] === "/") { skipLineComment(); continue; }
      if (c === "/" && src[i + 1] === "*") { skipBlockComment(); continue; }
      if (c === "}" && depth === 0 && endAtBrace) return;
      if (c === "{") {
        sink.push({ type: "punct", value: "{", pos: i });
        depth++; i++; prevValue = false; continue;
      }
      if (c === "}") {
        sink.push({ type: "punct", value: "}", pos: i });
        depth--; i++; prevValue = true; continue;
      }
      if (c === '"' || c === "'") { sink.push(readQuoted(c)); prevValue = true; continue; }
      if (c === "`") { sink.push(readTemplate()); prevValue = true; continue; }
      if (c === "/" && !prevValue && src[i + 1] !== "=") {
        sink.push(skipRegex()); prevValue = true; continue;
      }
      if (c === "<" && !prevValue && /[A-Za-z>]/.test(src[i + 1] ?? "")) {
        if (tryParseElement(sink)) { prevValue = true; continue; }
      }
      if (/[A-Za-z_$]/.test(c)) {
        const start = i;
        while (i < n && /[\w$]/.test(src[i])) i++;
        const word = src.slice(start, i);
        sink.push({ type: "ident", value: word, pos: start });
        prevValue = !KEYWORDS_BEFORE_EXPR.has(word) && word !== "function" && word !== "class";
        continue;
      }
      if (/[0-9]/.test(c) || (c === "." && /[0-9]/.test(src[i + 1] ?? ""))) {
        const start = i;
        while (i < n && /[\w.]/.test(src[i])) i++;
        sink.push({ type: "number", value: null, pos: start });
        prevValue = true;
        continue;
      }
      let op = null;
      for (const candidate of OPERATORS) {
        if (!src.startsWith(candidate, i)) continue;
        if (candidate === "?." && /[0-9]/.test(src[i + 2] ?? "")) continue;
        op = candidate;
        break;
      }
      if (!op) op = c;
      sink.push({ type: "punct", value: op, pos: i });
      i += op.length;
      prevValue = op === ")" || op === "]" || op === "++" || op === "--";
    }
  }

  /** Shallow tag-shape check (same rule as check-jsx-text.mjs). */
  function looksLikeTag(j) {
    let depth = 0;
    while (j < n) {
      const c = src[j];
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

  function tryParseElement(sink) {
    let j = i + 1;
    let tag = "";
    let fragment = false;
    if (src[j] === ">") {
      fragment = true;
      j++;
    } else {
      const m = /^[A-Za-z][\w$.-]*/.exec(src.slice(j));
      if (!m) return false;
      tag = m[0];
      j += tag.length;
      if (!/[\s>/]/.test(src[j] ?? "")) return false;
      if (!looksLikeTag(j)) return false;
    }
    const pos = i;
    i = j;
    sink.push({ type: "jsx", value: tag, pos });
    const parent = elements[elements.length - 1];
    const element = { tag, excluded: Boolean(parent?.excluded), i18nSkip: Boolean(parent?.i18nSkip) };
    const ancestorSkip = element.i18nSkip;
    let selfClosing = false;
    if (!fragment) {
      // Attribute list through > or />.
      for (;;) {
        while (i < n && /\s/.test(src[i])) i++;
        if (src[i] === "/" && src[i + 1] === "/") { skipLineComment(); continue; }
        if (src[i] === "/" && src[i + 1] === "*") { skipBlockComment(); continue; }
        if (src[i] === "/" && src[i + 1] === ">") { i += 2; selfClosing = true; break; }
        if (src[i] === ">") { i++; break; }
        if (i >= n) { selfClosing = true; break; }
        if (src[i] === "{") { // spread {...props}
          sink.push({ type: "punct", value: "{", pos: i });
          i++;
          scanCode(true, sink);
          if (src[i] === "}") { sink.push({ type: "punct", value: "}", pos: i }); i++; }
          continue;
        }
        const m = /^[^\s=/>{]+/.exec(src.slice(i));
        if (!m) { i++; continue; }
        const name = m[0];
        i += name.length;
        while (i < n && /\s/.test(src[i])) i++;
        let value = null;
        let rawExpr = null;
        if (src[i] === "=") {
          i++;
          while (i < n && /\s/.test(src[i])) i++;
          if (src[i] === '"' || src[i] === "'") {
            const q = src[i];
            const start = ++i;
            while (i < n && src[i] !== q) i++;
            value = src.slice(start, i);
            if (i < n) i++;
          } else if (src[i] === "{") {
            const exprStart = i + 1;
            sink.push({ type: "punct", value: "{", pos: i });
            i++;
            const start = sink.length;
            scanCode(true, sink);
            rawExpr = src.slice(exprStart, i);
            if (sink === tokens) {
              regions.push({ kind: "attr", name, start, end: sink.length, element, ancestorSkip });
            }
            if (src[i] === "}") { sink.push({ type: "punct", value: "}", pos: i }); i++; }
          }
        }
        if (name === "data-i18n-skip") element.i18nSkip = true;
        if (name === "aria-hidden"
            && (value === "true" || /^\s*true\s*$/.test(rawExpr ?? ""))) {
          element.excluded = true;
        }
        if ((name === "className" || name === "class")
            && ((value ?? "").includes("material-symbols")
                || (rawExpr ?? "").includes("material-symbols"))) {
          element.excluded = true;
        }
      }
    }
    if (element.i18nSkip) element.excluded = true;
    if (selfClosing) return true;
    elements.push(element);
    // Children through the matching closing tag.
    while (i < n) {
      if (src[i] === "<" && src[i + 1] === "/") {
        while (i < n && src[i] !== ">") i++;
        if (i < n) i++;
        break;
      }
      if (src[i] === "{") {
        sink.push({ type: "punct", value: "{", pos: i });
        i++;
        const start = sink.length;
        scanCode(true, sink);
        if (sink === tokens) {
          regions.push({ kind: "jsx-child", name: null, start, end: sink.length, element, ancestorSkip });
        }
        if (src[i] === "}") { sink.push({ type: "punct", value: "}", pos: i }); i++; }
        continue;
      }
      if (src[i] === "<") {
        if (tryParseElement(sink)) continue;
        i++;
        continue;
      }
      while (i < n && src[i] !== "<" && src[i] !== "{") i++;
    }
    elements.pop();
    return true;
  }

  scanCode(false, tokens);
  return { tokens, regions };
}

// --- expression parser ---
//
// Parses one copy-position expression slice and records leaves:
// { form: "branch" | "template" | "concat", text, pos }.
// Static string leaves are recorded internally (form "static")
// only so a following || / ?? can upgrade them to branch; they
// are dropped at the end (static forms are earlier tiers' or a
// documented residual). Anything not in render position —
// ternary tests, && conditions, comparisons, call arguments,
// object/array contents, member/call tails — rolls its records
// back, mirroring jsxExpressionStringLeaves in check-jsx-text.mjs.

const BINARY_OPS = new Set([
  "===", "!==", "==", "!=", "<", ">", "<=", ">=",
  "*", "/", "%", "**", "&", "|", "^", "<<", ">>", ">>>",
]);
const ASSIGNMENT_OPS = new Set([
  "=", "+=", "-=", "*=", "/=", "%=", "**=", "&=", "|=", "^=",
  "<<=", ">>=", ">>>=", "&&=", "||=", "??=",
]);

function parseExpression(tokens, start, end, opts, records) {
  let pos = start;
  const peek = () => (pos < end ? tokens[pos] : undefined);
  const atPunct = (v) => peek()?.type === "punct" && peek().value === v;
  const atIdent = (v) => peek()?.type === "ident" && peek().value === v;

  function skipBalanced(open, close) {
    let depth = 0;
    while (pos < end) {
      const t = tokens[pos++];
      if (t.type === "punct" && t.value === open) depth++;
      else if (t.type === "punct" && t.value === close && --depth === 0) return;
    }
  }
  function skipBalancedAngles() {
    let depth = 0;
    while (pos < end) {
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
    if (atPunct("{")) skipBalanced("{", "}");
    else parseConditional(false);
  }
  function skipFunctionLike() {
    pos++; // function / class
    while (pos < end) {
      if (atPunct("{")) { skipBalanced("{", "}"); return; }
      if (atPunct("(")) { skipBalanced("(", ")"); continue; }
      if (atPunct("[")) { skipBalanced("[", "]"); continue; }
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
    } else if (atPunct("{")) skipBalanced("{", "}");
    else if (atPunct("(")) skipBalanced("(", ")");
    else if (atPunct("[")) skipBalanced("[", "]");
    else if (atPunct("-")) {
      pos++;
      if (peek()?.type === "number") pos++;
    } else return;
    while (atPunct("[") || atPunct("<")) {
      if (atPunct("[")) skipBalanced("[", "]");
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

  function recordString(text, tokenPos, branched) {
    const trimmed = text.trim();
    if (!trimmed) return;
    if (branched && !opts.noBranch && isCopyCandidate(trimmed)) {
      records.push({ form: "branch", text: trimmed, pos: tokenPos });
    } else if (!branched) {
      records.push({ form: "static", text: trimmed, pos: tokenPos });
    }
  }
  function recordPattern(form, pattern, parts, tokenPos) {
    const trimmed = pattern.trim();
    if (!trimmed) return;
    const eligible = opts.proseOnly
      ? isProsePattern(trimmed)
      : isCopyPattern(trimmed, parts);
    if (eligible) records.push({ form, text: trimmed, pos: tokenPos });
  }

  // Primary: returns a descriptor for concatenation:
  // { kind: "string", text } | { kind: "template", pattern, parts }
  // | { kind: "opaque" }.
  function parsePrimary(branched) {
    const t = peek();
    if (!t) return { kind: "opaque" };
    if (t.type === "string" || (t.type === "template" && t.value !== null)) {
      pos++;
      recordString(t.value, t.pos, branched);
      return { kind: "string", text: t.value };
    }
    if (t.type === "template") {
      pos++;
      const pattern = t.parts.join("{…}");
      recordPattern("template", pattern, t.parts, t.pos);
      // Branch/template/concat leaves inside substitutions are
      // user-visible fragments of the same copy position.
      for (const sub of t.subs) parseExpression(sub, 0, sub.length, opts, records);
      return { kind: "template", pattern, parts: t.parts };
    }
    if (t.type === "number" || t.type === "regex" || t.type === "jsx") {
      pos++;
      return { kind: "opaque" };
    }
    if (t.type === "ident") {
      if (t.value === "function" || t.value === "class") {
        skipFunctionLike();
        return { kind: "opaque" };
      }
      pos++;
      if (atPunct("=>")) { pos++; skipArrowBody(); }
      return { kind: "opaque" };
    }
    if (atPunct("(")) {
      const save = pos;
      const mark = records.length;
      pos++;
      // A parenthesized plain literal escapes the static tiers'
      // regexes, so it counts as a branch-form leaf.
      parseConditional(true);
      if (atPunct(")")) {
        pos++;
        if (atPunct("=>")) {
          records.length = mark;
          pos++;
          skipArrowBody();
        }
        return { kind: "opaque" };
      }
      pos = save;
      records.length = mark;
      skipBalanced("(", ")");
      if (atPunct("=>")) { pos++; skipArrowBody(); }
      return { kind: "opaque" };
    }
    if (atPunct("[")) { skipBalanced("[", "]"); return { kind: "opaque" }; }
    if (atPunct("{")) { skipBalanced("{", "}"); return { kind: "opaque" }; }
    if (atPunct("<")) {
      skipBalancedAngles();
      return parseOperand(branched);
    }
    pos++; // defensive: always make progress
    return { kind: "opaque" };
  }

  function parseOperand(branched) {
    const t = peek();
    if (!t) return { kind: "opaque" };
    if (
      (t.type === "punct" && ["!", "~", "+", "-", "++", "--", "..."].includes(t.value))
      || (t.type === "ident"
        && ["typeof", "void", "delete", "await", "yield", "new"].includes(t.value))
    ) {
      pos++;
      const mark = records.length;
      parseOperand(false);
      records.length = mark;
      parseTail(mark);
      return { kind: "opaque" };
    }
    const mark = records.length;
    let desc = parsePrimary(branched);
    if (!parseTail(mark)) desc = { kind: "opaque" };
    return desc;
  }

  // Continuations after a primary. Returns false when the primary
  // stops being the rendered value (member/call/index/tagged
  // template/++/--/assignment/comparison handled by caller for
  // binary ops); as/satisfies/non-null wrappers preserve it — a
  // wrapped plain literal counts as branch-form, like parens.
  function parseTail(mark) {
    let pure = true;
    for (;;) {
      if (atPunct(".") || atPunct("?.")) {
        records.length = mark;
        pure = false;
        pos++;
        if (peek()?.type === "ident") pos++;
        continue;
      }
      if (atPunct("[") || atPunct("(")) {
        records.length = mark;
        pure = false;
        if (atPunct("[")) skipBalanced("[", "]");
        else skipBalanced("(", ")");
        continue;
      }
      if (peek()?.type === "template") { // tagged template
        records.length = mark;
        pure = false;
        pos++;
        continue;
      }
      if (atPunct("!")) { pos++; continue; }
      if (atPunct("++") || atPunct("--")) {
        records.length = mark;
        pure = false;
        pos++;
        continue;
      }
      if (atIdent("as") || atIdent("satisfies")) {
        upgradeStatic(mark);
        pos++;
        skipType();
        continue;
      }
      if (atIdent("instanceof") || atIdent("in")) {
        records.length = mark;
        pure = false;
        pos++;
        parseOperand(false);
        continue;
      }
      const t = peek();
      if (t?.type === "punct" && ASSIGNMENT_OPS.has(t.value)) {
        records.length = mark;
        pure = false;
        pos++;
        parseConditional(false);
        continue;
      }
      return pure;
    }
  }

  function upgradeStatic(mark) {
    for (let k = records.length - 1; k >= mark; k--) {
      if (records[k].form !== "static") continue;
      if (!opts.noBranch && isCopyCandidate(records[k].text)) {
        records[k] = { ...records[k], form: "branch" };
      } else {
        records.splice(k, 1);
      }
    }
  }

  function parseAdditive(branched) {
    const mark = records.length;
    const operands = [parseOperand(branched)];
    while (atPunct("+") || atPunct("-")) {
      const op = peek().value;
      pos++;
      if (op === "-") { // arithmetic, not copy
        records.length = mark;
        parseOperand(false);
        while (atPunct("+") || atPunct("-")) { pos++; parseOperand(false); }
        return;
      }
      operands.push(parseOperand(false));
    }
    if (operands.length === 1) return;
    // Concatenation: at least one string/template operand.
    const parts = [];
    let pattern = "";
    let hasCopyOperand = false;
    for (const operand of operands) {
      if (operand.kind === "string") {
        pattern += operand.text;
        parts.push(operand.text);
        hasCopyOperand = true;
      } else if (operand.kind === "template") {
        pattern += operand.pattern;
        parts.push(...operand.parts);
        hasCopyOperand = true;
      } else {
        pattern += "{…}";
      }
    }
    const pos0 = tokens[start]?.pos ?? 0;
    records.length = mark; // operand leaves are subsumed by the pattern
    if (hasCopyOperand) recordPattern("concat", pattern, parts, pos0);
  }

  function parseComparison(branched) {
    const mark = records.length;
    parseAdditive(branched);
    for (;;) {
      const t = peek();
      if (t?.type === "punct" && BINARY_OPS.has(t.value)) {
        records.length = mark; // comparison operand, not copy
        pos++;
        parseAdditive(false);
        continue;
      }
      return;
    }
  }

  function parseAnd(branched) {
    let mark = records.length;
    parseComparison(branched);
    while (atPunct("&&")) {
      records.length = mark; // left of && is a condition
      pos++;
      mark = records.length;
      parseComparison(true);
    }
  }
  function parseOr(branched) {
    const mark = records.length;
    parseAnd(branched);
    while (atPunct("||") || atPunct("??")) {
      upgradeStatic(mark); // left of || / ?? renders when truthy
      pos++;
      parseAnd(true);
    }
  }
  function parseConditional(branched) {
    const mark = records.length;
    parseOr(branched);
    if (atPunct("?")) {
      records.length = mark; // test position is not copy
      pos++;
      parseConditional(true);
      if (atPunct(":")) pos++;
      parseConditional(true);
      return;
    }
    if (atPunct(",")) { // comma expression renders its last operand
      records.length = mark;
      pos++;
      parseConditional(branched);
    }
  }

  parseConditional(false);
}

// --- anchor extraction ---

/** End index of the expression slice starting at start. */
function sliceEnd(tokens, start, delimiters) {
  let depth = 0;
  for (let k = start; k < tokens.length; k++) {
    const t = tokens[k];
    if (t.type !== "punct") continue;
    if (t.value === "(" || t.value === "[" || t.value === "{") depth++;
    else if (t.value === ")" || t.value === "]" || t.value === "}") {
      if (depth === 0) return k;
      depth--;
    } else if (depth === 0 && delimiters.has(t.value)) return k;
  }
  return tokens.length;
}

/**
 * Scan one TS/TSX source string. Returns
 * { branch: [{text,line}], template: [...], concat: [...] }
 * eligible literals in copy positions (see header). Exported
 * for tests.
 */
export function scanResidualSource(src) {
  const { tokens, regions } = lexSource(src);
  const lineStarts = [0];
  for (let k = 0; k < src.length; k++) if (src[k] === "\n") lineStarts.push(k + 1);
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

  const records = [];
  const parseSlice = (start, end, opts) => {
    if (start < end) parseExpression(tokens, start, end, opts, records);
  };

  // JSX regions: children (template/concat only — branch strings
  // are the round-45 tier) and copy attributes (branch only for
  // non-tracked names — tracked branches are the round-46 tier).
  for (const region of regions) {
    if (region.kind === "jsx-child") {
      if (region.element.excluded) continue;
      if (SKIP_TAGS.has(region.element.tag)) continue;
      parseSlice(region.start, region.end, { noBranch: true, proseOnly: false });
    } else if (COPY_ATTRIBUTES.has(region.name)) {
      if (region.ancestorSkip || region.element.i18nSkip) continue;
      parseSlice(region.start, region.end, {
        noBranch: TRANSLATABLE_ATTRIBUTES.has(region.name),
        proseOnly: false,
      });
    }
  }

  const isPunct = (k, v) => tokens[k]?.type === "punct" && tokens[k].value === v;
  const isIdent = (k, v) => tokens[k]?.type === "ident" && (v === undefined || tokens[k].value === v);

  for (let k = 0; k < tokens.length; k++) {
    const t = tokens[k];
    if (t.type !== "ident") continue;

    // Copy-bearing object prop: { label: cond ? "Save" : "Cancel" }
    if (COPY_OBJECT_PROPS.has(t.value) && isPunct(k + 1, ":")
        && !isPunct(k - 1, ".") && !isPunct(k - 1, "?.") && !isPunct(k - 1, "?")) {
      parseSlice(k + 2, sliceEnd(tokens, k + 2, new Set([",", ";"])),
        { noBranch: false, proseOnly: false });
      continue;
    }

    // UI-sink call: notify.error(…), setError(…), alert(…), …
    if (t.value === "notify" && isPunct(k + 1, ".")
        && isIdent(k + 2) && NOTIFY_METHODS.has(tokens[k + 2].value)
        && isPunct(k + 3, "(")) {
      parseSlice(k + 4, sliceEnd(tokens, k + 4, new Set([","])),
        { noBranch: false, proseOnly: false });
      continue;
    }
    if ((SINK_IDENTS.has(t.value) || SINK_SETTER.test(t.value))
        && isPunct(k + 1, "(") && !isPunct(k - 1, ".")) {
      parseSlice(k + 2, sliceEnd(tokens, k + 2, new Set([","])),
        { noBranch: false, proseOnly: false });
      continue;
    }

    // Return statement: prose template/concat only.
    if (t.value === "return" && !isPunct(k - 1, ".")) {
      parseSlice(k + 1, sliceEnd(tokens, k + 1, new Set([";"])),
        { noBranch: true, proseOnly: true });
      continue;
    }

    // Variable declaration: prose template/concat only.
    if ((t.value === "const" || t.value === "let" || t.value === "var")
        && isIdent(k + 1)) {
      let eq = -1;
      if (isPunct(k + 2, "=")) {
        eq = k + 2;
      } else if (isPunct(k + 2, ":")) {
        // Type annotation: find = before , ; ) with no string/
        // template/JSX in between (string-literal union types
        // are not a copy position).
        let depth = 0;
        for (let m = k + 3; m < tokens.length; m++) {
          const u = tokens[m];
          if (u.type === "string" || u.type === "template" || u.type === "jsx") break;
          if (u.type !== "punct") continue;
          if (u.value === "(" || u.value === "[" || u.value === "{") depth++;
          else if (u.value === ")" || u.value === "]" || u.value === "}") {
            if (depth === 0) break;
            depth--;
          } else if (depth === 0 && u.value === "=") { eq = m; break; }
          else if (depth === 0 && (u.value === "," || u.value === ";")) break;
        }
      }
      if (eq !== -1) {
        parseSlice(eq + 1, sliceEnd(tokens, eq + 1, new Set([",", ";"])),
          { noBranch: true, proseOnly: true });
      }
    }
  }

  const out = { branch: [], template: [], concat: [] };
  for (const record of records) {
    if (record.form === "static") continue;
    out[record.form].push({ text: record.text, line: lineAt(record.pos) });
  }
  return out;
}

function tierLiterals(srcDir, form) {
  const found = new Map();
  for (const file of walkSrc(srcDir).sort()) {
    const src = readFileSync(file, "utf8");
    for (const { text, line } of scanResidualSource(src)[form]) {
      if (!found.has(text)) found.set(text, `${path.relative(srcDir, file)}:${line}`);
    }
  }
  return found;
}

export function residualBranchLiterals(srcDir) {
  return tierLiterals(srcDir, "branch");
}
export function residualTemplateLiterals(srcDir) {
  return tierLiterals(srcDir, "template");
}
export function residualConcatLiterals(srcDir) {
  return tierLiterals(srcDir, "concat");
}

function makeCheck(form, baselineFile, baselineMax, kind) {
  return function check({
    srcDir = path.join(WEB_ROOT, "src"),
    coreKeysPath = path.join(WEB_ROOT, "scripts", "i18n-core-keys.json"),
    baselinePath = path.join(WEB_ROOT, "scripts", baselineFile),
    // Test-only override for planted-baseline tests.
    baselineMax: maxOverride = baselineMax,
  } = {}) {
    return checkBaselineTier({
      literals: tierLiterals(srcDir, form),
      coreKeysPath,
      baselinePath,
      baselineFile,
      baselineMax: maxOverride,
      kind,
      baselineKind: `residual-${form}`,
      translateHint: `translate or restructure new ${kind} copy`,
    });
  };
}

/** Branch-form residual guard (round 47). See header. */
export const checkResidualBranch = makeCheck(
  "branch", "i18n-residual-branch-baseline.json",
  RESIDUAL_BRANCH_BASELINE_MAX, "residual branch string",
);
/** Template-form residual guard (round 47). See header. */
export const checkResidualTemplate = makeCheck(
  "template", "i18n-residual-template-baseline.json",
  RESIDUAL_TEMPLATE_BASELINE_MAX, "residual template string",
);
/** Concat-form residual guard (round 47). See header. */
export const checkResidualConcat = makeCheck(
  "concat", "i18n-residual-concat-baseline.json",
  RESIDUAL_CONCAT_BASELINE_MAX, "residual concatenation string",
);

function main() {
  const prune = process.argv.includes("--prune-baseline");
  const tiers = [
    {
      label: "residual-branch",
      noun: "eligible residual branch string literals",
      baselineFile: "i18n-residual-branch-baseline.json",
      newMissingPrefix: "residual branch string ",
      ...checkResidualBranch(),
    },
    {
      label: "residual-template",
      noun: "eligible residual template string patterns",
      baselineFile: "i18n-residual-template-baseline.json",
      newMissingPrefix: "residual template string ",
      ...checkResidualTemplate(),
    },
    {
      label: "residual-concat",
      noun: "eligible residual concatenation string patterns",
      baselineFile: "i18n-residual-concat-baseline.json",
      newMissingPrefix: "residual concatenation string ",
      ...checkResidualConcat(),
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
      console.error(`\ncheck-i18n-residual --prune-baseline refused: ${newMissing.length} new missing literal(s) must be translated/restructured first:`);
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
    console.error(`\ncheck-i18n-residual FAILED (${errors.length} error(s)):`);
    for (const e of errors) console.error(`  - ${e}`);
    process.exit(1);
  }
  console.log("\ncheck-i18n-residual OK: no new hardcoded branch/template/concat copy; baseline ratchets unchanged.");
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
