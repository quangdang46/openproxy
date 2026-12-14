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
 * Not scanned (add those strings to core by hand, as with dynamic
 * translate()/attribute values in check-i18n.mjs): expression
 * children ({"..."}, ternary/logical string branches, template
 * literals), strings in .ts files beyond the label:/title: tier,
 * and .astro template text. The round-44 audit counted ~125 unique
 * missing ternary-branch strings (mostly icon ligatures) and a few
 * .astro strings (callback/landing/index) as follow-up tiers.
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
 * new hardcoded text pass — translate the string instead.
 */
export const JSX_TEXT_BASELINE_MAX = 424;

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

/**
 * Scan one TSX/JSX source string. Returns [{ text, line }] for every
 * eligible JSX text literal (normalized, copy candidates only,
 * exclusions applied). Exported for tests.
 */
export function scanJsxTextSource(src) {
  const found = [];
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
      ? { names: new Set(), ariaHidden: false, iconClass: false, selfClosing: false }
      : parseAttributes(); // consumes up to > or />
    if (attrs.selfClosing) return true;

    const parent = elements[elements.length - 1];
    const excluded = Boolean(
      parent?.excluded
      || attrs.names.has("data-i18n-skip")
      || attrs.ariaHidden
      || attrs.iconClass,
    );
    elements.push({ tag, excluded });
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
    let ariaHidden = false;
    let iconClass = false;
    while (i < n) {
      while (i < n && /\s/.test(src[i])) i++;
      if (src[i] === "/" && src[i + 1] === "/") { skipLineComment(); continue; }
      if (src[i] === "/" && src[i + 1] === "*") { skipBlockComment(); continue; }
      if (src[i] === "/" && src[i + 1] === ">") { i += 2; return { names, ariaHidden, iconClass, selfClosing: true }; }
      if (src[i] === ">") { i++; return { names, ariaHidden, iconClass, selfClosing: false }; }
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
    return { names, ariaHidden, iconClass, selfClosing: true };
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
        i++;
        scanCode(true);
        if (src[i] === "}") i++;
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
  return found;
}

/**
 * Eligible JSX text literals under srcDir:
 * Map literal -> first "relative/path.tsx:line".
 */
export function jsxTextLiterals(srcDir) {
  const found = new Map();
  for (const file of walkSrc(srcDir).sort()) {
    const src = readFileSync(file, "utf8");
    for (const { text, line } of scanJsxTextSource(src)) {
      if (!found.has(text)) found.set(text, `${path.relative(srcDir, file)}:${line}`);
    }
  }
  return found;
}

/**
 * Run the guard. Paths default to the real tree; tests override
 * srcDir / baselinePath to prove planted strings fail.
 * Returns { errors, stats, missing, stale } where missing is a Map
 * of literal -> first location for literals not in core, and stale
 * is the sorted list of baseline entries no longer missing.
 */
export function checkJsxText({
  srcDir = path.join(WEB_ROOT, "src"),
  coreKeysPath = path.join(WEB_ROOT, "scripts", "i18n-core-keys.json"),
  baselinePath = path.join(WEB_ROOT, "scripts", "i18n-jsx-text-baseline.json"),
} = {}) {
  const errors = [];
  const coreKeys = JSON.parse(readFileSync(coreKeysPath, "utf8"));
  const coreSet = new Set(coreKeys);

  let baseline = [];
  try {
    baseline = JSON.parse(readFileSync(baselinePath, "utf8"));
  } catch (e) {
    errors.push(`i18n-jsx-text-baseline.json: ${e.message}`);
  }
  if (!Array.isArray(baseline) || baseline.some((k) => typeof k !== "string" || !k || k !== k.trim())) {
    errors.push("i18n-jsx-text-baseline.json: must be an array of non-empty trimmed strings");
    baseline = [];
  }
  if (new Set(baseline).size !== baseline.length)
    errors.push("i18n-jsx-text-baseline.json: duplicate baseline entries");
  const sorted = [...baseline].sort();
  if (baseline.some((k, idx) => k !== sorted[idx]))
    errors.push("i18n-jsx-text-baseline.json: entries must be sorted (reviewable diffs, shrink-only)");
  if (baseline.length > JSX_TEXT_BASELINE_MAX)
    errors.push(
      `i18n-jsx-text-baseline.json: ${baseline.length} entries exceeds the ratchet ceiling ` +
        `${JSX_TEXT_BASELINE_MAX} — the baseline only shrinks; translate new JSX text ` +
        `(add it to i18n-core-keys.json and every locale) instead of baselining it`,
    );
  const baselineSet = new Set(baseline);

  const literals = jsxTextLiterals(srcDir);
  const missing = new Map();
  for (const [literal, where] of literals) {
    if (!coreSet.has(literal)) missing.set(literal, where);
  }

  for (const [literal, where] of [...missing.entries()].sort(([a], [b]) => a.localeCompare(b))) {
    if (!baselineSet.has(literal))
      errors.push(
        `JSX text ${JSON.stringify(literal)} (${where}) is not a core key — add it to ` +
          `i18n-core-keys.json and translate it in every locale (do not add it to the ` +
          `JSX-text baseline; the baseline only shrinks)`,
      );
  }
  const stale = baseline.filter((literal) => !missing.has(literal)).sort();
  for (const literal of stale) {
    errors.push(
      `i18n-jsx-text-baseline.json: stale entry ${JSON.stringify(literal)} is no longer a ` +
        `missing JSX text literal (promoted to core, reworded, or removed) — delete it ` +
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
      baselineMax: JSX_TEXT_BASELINE_MAX,
    },
  };
}

function main() {
  const prune = process.argv.includes("--prune-baseline");
  const { errors, missing, stale, stats } = checkJsxText();
  console.log(
    `jsx-text: ${stats.literals} eligible JSX text literals, ${stats.inCore} in core, ` +
      `${stats.missing} missing (baseline ${stats.baseline}/${stats.baselineMax})`,
  );
  if (prune) {
    const newMissing = errors.filter((e) => e.startsWith("JSX text "));
    if (newMissing.length) {
      console.error(`\ncheck-jsx-text --prune-baseline refused: ${newMissing.length} new missing literal(s) must be translated first:`);
      for (const e of newMissing) console.error(`  - ${e}`);
      process.exit(1);
    }
    const baselinePath = path.join(WEB_ROOT, "scripts", "i18n-jsx-text-baseline.json");
    const kept = JSON.parse(readFileSync(baselinePath, "utf8"))
      .filter((literal) => missing.has(literal))
      .sort();
    writeFileSync(baselinePath, `${JSON.stringify(kept, null, 1)}\n`);
    console.log(`pruned ${stale.length} stale baseline entr${stale.length === 1 ? "y" : "ies"}; baseline now ${kept.length}.`);
    return;
  }
  if (errors.length) {
    console.error(`\ncheck-jsx-text FAILED (${errors.length} error(s)):`);
    for (const e of errors) console.error(`  - ${e}`);
    process.exit(1);
  }
  console.log("\ncheck-jsx-text OK: no new hardcoded JSX text; baseline ratchet unchanged.");
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
