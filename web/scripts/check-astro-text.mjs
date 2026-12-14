#!/usr/bin/env node
/**
 * check-astro-text.mjs — Astro template text-node i18n guard
 * (round 45).
 *
 * How i18n works here (web/src/i18n/runtime.ts): the English source
 * string is the key. The runtime walks DOM text nodes under
 * document.body, trims each one, and looks the trimmed text up in
 * the locale map; a miss falls back to the English literal, so an
 * untranslated text node degrades to English rather than
 * blank/crash — but it is still a gap. Earlier tiers require every
 * explicit translate() literal, every static attribute literal
 * (placeholder/title/aria-label/aria-description/alt/label, round
 * 42), every static label:/title: object-prop literal (round 43)
 * and every JSX text node in .tsx/.jsx (round 44,
 * check-jsx-text.mjs) to be a core key
 * (web/scripts/i18n-core-keys.json, translated in every locale).
 * Raw text in .astro templates was the remaining unscanned tier:
 * most .astro pages are thin shells around React islands, but
 * landing/callback/index carry real hardcoded copy.
 *
 * This guard scans the template portion of every .astro file under
 * web/src and requires each eligible literal to be a core key —
 * except the pre-existing findings pinned in
 * web/scripts/i18n-astro-text-baseline.json. The baseline is a
 * ratchet, not an allowlist for new copy, with exactly the
 * check-jsx-text.mjs semantics:
 *   - a missing literal that is NOT in the baseline fails (new
 *     hardcoded template text must be added to core and translated
 *     in every locale instead);
 *   - a baseline entry that is no longer a missing eligible literal
 *     (promoted to core, reworded, or removed) fails as stale until
 *     it is deleted from the baseline in the same change, so the
 *     baseline can only shrink;
 *   - ASTRO_TEXT_BASELINE_MAX below pins the baseline size at its
 *     round-45 count, so growing the baseline file alone also fails.
 * `--prune-baseline` rewrites the baseline dropping stale entries;
 * it never adds entries and refuses to run while new missing
 * literals exist.
 *
 * Scope, precisely. Scanned: template text chunks (the text
 * between tags, expressions and comments — so fragments around an
 * {expression} or a nested element are separate literals, as in
 * the JSX tier), including <slot> fallback text, static <title>
 * text (browser-tab copy; the runtime only walks document.body,
 * but a hardcoded tab title is still untranslated copy, and Layout
 * title props are already core keys via the round-42 tier),
 * <textarea> default text, and markup nested inside a template
 * {expression} (e.g. {cond && <p>Copy</p>}), which is delegated to
 * check-jsx-text.mjs's scanner so both tiers share one markup
 * lexer for embedded elements. Eligibility (isCopyCandidate) and
 * entity decoding are imported from check-jsx-text.mjs, not
 * reimplemented, so the tiers cannot drift.
 *
 * Round 47 closes the three residual categories the round-45/46
 * scope notes left unscanned, as one residual tier with its own
 * shrink-only baseline
 * (web/scripts/i18n-astro-residual-baseline.json, ceiling
 * ASTRO_RESIDUAL_BASELINE_MAX, same ratchet semantics as above:
 * unbaselined missing fails, stale fails, growing the file past
 * the ceiling fails, --prune-baseline only drops stale entries):
 *   (a) inline <script> copy: string leaves assigned to a DOM
 *       text sink — .textContent/.innerText/.innerHTML (+= too),
 *       document.title, insertAdjacentHTML's HTML argument,
 *       alert/confirm/prompt arguments, and setAttribute values
 *       for the runtime-tracked attributes. Sink-based on
 *       purpose: every other script string (storage keys, class
 *       names, media queries, origins — Layout.astro's theme
 *       script is all of those) is not copy and needs no
 *       allowlist. Plain/ternary/logical/template leaves reuse
 *       check-jsx-text.mjs's jsxExpressionStringLeaves; a
 *       concatenation of literals is joined first (so an
 *       innerHTML string is split into the text-node fragments
 *       the runtime would actually look up, tags removed), and
 *       a literal fragment concatenated with a dynamic value
 *       ('Full URL: ' + href) is pinned as the fragment — it
 *       can never match a core key at runtime, so promoting it
 *       means changing the code, not just translating. The
 *       runtime's MutationObserver does translate script-set
 *       body text that exactly matches a core key, so promotion
 *       is sufficient for the plain assignments. External
 *       (src=) and non-JS-type scripts are not scanned, and a
 *       string routed through a variable first (var s = '...';
 *       el.textContent = s) is not tracked — assign literals at
 *       the sink, or add them to core by hand.
 *   (b) meta/head copy attributes: <meta> content= when
 *       name/property/itemprop is description, og:title,
 *       og:description, og:site_name, twitter:title or
 *       twitter:description (static or {'...'} literal; viewport,
 *       theme-color, generator, og:image and friends are not
 *       copy), plus static description= props (Layout's Props
 *       surface), set:text/set:html literals (Astro's text
 *       sinks; set:html is tag-split like innerHTML), and
 *       aria-valuetext/aria-roledescription, which the runtime
 *       does not track. The runtime only walks document.body,
 *       so head copy stays English even once promoted — the
 *       baseline pins the gap honestly, exactly as the static
 *       <title> text tier above already requires core keys the
 *       runtime cannot reach. title= and the other tracked
 *       attributes stay owned by check-i18n.mjs (no double-pin).
 *   (c) frontmatter copy: string literals bound to a copy-named
 *       identifier (title/pageTitle/metaDescription/SITE_TITLE/
 *       heading/subtitle/label/caption/placeholder/message/alt
 *       and plurals, as const/let/var, destructuring or parameter
 *       defaults — Layout.astro's default page title is the one
 *       live case), pure string arrays bound the same way, and
 *       object props under copy keys other than label:/title:
 *       (description/subtitle/heading/caption/placeholder/alt/
 *       aria-label/message — label:/title: object props are
 *       already required core by check-i18n.mjs's round-43 tier,
 *       which walks .astro files, so they are not double-pinned
 *       here). Arbitrary frontmatter strings (imports, route
 *       params like '_dynamic', path prefixes) carry no copy
 *       signal and stay unscanned, as do template {expression}
 *       string children — the same boundary as the JSX tier.
 * Round-47 audit: 12 eligible residual literals, 1 already core
 * (callback.astro's 'Copied!'), 11 missing pinned in the
 * residual baseline — 9 callback script strings, Layout's meta
 * description, and Layout's default title. No og:/twitter:,
 * description=, set:text/set:html or aria-valuetext literals
 * exist yet; those rules guard new copy only.
 *
 * Not scanned:
 *   - <style> raw contents (no content: "..." copy exists; a
 *     pseudo-element string would be a new residual);
 *   - HTML comments and JSX-style expression comments;
 *   - static attribute values beyond (b). The user-visible ones
 *     (placeholder/title/aria-label/aria-description/alt/label)
 *     are already required to be core keys by check-i18n.mjs,
 *     whose attribute tier walks .astro files too — rescanning
 *     them here would double-pin the same strings in two
 *     baselines. Non-copy attributes (class, href, id,
 *     directives) and input value= (the runtime never touches
 *     value; a submit-button label would be a new residual)
 *     stay outside both tiers.
 *
 * Round 46: the 4 baseline literals were promoted to core and
 * translated into every locale, so the baseline is empty with a
 * zero ceiling. Round 46 also closes the attribute-branch gap
 * for .astro templates: render-position string leaves of
 * tracked-attribute expression values (title={cond ? "Save" :
 * "Cancel"}), including markup nested in a template
 * {expression}, must be core keys — the same tier
 * check-jsx-text.mjs runs for .tsx, sharing its
 * attributeBranchLeaves helper so the two cannot drift. There
 * is no baseline for this tier: no .astro attribute-branch
 * literal existed at introduction (the only tracked attributes
 * in .astro files are static Layout title= props), so new copy
 * must be translated, never baselined. The only exclusion is
 * data-i18n-skip (self or ancestor), mirroring runtime
 * processAttributes.
 *
 * Excluded as not translatable UI copy (mirroring the runtime and
 * the JSX tier): text under a data-i18n-skip ancestor, under
 * aria-hidden="true"/{true} (decorative, incl. Material Symbols
 * ligatures), or under an element whose class/className contains
 * material-symbols; text whose direct parent is a runtime skipTag
 * (script, style, code, pre, colgroup, table, thead, tbody,
 * tfoot, tr, select, datalist, optgroup); and whatever
 * isCopyCandidate rejects (no ASCII letter, URLs, hostnames,
 * emails, paths, versions, identifier-shaped tokens, pure shell
 * commands, exact unit/format/brand tokens).
 *
 * Normalization: entities are decoded, every whitespace run
 * collapses to one space, and the chunk is trimmed. That is the
 * core-key form and matches the built output (astro.config.mjs
 * sets compressHTML: true); it differs from the JSX tier only in
 * also collapsing intra-line runs, which HTML rendering collapses
 * anyway.
 *
 * The scanner is a small hand-written template lexer (Node
 * built-ins only, like the other guards). Known lexer limits:
 * template {expressions} are brace-matched with string/template/
 * comment awareness keyed on the preceding token, so an apostrophe
 * in conditional markup text ("Don't") is not mistaken for a
 * string opener, but a regex literal containing unbalanced braces
 * or quotes inside a template expression can still confuse the
 * match; a frontmatter block with no closing --- is treated as
 * all-code (Astro itself rejects such a file at build time).
 *
 * Run: `node scripts/check-astro-text.mjs` (from web/, or anywhere
 * — paths resolve relative to this file), or via the web unit
 * tests (web/tests/i18nAstroText.test.ts, which also proves
 * planted strings and stale baseline entries fail).
 */

import { readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  attributeBranchLeaves,
  decodeEntities,
  isCopyCandidate,
  jsxExpressionStringLeaves,
  scanJsxAttrBranchSource,
  scanJsxTextSource,
} from "./check-jsx-text.mjs";

const WEB_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Ratchet ceiling for the baseline: 4 at round 45, lowered to 0
 * in round 46 when all 4 literals were promoted to core and
 * translated into every locale. Never raise it to make new
 * hardcoded text pass — translate the string instead.
 */
export const ASTRO_TEXT_BASELINE_MAX = 0;

/**
 * Ratchet ceiling for the round-47 residual baseline: 11 at
 * introduction (9 callback.astro script strings, Layout.astro's
 * meta description and default title; see header), lowered to 0
 * in round 48 when all 11 were promoted to core and translated
 * into every locale ('Full URL:' first restructured into its
 * own element so the runtime can exact-match it). Never raise
 * it to make new hardcoded copy pass — translate instead.
 */
export const ASTRO_RESIDUAL_BASELINE_MAX = 0;

/** Direct-parent tags the runtime never translates (runtime.ts). */
const SKIP_TAGS = new Set([
  "script", "style", "code", "pre",
  "colgroup", "table", "thead", "tbody", "tfoot", "tr",
  "select", "datalist", "optgroup",
]);

/** HTML void elements: never pushed on the element stack. */
const VOID_TAGS = new Set([
  "area", "base", "br", "col", "embed", "hr", "img", "input",
  "link", "meta", "param", "source", "track", "wbr",
]);

/** Raw-text elements whose contents are code, not copy. */
const RAW_TEXT_TAGS = new Set(["script", "style"]);

/**
 * Entity decoding + whitespace collapsing + trim: the core-key
 * form of a raw template text chunk.
 */
export function normalizeAstroText(raw) {
  return decodeEntities(raw).replace(/\s+/g, " ").trim();
}

function walkSrc(dir, out = []) {
  for (const entry of readdirSync(dir)) {
    const p = path.join(dir, entry);
    if (statSync(p).isDirectory()) walkSrc(p, out);
    else if (entry.endsWith(".astro")) out.push(p);
  }
  return out;
}

/**
 * Index where the template starts: past the closing --- line of
 * the frontmatter block, 0 when there is no frontmatter, or
 * src.length when the frontmatter never closes (all code).
 */
function templateStart(src) {
  const open = /^\uFEFF?---[^\S\n]*\r?\n/.exec(src);
  if (!open) return 0;
  const close = /\r?\n---[^\S\n]*(\r?\n|$)/.exec(src.slice(open[0].length));
  if (!close) return src.length;
  return open[0].length + close.index + close[0].length;
}

/**
 * [start, end) of the frontmatter code, or null when there is no
 * frontmatter. An unclosed frontmatter block is all code (see
 * templateStart), so its range runs to end of file.
 */
function frontmatterRange(src) {
  const open = /^\uFEFF?---[^\S\n]*\r?\n/.exec(src);
  if (!open) return null;
  const start = open[0].length;
  const close = /\r?\n---[^\S\n]*(\r?\n|$)/.exec(src.slice(start));
  if (!close) return [start, src.length];
  return [start, start + close.index];
}

// --- Round-47 residual tier helpers ---

/**
 * Blank out // and /* *\/ comments (length- and newline-preserving,
 * so offsets and line numbers survive) without touching comment
 * markers inside string/template literals. Regex literals are not
 * tracked: a // inside one would blank to end of line — the same
 * documented lexer limit class as findExpressionEnd.
 */
function blankComments(code) {
  const out = code.split("");
  const n = code.length;
  let i = 0;
  while (i < n) {
    const c = code[i];
    if (c === '"' || c === "'" || c === "`") {
      i++;
      while (i < n && code[i] !== c) {
        if (code[i] === "\\") i++;
        else if (c === "`" && code[i] === "$" && code[i + 1] === "{") {
          // Interpolation is code; its braces may hold comments,
          // but copy strings there are dynamic — skip wholesale.
          i = findExpressionEnd(code, i + 1);
          continue;
        }
        i++;
      }
      i++;
      continue;
    }
    if (c === "/" && (code[i + 1] === "/" || code[i + 1] === "*")) {
      const block = code[i + 1] === "*";
      out[i] = out[i + 1] = " ";
      i += 2;
      while (i < n && (block ? !(code[i] === "*" && code[i + 1] === "/") : code[i] !== "\n")) {
        if (code[i] !== "\n") out[i] = " ";
        i++;
      }
      if (block && i < n) { out[i] = out[i + 1] = " "; i += 2; }
      continue;
    }
    i++;
  }
  return out.join("");
}

/**
 * Parse the JS string/template literal at code[pos] (a quote or
 * backtick). Returns { text, end, interpolated } with escapes
 * decoded, or null when pos is not a quote. Template text keeps
 * only the static chunks; `interpolated` flags ${...} presence.
 */
function parseJsString(code, pos) {
  const quote = code[pos];
  if (quote !== '"' && quote !== "'" && quote !== "`") return null;
  const n = code.length;
  let i = pos + 1;
  let text = "";
  let interpolated = false;
  while (i < n && code[i] !== quote) {
    const c = code[i];
    if (c === "\\") {
      const e = code[i + 1];
      if (e === undefined) { i++; break; }
      const simple = { n: "\n", r: "\r", t: "\t", b: "\b", f: "\f", v: "\v", 0: "\0" };
      if (simple[e] !== undefined) { text += simple[e]; i += 2; continue; }
      if (e === "\n") { i += 2; continue; } // line continuation
      if (e === "x" && /^[0-9a-fA-F]{2}$/.test(code.slice(i + 2, i + 4))) {
        text += String.fromCharCode(parseInt(code.slice(i + 2, i + 4), 16));
        i += 4;
        continue;
      }
      if (e === "u" && code[i + 2] === "{") {
        const close = code.indexOf("}", i + 3);
        if (close !== -1) {
          const cp = parseInt(code.slice(i + 3, close), 16);
          if (Number.isFinite(cp) && cp <= 0x10ffff) text += String.fromCodePoint(cp);
          i = close + 1;
          continue;
        }
      }
      if (e === "u" && /^[0-9a-fA-F]{4}$/.test(code.slice(i + 2, i + 6))) {
        text += String.fromCharCode(parseInt(code.slice(i + 2, i + 6), 16));
        i += 6;
        continue;
      }
      text += e; // \' \" \\ \` \$ and any other escape: the char itself
      i += 2;
      continue;
    }
    if (quote === "`" && c === "$" && code[i + 1] === "{") {
      interpolated = true;
      i = findExpressionEnd(code, i + 1);
      continue;
    }
    if (quote !== "`" && c === "\n") break; // unterminated; stop at line end
    text += c;
    i++;
  }
  return { text, end: Math.min(n, i + 1), interpolated };
}

/**
 * The static string value of an attribute expression body
 * ({'...'}, {"..."}, {`...`} without interpolation), else null.
 */
function staticExprString(rawExpr) {
  if (rawExpr === null) return null;
  const trimmed = rawExpr.trim();
  const parsed = parseJsString(trimmed, 0);
  if (!parsed || parsed.interpolated || parsed.end !== trimmed.length) return null;
  return parsed.text;
}

/**
 * Copy-named identifier: the whole name or its last camelCase /
 * snake_case segment is a copy word (title, pageTitle,
 * metaDescription, SITE_TITLE, headings, ariaLabel, ...).
 */
const COPY_NAME_WORDS = new Set([
  "title", "titles", "description", "descriptions", "heading",
  "headings", "subtitle", "subtitles", "label", "labels",
  "caption", "captions", "placeholder", "placeholders",
  "message", "messages", "alt",
]);
function isCopyName(ident) {
  const segments = ident
    .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
    .toLowerCase()
    .split("_")
    .filter(Boolean);
  return segments.length > 0 && COPY_NAME_WORDS.has(segments[segments.length - 1]);
}

/**
 * Object-prop keys whose string values are copy, minus label:/
 * title: (check-i18n.mjs round-43 tier already requires those
 * core in .astro files; see header).
 */
const COPY_PROP_KEYS = new Set([
  "description", "subtitle", "heading", "caption", "placeholder",
  "alt", "aria-label", "message",
]);

/**
 * Pure string-array literal at code[pos] === "[": returns
 * [{ text, offset }] for each element when the array holds only
 * string literals, commas and whitespace, else null.
 */
function parseStringArray(code, pos) {
  const items = [];
  let i = pos + 1;
  const n = code.length;
  while (i < n) {
    while (i < n && /[\s,]/.test(code[i])) i++;
    if (code[i] === "]") return items;
    const parsed = parseJsString(code, i);
    if (!parsed || parsed.interpolated) return null;
    items.push({ text: parsed.text, offset: i });
    i = parsed.end;
  }
  return null;
}

/**
 * Frontmatter residual copy (round 47, category c): string
 * literals bound to copy-named identifiers (assignment or
 * default, incl. pure string arrays) and object-prop values
 * under COPY_PROP_KEYS. `code` is the frontmatter body; returned
 * offsets are relative to it. Eligibility filtering happens in
 * the caller.
 */
function scanFrontmatterResidual(code) {
  const clean = blankComments(code);
  const found = [];
  const recordValue = (pos) => {
    // pos is just past '=' or ':' plus whitespace.
    if (clean[pos] === "[") {
      for (const item of parseStringArray(clean, pos) ?? []) found.push(item);
      return;
    }
    // Plain, ternary and logical string leaves of the value
    // expression (call arguments and concatenations stay opaque,
    // as in the JSX tiers).
    const expr = clean.slice(pos, expressionExtent(clean, pos));
    for (const leaf of jsxExpressionStringLeaves(expr)) {
      found.push({ text: leaf.text, offset: pos + leaf.offset });
    }
  };
  // ident = '...' / ident = [...] — declarations, destructuring
  // and parameter defaults. (?<![\w$.]) keeps member assignments
  // and longer identifiers out; (?![=>]) keeps ==/=> out. The
  // copy-name test is the false-positive filter: imports, route
  // params and path constants never match it.
  for (const m of clean.matchAll(/(?<![\w$.])([A-Za-z_$][\w$]*)\s*=(?![=>])\s*/g)) {
    if (isCopyName(m[1])) recordValue(m.index + m[0].length);
  }
  // key: '...' / key: [...] — object props. Quoted keys included;
  // the lookbehind keeps aria-label: from also matching label:
  // style suffixes and member access out.
  for (const m of clean.matchAll(/(?<![\w$-])([A-Za-z][\w-]*|"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')\s*:\s*/g)) {
    let key = m[1];
    if (key.startsWith('"') || key.startsWith("'")) key = parseJsString(key, 0)?.text ?? key;
    if (COPY_PROP_KEYS.has(key)) recordValue(m.index + m[0].length);
  }
  return found;
}

/**
 * End of the expression starting at code[start]: the first
 * top-level ';', ',' or unmatched closer. String/template/comment
 * aware (comments are pre-blanked by the caller).
 */
function expressionExtent(code, start) {
  const n = code.length;
  let i = start;
  let depth = 0;
  while (i < n) {
    const c = code[i];
    if (c === '"' || c === "'" || c === "`") {
      i = parseJsString(code, i).end;
      continue;
    }
    if (c === "(" || c === "[" || c === "{") depth++;
    else if (c === ")" || c === "]" || c === "}") {
      if (depth === 0) break;
      depth--;
    } else if (depth === 0 && (c === ";" || c === ",")) break;
    i++;
  }
  return i;
}

/** Split an expression on top-level '+' (concatenation operands). */
function splitConcat(code) {
  const parts = [];
  const n = code.length;
  let depth = 0;
  let start = 0;
  let i = 0;
  while (i < n) {
    const c = code[i];
    if (c === '"' || c === "'" || c === "`") {
      i = parseJsString(code, i).end;
      continue;
    }
    if (c === "(" || c === "[" || c === "{") depth++;
    else if (c === ")" || c === "]" || c === "}") depth--;
    else if (c === "+" && depth === 0 && code[i + 1] !== "+" && code[i + 1] !== "=" && code[i - 1] !== "+") {
      parts.push({ text: code.slice(start, i), offset: start });
      start = i + 1;
    }
    i++;
  }
  parts.push({ text: code.slice(start), offset: start });
  return parts;
}

/**
 * Inline-script residual copy (round 47, category a): string
 * leaves reaching a DOM text sink. `code` is the script body;
 * returned offsets are relative to it, `html` marks innerHTML-
 * style values the caller tag-splits. See header for the sink
 * list and the concatenation rules.
 */
function scanScriptResidual(code) {
  const clean = blankComments(code);
  const found = [];
  const sinks = [
    // el.textContent = ... / el.innerHTML += ... / document.title = ...
    { re: /\.(textContent|innerText|innerHTML)\s*\+?=(?!=)\s*/g, html: (m) => m[1] === "innerHTML" },
    { re: /\bdocument\.title\s*\+?=(?!=)\s*/g, html: () => false },
    // el.insertAdjacentHTML('beforeend', ...)
    { re: /\.insertAdjacentHTML\s*\(\s*(?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')\s*,\s*/g, html: () => true },
    // alert(...) / confirm(...) / prompt(...)
    { re: /(?<![\w$.])(?:alert|confirm|prompt)\s*\(\s*/g, html: () => false },
    // el.setAttribute('aria-label', ...) for tracked attributes
    { re: /\.setAttribute\s*\(\s*(?:"(?:placeholder|title|aria-label|aria-description|alt|label)"|'(?:placeholder|title|aria-label|aria-description|alt|label)')\s*,\s*/g, html: () => false },
  ];
  for (const { re, html } of sinks) {
    for (const m of clean.matchAll(re)) {
      const exprStart = m.index + m[0].length;
      const expr = clean.slice(exprStart, expressionExtent(clean, exprStart));
      const isHtml = html(m);
      const operands = splitConcat(expr);
      if (operands.length > 1) {
        const literals = operands.map((op) => {
          const trimmed = op.text.trim();
          const parsed = parseJsString(trimmed, 0);
          return parsed && !parsed.interpolated && parsed.end === trimmed.length
            ? { text: parsed.text, offset: exprStart + op.offset }
            : null;
        });
        if (literals.every(Boolean)) {
          // Pure literal concatenation: the joined string is the
          // value the DOM receives.
          found.push({
            text: literals.map((l) => l.text).join(""),
            offset: literals[0].offset,
            html: isHtml,
          });
        } else {
          // Mixed with dynamic values: pin each literal fragment.
          for (const lit of literals) {
            if (lit) found.push({ ...lit, html: isHtml });
          }
        }
        continue;
      }
      for (const leaf of jsxExpressionStringLeaves(expr)) {
        found.push({ text: leaf.text, offset: exprStart + leaf.offset, html: isHtml });
      }
    }
  }
  return found;
}

/** <meta> name/property/itemprop values whose content= is copy. */
const COPY_META_KEYS = new Set([
  "description", "og:title", "og:description", "og:site_name",
  "twitter:title", "twitter:description",
]);

/**
 * Static attributes (beyond check-i18n.mjs's tracked set) whose
 * literal value is copy on any element. set:html is tag-split.
 */
const COPY_ATTRIBUTES = new Map([
  ["description", false],
  ["set:text", false],
  ["set:html", true],
  ["aria-valuetext", false],
  ["aria-roledescription", false],
]);

const KEYWORDS_BEFORE_EXPR = new Set([
  "return", "case", "typeof", "void", "delete", "in", "of",
  "instanceof", "new", "yield", "await", "else", "do", "throw",
]);

/**
 * Given src[start] === "{", return the index just past the
 * matching "}" (or src.length when unbalanced). Strings, template
 * literals, comments and regex literals are skipped so braces
 * inside them do not affect the match; a quote only opens a
 * string where a value can start (after an operator, opener, or
 * keyword), so apostrophes in markup text nested in the
 * expression ("Don't") stay text.
 */
function findExpressionEnd(src, start) {
  const n = src.length;
  let i = start;
  let depth = 0;
  let prevSig = ""; // last significant character seen
  let prevWord = ""; // last identifier/keyword seen
  const valueCanStart = () =>
    prevSig === "" || KEYWORDS_BEFORE_EXPR.has(prevWord)
    || "=(:,!?&|?+-*%<>[]{};".includes(prevSig);

  while (i < n) {
    const c = src[i];
    if (/\s/.test(c)) { i++; continue; }
    if (c === "/" && src[i + 1] === "/" && valueCanStart()) {
      while (i < n && src[i] !== "\n") i++;
      continue;
    }
    if (c === "/" && src[i + 1] === "*" && valueCanStart()) {
      i += 2;
      while (i < n && !(src[i] === "*" && src[i + 1] === "/")) i++;
      i = Math.min(n, i + 2);
      continue;
    }
    if ((c === '"' || c === "'") && valueCanStart()) {
      i++;
      while (i < n && src[i] !== c) {
        if (src[i] === "\\") i++;
        i++;
      }
      i = Math.min(n, i + 1);
      prevSig = c;
      prevWord = "";
      continue;
    }
    if (c === "`") {
      i++;
      while (i < n && src[i] !== "`") {
        if (src[i] === "\\") { i += 2; continue; }
        if (src[i] === "$" && src[i + 1] === "{") {
          i = findExpressionEnd(src, i + 1);
          continue;
        }
        i++;
      }
      i = Math.min(n, i + 1);
      prevSig = "`";
      prevWord = "";
      continue;
    }
    if (c === "/" && valueCanStart() && prevSig !== "<" && src[i + 1] !== "=") {
      // Regex literal (not division, not a closing tag's slash).
      i++;
      let inClass = false;
      while (i < n && src[i] !== "\n") {
        if (src[i] === "\\") { i += 2; continue; }
        if (src[i] === "[") inClass = true;
        else if (src[i] === "]") inClass = false;
        else if (src[i] === "/" && !inClass) { i++; break; }
        i++;
      }
      while (i < n && /[a-z]/i.test(src[i])) i++; // flags
      prevSig = "/";
      prevWord = "";
      continue;
    }
    if (c === "{") { depth++; i++; prevSig = c; prevWord = ""; continue; }
    if (c === "}") {
      depth--;
      i++;
      if (depth === 0) return i;
      prevSig = c;
      prevWord = "";
      continue;
    }
    if (/[\w$]/.test(c)) {
      const wordStart = i;
      while (i < n && /[\w$]/.test(src[i])) i++;
      prevWord = src.slice(wordStart, i);
      prevSig = src[i - 1];
      continue;
    }
    prevSig = c;
    prevWord = "";
    i++;
  }
  return n;
}

/**
 * Scan one .astro source string. Returns [{ text, line }] for
 * every eligible template text literal (normalized, copy
 * candidates only, exclusions applied). Exported for tests.
 */
export function scanAstroTextSource(src) {
  return scanAstroSource(src).text;
}

/**
 * Scan one .astro source string. Returns [{ text, line }] for
 * every eligible attribute-branch string literal (round 46;
 * see header). Exported for tests.
 */
export function scanAstroAttrBranchSource(src) {
  return scanAstroSource(src).attrBranch;
}

/**
 * Scan one .astro source string. Returns [{ text, line, category }]
 * for every eligible residual literal (round 47; category is
 * "script", "meta" or "frontmatter" — see header). Exported for
 * tests.
 */
export function scanAstroResidualSource(src) {
  return scanAstroSource(src).residual;
}

function scanAstroSource(src) {
  const found = [];
  const foundAttrBranch = [];
  const foundResidual = [];
  const n = src.length;
  let i = templateStart(src);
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
    const text = normalizeAstroText(raw);
    if (!text || !isCopyCandidate(text)) return;
    const parent = elements[elements.length - 1];
    if (parent?.excluded) return;
    if (parent && SKIP_TAGS.has(parent.tag)) return;
    found.push({ text, line: lineAt(start) });
  }

  /**
   * Record one residual literal (round 47). HTML values
   * (innerHTML/set:html) are split into the text-node fragments
   * the runtime would look up; every fragment is normalized and
   * eligibility-filtered like template text.
   */
  function recordResidual(raw, start, category, html = false) {
    const fragments = html ? raw.split(/<[^>]*>/) : [raw];
    for (const fragment of fragments) {
      const text = normalizeAstroText(fragment);
      if (!text || !isCopyCandidate(text)) continue;
      foundResidual.push({ text, line: lineAt(start), category });
    }
  }

  // Frontmatter copy (category c) — scanned before the template
  // walk; data-i18n-skip cannot apply to server-side code.
  const fm = frontmatterRange(src);
  if (fm) {
    const code = src.slice(fm[0], fm[1]);
    for (const { text, offset } of scanFrontmatterResidual(code)) {
      recordResidual(text, fm[0] + offset, "frontmatter");
    }
  }

  /** Does a markup construct (tag/comment/declaration) start at pos? */
  function isConstructAt(pos) {
    if (src[pos] !== "<") return false;
    const next = src[pos + 1] ?? "";
    if (/[A-Za-z]/.test(next) || next === "!" || next === "?") return true;
    return next === "/" && /[A-Za-z]/.test(src[pos + 2] ?? "");
  }

  /**
   * Parse attributes from i (just after the tag name) through >
   * or />. Static attribute values are consumed but never
   * recorded (see header); tracked-attribute branch leaves and
   * the exclusion signals are collected.
   */
  function parseAttributes() {
    const names = new Set();
    const attrBranch = [];
    const attrs = []; // { name, value, rawExpr, pos } for residual tier
    let ariaHidden = false;
    let iconClass = false;
    while (i < n) {
      while (i < n && /\s/.test(src[i])) i++;
      if (src[i] === "/" && src[i + 1] === ">") {
        i += 2;
        return { names, ariaHidden, iconClass, attrBranch, attrs, selfClosing: true };
      }
      if (src[i] === ">") {
        i++;
        return { names, ariaHidden, iconClass, attrBranch, attrs, selfClosing: false };
      }
      if (src[i] === "{") { // spread {...props}
        i = findExpressionEnd(src, i);
        continue;
      }
      const m = /^[^\s=/>{]+/.exec(src.slice(i));
      if (!m) { i++; continue; } // defensive: always progress
      const name = m[0];
      const attrPos = i;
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
        const valueStart = ++i;
        while (i < n && src[i] !== q) i++;
        value = src.slice(valueStart, i);
        if (i < n) i++;
      } else if (src[i] === "{") {
        const exprStart = i + 1;
        const end = findExpressionEnd(src, i);
        rawExpr = src.slice(i + 1, Math.max(i + 1, end - 1));
        i = end;
        const lit = /^\s*(["'])([\s\S]*)\1\s*$/.exec(rawExpr);
        if (lit) value = lit[2];
        // Attribute-branch copy (round 46); recorded by the caller
        // once the element's own data-i18n-skip is known.
        for (const leaf of attributeBranchLeaves(name, rawExpr)) {
          attrBranch.push({ text: leaf.text, line: lineAt(exprStart + leaf.offset) });
        }
      } else {
        const unquoted = /^[^\s>]+/.exec(src.slice(i));
        value = unquoted ? unquoted[0].replace(/\/$/, "") : "";
        i += unquoted ? unquoted[0].length : 0;
      }
      attrs.push({ name, value, rawExpr, pos: attrPos });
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
    return { names, ariaHidden, iconClass, attrBranch, attrs, selfClosing: true };
  }

  while (i < n) {
    if (src.startsWith("<!--", i)) {
      const end = src.indexOf("-->", i + 4);
      i = end === -1 ? n : end + 3;
      continue;
    }
    if (src.startsWith("<![CDATA[", i)) {
      const end = src.indexOf("]]>", i + 9);
      i = end === -1 ? n : end + 3;
      continue;
    }
    if (src[i] === "<" && (src[i + 1] === "!" || src[i + 1] === "?")) {
      // <!DOCTYPE ...> and other declarations / processing instructions.
      while (i < n && src[i] !== ">") i++;
      if (i < n) i++;
      continue;
    }
    if (src[i] === "<" && src[i + 1] === "/" && /[A-Za-z]/.test(src[i + 2] ?? "")) {
      const m = /^<\/([A-Za-z][\w:.-]*)/.exec(src.slice(i));
      const tag = m[1].toLowerCase();
      while (i < n && src[i] !== ">") i++;
      if (i < n) i++;
      // Pop up to and including the matching open tag; tolerate
      // mismatched/optional-close markup and stray close tags.
      for (let k = elements.length - 1; k >= 0; k--) {
        if (elements[k].tag === tag) {
          elements.length = k;
          break;
        }
      }
      continue;
    }
    if (src[i] === "<" && /[A-Za-z]/.test(src[i + 1] ?? "")) {
      const m = /^<([A-Za-z][\w:.-]*)/.exec(src.slice(i));
      const rawTag = m[1];
      const tag = rawTag.toLowerCase();
      i += m[0].length;
      const attrs = parseAttributes();
      const parentEl = elements[elements.length - 1];
      const i18nSkip = Boolean(parentEl?.i18nSkip || attrs.names.has("data-i18n-skip"));
      if (!i18nSkip) foundAttrBranch.push(...attrs.attrBranch);
      if (!i18nSkip) {
        // Residual meta/head copy attributes (round 47, category b).
        const attrValue = (a) => a.value ?? staticExprString(a.rawExpr);
        // Static value, or ternary/logical string leaves of the
        // expression value (content={cond ? 'A' : 'B'}).
        const attrCopyStrings = (a) => {
          const value = attrValue(a);
          if (value !== null) return [value];
          if (a.rawExpr === null) return [];
          return jsxExpressionStringLeaves(a.rawExpr).map((leaf) => leaf.text);
        };
        if (tag === "meta") {
          const keyAttr = attrs.attrs.find(
            (a) => a.name === "name" || a.name === "property" || a.name === "itemprop",
          );
          const contentAttr = attrs.attrs.find((a) => a.name === "content");
          const key = keyAttr ? attrValue(keyAttr) : null;
          if (key && COPY_META_KEYS.has(key.toLowerCase()) && contentAttr) {
            for (const content of attrCopyStrings(contentAttr)) {
              recordResidual(content, contentAttr.pos, "meta");
            }
          }
        }
        for (const a of attrs.attrs) {
          if (!COPY_ATTRIBUTES.has(a.name)) continue;
          for (const value of attrCopyStrings(a)) {
            recordResidual(value, a.pos, "meta", COPY_ATTRIBUTES.get(a.name));
          }
        }
      }
      if (attrs.selfClosing || VOID_TAGS.has(tag)) continue;
      if (RAW_TEXT_TAGS.has(tag)) {
        // Skip raw contents through the matching close tag.
        const contentStart = i;
        const closeAt = src.toLowerCase().indexOf(`</${tag}`, i);
        if (closeAt === -1) { i = n; continue; }
        if (tag === "script" && !i18nSkip && !attrs.names.has("src")) {
          // Inline-script copy (round 47, category a). Non-JS
          // type= blocks (JSON-LD, import maps) are data, not code.
          const typeAttr = attrs.attrs.find((a) => a.name === "type");
          const type = typeAttr ? (typeAttr.value ?? staticExprString(typeAttr.rawExpr)) : null;
          if (type === null || /^(module|text\/javascript|application\/javascript)$/i.test(type.trim())) {
            const code = src.slice(contentStart, closeAt);
            for (const { text, offset, html } of scanScriptResidual(code)) {
              recordResidual(text, contentStart + offset, "script", html);
            }
          }
        }
        i = closeAt;
        while (i < n && src[i] !== ">") i++;
        if (i < n) i++;
        continue;
      }
      const parent = elements[elements.length - 1];
      const excluded = Boolean(
        parent?.excluded
        || attrs.names.has("data-i18n-skip")
        || attrs.ariaHidden
        || attrs.iconClass,
      );
      elements.push({ tag, excluded, i18nSkip });
      continue;
    }
    if (src[i] === "{") {
      const end = findExpressionEnd(src, i);
      const inner = src.slice(i + 1, Math.max(i + 1, end - 1));
      // Markup nested in the expression is template copy too;
      // delegate to the JSX scanner (expression string literals
      // stay unscanned, as in the JSX tier). An excluded ancestor
      // (data-i18n-skip / aria-hidden / icon) suppresses it all.
      const parent = elements[elements.length - 1];
      const baseLine = lineAt(i);
      if (!parent?.excluded) {
        for (const { text, line } of scanJsxTextSource(inner)) {
          found.push({ text, line: baseLine + line - 1 });
        }
      }
      // Attribute branches in the nested markup are copy too;
      // only data-i18n-skip excludes them (runtime semantics).
      if (!parent?.i18nSkip) {
        for (const { text, line } of scanJsxAttrBranchSource(inner)) {
          foundAttrBranch.push({ text, line: baseLine + line - 1 });
        }
      }
      i = end;
      continue;
    }
    // Text chunk: up to the next expression or markup construct.
    // A "<" that opens no construct (e.g. "a < b") stays text.
    const start = i;
    while (i < n && src[i] !== "{" && !isConstructAt(i)) i++;
    if (i === start) i++; // defensive: always progress
    record(src.slice(start, i), start);
  }
  // Residual findings are collected per category/sink; present
  // them in source order (stable sort keeps same-line order).
  foundResidual.sort((a, b) => a.line - b.line);
  return { text: found, attrBranch: foundAttrBranch, residual: foundResidual };
}

/**
 * Eligible Astro template text literals under srcDir:
 * Map literal -> first "relative/path.astro:line".
 */
export function astroTextLiterals(srcDir) {
  const found = new Map();
  for (const file of walkSrc(srcDir).sort()) {
    const src = readFileSync(file, "utf8");
    for (const { text, line } of scanAstroTextSource(src)) {
      if (!found.has(text)) found.set(text, `${path.relative(srcDir, file)}:${line}`);
    }
  }
  return found;
}

/** Eligible Astro attribute-branch literals under srcDir (round 46). */
export function astroAttrBranchLiterals(srcDir) {
  const found = new Map();
  for (const file of walkSrc(srcDir).sort()) {
    const src = readFileSync(file, "utf8");
    for (const { text, line } of scanAstroAttrBranchSource(src)) {
      if (!found.has(text)) found.set(text, `${path.relative(srcDir, file)}:${line}`);
    }
  }
  return found;
}

/**
 * Eligible Astro residual literals under srcDir (round 47):
 * Map literal -> { where, category } of its first occurrence.
 */
export function astroResidualLiterals(srcDir) {
  const found = new Map();
  for (const file of walkSrc(srcDir).sort()) {
    const src = readFileSync(file, "utf8");
    for (const { text, line, category } of scanAstroResidualSource(src)) {
      if (!found.has(text)) {
        found.set(text, { where: `${path.relative(srcDir, file)}:${line}`, category });
      }
    }
  }
  return found;
}

/**
 * Load and validate one shrink-only baseline file, pushing any
 * shape/duplicate/sort/ceiling errors. Returns the entries (or []
 * when unreadable or malformed).
 */
function loadBaseline(errors, baselinePath, label, max, noun) {
  let baseline = [];
  try {
    baseline = JSON.parse(readFileSync(baselinePath, "utf8"));
  } catch (e) {
    errors.push(`${label}: ${e.message}`);
  }
  if (!Array.isArray(baseline) || baseline.some((k) => typeof k !== "string" || !k || k !== k.trim())) {
    errors.push(`${label}: must be an array of non-empty trimmed strings`);
    baseline = [];
  }
  if (new Set(baseline).size !== baseline.length)
    errors.push(`${label}: duplicate baseline entries`);
  const sorted = [...baseline].sort();
  if (baseline.some((k, idx) => k !== sorted[idx]))
    errors.push(`${label}: entries must be sorted (reviewable diffs, shrink-only)`);
  if (baseline.length > max)
    errors.push(
      `${label}: ${baseline.length} entries exceeds the ratchet ceiling ` +
        `${max} — the baseline only shrinks; translate new ${noun} ` +
        `(add it to i18n-core-keys.json and every locale) instead of baselining it`,
    );
  return baseline;
}

/**
 * Run the guard. Paths default to the real tree; tests override
 * srcDir / coreKeysPath / baselinePath to prove planted strings
 * fail. Returns { errors, stats, missing, stale } where missing
 * is a Map of literal -> first location for literals not in core,
 * and stale is the sorted list of baseline entries no longer
 * missing.
 */
export function checkAstroText({
  srcDir = path.join(WEB_ROOT, "src"),
  coreKeysPath = path.join(WEB_ROOT, "scripts", "i18n-core-keys.json"),
  baselinePath = path.join(WEB_ROOT, "scripts", "i18n-astro-text-baseline.json"),
  residualBaselinePath = path.join(WEB_ROOT, "scripts", "i18n-astro-residual-baseline.json"),
} = {}) {
  const errors = [];
  const coreKeys = JSON.parse(readFileSync(coreKeysPath, "utf8"));
  const coreSet = new Set(coreKeys);

  const baseline = loadBaseline(
    errors, baselinePath, "i18n-astro-text-baseline.json",
    ASTRO_TEXT_BASELINE_MAX, "Astro template text",
  );
  const baselineSet = new Set(baseline);
  const residualBaseline = loadBaseline(
    errors, residualBaselinePath, "i18n-astro-residual-baseline.json",
    ASTRO_RESIDUAL_BASELINE_MAX, "Astro residual copy",
  );
  const residualBaselineSet = new Set(residualBaseline);

  const files = walkSrc(srcDir).length;
  const literals = astroTextLiterals(srcDir);
  const missing = new Map();
  for (const [literal, where] of literals) {
    if (!coreSet.has(literal)) missing.set(literal, where);
  }

  for (const [literal, where] of [...missing.entries()].sort(([a], [b]) => a.localeCompare(b))) {
    if (!baselineSet.has(literal))
      errors.push(
        `Astro template text ${JSON.stringify(literal)} (${where}) is not a core key — add it to ` +
          `i18n-core-keys.json and translate it in every locale (do not add it to the ` +
          `Astro-text baseline; the baseline only shrinks)`,
      );
  }
  // Attribute-branch tier (round 46): core required, no baseline.
  const attrBranchLiterals = astroAttrBranchLiterals(srcDir);
  const attrBranchMissing = new Map();
  for (const [literal, where] of attrBranchLiterals) {
    if (!coreSet.has(literal)) attrBranchMissing.set(literal, where);
  }
  for (const [literal, where] of [...attrBranchMissing.entries()].sort(([a], [b]) => a.localeCompare(b))) {
    errors.push(
      `Astro attribute-branch string ${JSON.stringify(literal)} (${where}) is not a core key — add it to ` +
        `i18n-core-keys.json and translate it in every locale`,
    );
  }

  const stale = baseline.filter((literal) => !missing.has(literal)).sort();
  for (const literal of stale) {
    errors.push(
      `i18n-astro-text-baseline.json: stale entry ${JSON.stringify(literal)} is no longer a ` +
        `missing Astro template text literal (promoted to core, reworded, or removed) — delete it ` +
        `from the baseline in the same change (or run --prune-baseline)`,
    );
  }

  // Residual tier (round 47): script/meta/frontmatter copy, with
  // its own shrink-only baseline (see header).
  const residualLiterals = astroResidualLiterals(srcDir);
  const residualMissing = new Map();
  for (const [literal, info] of residualLiterals) {
    if (!coreSet.has(literal)) residualMissing.set(literal, info);
  }
  for (const [literal, { where, category }] of [...residualMissing.entries()].sort(([a], [b]) => a.localeCompare(b))) {
    if (!residualBaselineSet.has(literal))
      errors.push(
        `Astro residual ${category} string ${JSON.stringify(literal)} (${where}) is not a core key — add it to ` +
          `i18n-core-keys.json and translate it in every locale (do not add it to the ` +
          `Astro-residual baseline; the baseline only shrinks)`,
      );
  }
  const residualStale = residualBaseline.filter((literal) => !residualMissing.has(literal)).sort();
  for (const literal of residualStale) {
    errors.push(
      `i18n-astro-residual-baseline.json: stale entry ${JSON.stringify(literal)} is no longer a ` +
        `missing Astro residual literal (promoted to core, reworded, or removed) — delete it ` +
        `from the baseline in the same change (or run --prune-baseline)`,
    );
  }

  return {
    errors,
    missing,
    stale,
    residualMissing,
    residualStale,
    stats: {
      files,
      literals: literals.size,
      inCore: literals.size - missing.size,
      missing: missing.size,
      baseline: baseline.length,
      baselineMax: ASTRO_TEXT_BASELINE_MAX,
      attrBranchLiterals: attrBranchLiterals.size,
      attrBranchInCore: attrBranchLiterals.size - attrBranchMissing.size,
      attrBranchMissing: attrBranchMissing.size,
      residualLiterals: residualLiterals.size,
      residualInCore: residualLiterals.size - residualMissing.size,
      residualMissing: residualMissing.size,
      residualBaseline: residualBaseline.length,
      residualBaselineMax: ASTRO_RESIDUAL_BASELINE_MAX,
    },
  };
}

function main() {
  const prune = process.argv.includes("--prune-baseline");
  const { errors, missing, stale, residualMissing, residualStale, stats } = checkAstroText();
  console.log(
    `astro-text: ${stats.literals} eligible Astro template text literals in ${stats.files} .astro files, ` +
      `${stats.inCore} in core, ${stats.missing} missing (baseline ${stats.baseline}/${stats.baselineMax})`,
  );
  console.log(
    `astro-attr-branch: ${stats.attrBranchLiterals} eligible Astro attribute-branch string literals, ` +
      `${stats.attrBranchInCore} in core, ${stats.attrBranchMissing} missing (no baseline)`,
  );
  console.log(
    `astro-residual: ${stats.residualLiterals} eligible Astro script/meta/frontmatter literals, ` +
      `${stats.residualInCore} in core, ${stats.residualMissing} missing ` +
      `(baseline ${stats.residualBaseline}/${stats.residualBaselineMax})`,
  );
  if (prune) {
    const newMissing = errors.filter(
      (e) => e.startsWith("Astro template text ")
        || e.startsWith("Astro attribute-branch string ")
        || e.startsWith("Astro residual "),
    );
    if (newMissing.length) {
      console.error(`\ncheck-astro-text --prune-baseline refused: ${newMissing.length} new missing literal(s) must be translated first:`);
      for (const e of newMissing) console.error(`  - ${e}`);
      process.exit(1);
    }
    const pruneFile = (name, live, staleEntries) => {
      const baselinePath = path.join(WEB_ROOT, "scripts", name);
      const kept = JSON.parse(readFileSync(baselinePath, "utf8"))
        .filter((literal) => live.has(literal))
        .sort();
      writeFileSync(baselinePath, `${JSON.stringify(kept, null, 1)}\n`);
      console.log(
        `pruned ${staleEntries.length} stale ${name} entr${staleEntries.length === 1 ? "y" : "ies"}; baseline now ${kept.length}.`,
      );
    };
    pruneFile("i18n-astro-text-baseline.json", missing, stale);
    pruneFile("i18n-astro-residual-baseline.json", residualMissing, residualStale);
    return;
  }
  if (errors.length) {
    console.error(`\ncheck-astro-text FAILED (${errors.length} error(s)):`);
    for (const e of errors) console.error(`  - ${e}`);
    process.exit(1);
  }
  console.log("\ncheck-astro-text OK: no new hardcoded Astro template text, attribute-branch or residual strings; baseline ratchets unchanged.");
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
