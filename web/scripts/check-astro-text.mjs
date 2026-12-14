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
 * Not scanned:
 *   - frontmatter code (the --- block), including string defaults
 *     there such as Layout.astro's default page title — add those
 *     strings to core by hand;
 *   - <script>/<style> raw contents, including copy a script
 *     assigns later (callback.astro's textContent strings are a
 *     known residual of this tier, as are expression string
 *     literals, ternary/logical string branches and template
 *     literals in {expressions} — same boundary as the JSX tier);
 *   - HTML comments and JSX-style expression comments;
 *   - static attribute values. The user-visible ones
 *     (placeholder/title/aria-label/aria-description/alt/label)
 *     are already required to be core keys by check-i18n.mjs,
 *     whose attribute tier walks .astro files too — rescanning
 *     them here would double-pin the same strings in two
 *     baselines. Non-copy attributes (class, href, id, directives)
 *     and meta content= (Layout.astro's description) stay outside
 *     both tiers; the meta description is a known residual.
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

function scanAstroSource(src) {
  const found = [];
  const foundAttrBranch = [];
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
    let ariaHidden = false;
    let iconClass = false;
    while (i < n) {
      while (i < n && /\s/.test(src[i])) i++;
      if (src[i] === "/" && src[i + 1] === ">") {
        i += 2;
        return { names, ariaHidden, iconClass, attrBranch, selfClosing: true };
      }
      if (src[i] === ">") {
        i++;
        return { names, ariaHidden, iconClass, attrBranch, selfClosing: false };
      }
      if (src[i] === "{") { // spread {...props}
        i = findExpressionEnd(src, i);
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
      if (attrs.selfClosing || VOID_TAGS.has(tag)) continue;
      if (RAW_TEXT_TAGS.has(tag)) {
        // Skip raw contents through the matching close tag.
        const closeAt = src.toLowerCase().indexOf(`</${tag}`, i);
        if (closeAt === -1) { i = n; continue; }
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
  return { text: found, attrBranch: foundAttrBranch };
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
} = {}) {
  const errors = [];
  const coreKeys = JSON.parse(readFileSync(coreKeysPath, "utf8"));
  const coreSet = new Set(coreKeys);

  let baseline = [];
  try {
    baseline = JSON.parse(readFileSync(baselinePath, "utf8"));
  } catch (e) {
    errors.push(`i18n-astro-text-baseline.json: ${e.message}`);
  }
  if (!Array.isArray(baseline) || baseline.some((k) => typeof k !== "string" || !k || k !== k.trim())) {
    errors.push("i18n-astro-text-baseline.json: must be an array of non-empty trimmed strings");
    baseline = [];
  }
  if (new Set(baseline).size !== baseline.length)
    errors.push("i18n-astro-text-baseline.json: duplicate baseline entries");
  const sorted = [...baseline].sort();
  if (baseline.some((k, idx) => k !== sorted[idx]))
    errors.push("i18n-astro-text-baseline.json: entries must be sorted (reviewable diffs, shrink-only)");
  if (baseline.length > ASTRO_TEXT_BASELINE_MAX)
    errors.push(
      `i18n-astro-text-baseline.json: ${baseline.length} entries exceeds the ratchet ceiling ` +
        `${ASTRO_TEXT_BASELINE_MAX} — the baseline only shrinks; translate new Astro template text ` +
        `(add it to i18n-core-keys.json and every locale) instead of baselining it`,
    );
  const baselineSet = new Set(baseline);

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

  return {
    errors,
    missing,
    stale,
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
    },
  };
}

function main() {
  const prune = process.argv.includes("--prune-baseline");
  const { errors, missing, stale, stats } = checkAstroText();
  console.log(
    `astro-text: ${stats.literals} eligible Astro template text literals in ${stats.files} .astro files, ` +
      `${stats.inCore} in core, ${stats.missing} missing (baseline ${stats.baseline}/${stats.baselineMax})`,
  );
  console.log(
    `astro-attr-branch: ${stats.attrBranchLiterals} eligible Astro attribute-branch string literals, ` +
      `${stats.attrBranchInCore} in core, ${stats.attrBranchMissing} missing (no baseline)`,
  );
  if (prune) {
    const newMissing = errors.filter(
      (e) => e.startsWith("Astro template text ") || e.startsWith("Astro attribute-branch string "),
    );
    if (newMissing.length) {
      console.error(`\ncheck-astro-text --prune-baseline refused: ${newMissing.length} new missing literal(s) must be translated first:`);
      for (const e of newMissing) console.error(`  - ${e}`);
      process.exit(1);
    }
    const baselinePath = path.join(WEB_ROOT, "scripts", "i18n-astro-text-baseline.json");
    const kept = JSON.parse(readFileSync(baselinePath, "utf8"))
      .filter((literal) => missing.has(literal))
      .sort();
    writeFileSync(baselinePath, `${JSON.stringify(kept, null, 1)}\n`);
    console.log(`pruned ${stale.length} stale baseline entr${stale.length === 1 ? "y" : "ies"}; baseline now ${kept.length}.`);
    return;
  }
  if (errors.length) {
    console.error(`\ncheck-astro-text FAILED (${errors.length} error(s)):`);
    for (const e of errors) console.error(`  - ${e}`);
    process.exit(1);
  }
  console.log("\ncheck-astro-text OK: no new hardcoded Astro template text or attribute-branch strings; baseline ratchet unchanged.");
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
