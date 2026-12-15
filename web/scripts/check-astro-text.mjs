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
 * <textarea> default text, markup nested inside a template
 * {expression} (e.g. {cond && <p>Copy</p>}), which is delegated to
 * check-jsx-text.mjs's scanner so both tiers share one markup
 * lexer for embedded elements, and — round 51 finish — string
 * children of a template {expression} itself ({'Copy'},
 * {cond ? 'Alpha copy' : 'Bravo copy'}, {'Welcome ' + name} and
 * interpolated templates pinned as {…} patterns, array children):
 * the whole expression renders as a text node, so its string
 * leaves are template copy exactly like raw text. Call arguments
 * inside an expression ({format('yyyy-MM-dd')}, {cn('flex …')})
 * stay unscanned — no copy signal. Eligibility (isCopyCandidate) and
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
 *       text sink — .textContent/.innerText/.innerHTML/.outerHTML
 *       (+= too), document.title, tracked-attribute properties
 *       (.title/.placeholder/.ariaLabel/.ariaDescription/.alt),
 *       insertAdjacentHTML/insertAdjacentText arguments,
 *       append/prepend/before/after/replaceChildren and
 *       document.createTextNode string arguments,
 *       document.write/writeln, alert/confirm/prompt arguments,
 *       and setAttribute values for the runtime-tracked
 *       attributes (plus aria-valuetext/aria-roledescription).
 *       Sink-based on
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
 *       sinks; set:html is tag-split like innerHTML),
 *       aria-valuetext/aria-roledescription, which the runtime
 *       does not track, value= on <input type=submit|button|
 *       reset> (a button label the runtime never touches; other
 *       input values are data), and <style> content: "…"
 *       pseudo-element strings (category "style"; content: "",
 *       none, url(…), attr(…) and counter(…) are not copy).
 *       The runtime only walks document.body,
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
 *       signal and stay unscanned. (Template {expression} string
 *       children were in this unscanned list until the round-51
 *       finish; they are template copy now, see Scope above.)
 * Round-47 audit: 12 eligible residual literals, 1 already core
 * (callback.astro's 'Copied!'), 11 missing pinned in the
 * residual baseline — 9 callback script strings, Layout's meta
 * description, and Layout's default title. No og:/twitter:,
 * description=, set:text/set:html or aria-valuetext literals
 * exist yet; those rules guard new copy only.
 *
 * Round 51 expands category (c), whose round-47 name/prop sets
 * left real frontmatter copy unscanned: renamed defaults
 * ({ description: desc = '...' } — the target name has no copy
 * signal), hint/tooltip/headline/subheading/helperText/
 * errorText-style names, text:/hint:/tooltip:/desc:/ariaLabel:/
 * pageTitle:/errorMessage:-style and plural object props,
 * quoted "label":/"title": keys and the branch/array/concat/
 * template forms of label:/title: that check-i18n.mjs's static
 * regex cannot see, mixed/nested/branch array elements,
 * bullets/notes/steps/features-style copy arrays (prose
 * elements only), and composed values pinned as {…} patterns.
 * Computed copy keys ({['title']: '...'}) pin too (round 51
 * finish; check-i18n.mjs's static regex cannot see them). On
 * top of those frontmatter rules, the residual guard's
 * zero-ceiling tiers (branch/template/concat/static/imperative/
 * position — an explicit allowlist, NOT every tier the residual
 * scanner returns: its word/call tiers carry baselined missing
 * sets in .ts/.tsx and its classname tier is attribute-shaped,
 * so frontmatter single-word returns and generic call arguments
 * stay in the documented-residual list below rather than
 * hard-failing here against a zero ceiling) now run over the
 * frontmatter code itself —
 * frontmatter is plain TS, so return/assignment prose, member
 * assignments (props.title = '...'), sink arguments and throw
 * messages feeding a title/description/template prop pin here
 * exactly as they do in .ts/.tsx; console.* stays dev-only
 * and ungated. Findings dedupe on text+line and share the
 * residual baseline (still ceiling 0: the round-51 audit found
 * no missing frontmatter literal — Layout's default title and
 * default description are the only eligible frontmatter
 * literals in the tree, both already core; the description
 * default moved from a hardcoded <meta> literal into
 * frontmatter when Layout's declared-but-ignored description
 * prop was wired to the meta tag, so the residual total is
 * unchanged). The CLI prints the frontmatter category counts
 * separately (astro-frontmatter line).
 *
 * Head-copy caveat (applies to (b), (c) and Layout title=/
 * description= props): requiring these strings in core does
 * NOT localize them at runtime today. The runtime
 * (web/src/i18n/runtime.ts) only walks and observes
 * document.body; <title> and <meta> live in <head>, which is
 * never processed, and Layout.astro hardcodes <html lang="en">.
 * Browser-tab titles, meta descriptions and social-preview
 * copy therefore stay English in every locale even though
 * their source strings are translated in the locale files.
 * Promotion pins the English source so a future server-side or
 * head-aware runtime translation has keys to look up; it is
 * not evidence the head copy is localized. Body copy set from
 * frontmatter (template text, tracked attributes) does
 * localize through the normal runtime walk.
 *
 * Not scanned:
 *   - <style> raw contents beyond content: "…" strings (above);
 *   - HTML comments and JSX-style expression comments;
 *   - static attribute values beyond (b). The user-visible ones
 *     (placeholder/title/aria-label/aria-description/alt/label)
 *     are already required to be core keys by check-i18n.mjs,
 *     whose attribute tier walks .astro files too — rescanning
 *     them here would double-pin the same strings in two
 *     baselines (its patterns cover attr="…", attr={'…'} and
 *     attr={`…`} forms in .astro files). Non-copy attributes
 *     (class, href, id, directives) and data input value= stay
 *     outside both tiers.
 *   - frontmatter strings with no copy signal, mirroring the
 *     residual guard's documented residuals: generic call
 *     arguments, single-word return/arrow literals, enum/status
 *     tokens, import specifiers, route params ('_dynamic') and
 *     path prefixes ('/dashboard'). A copy string routed
 *     through a generic call or a non-copy-named single-word
 *     variable first is not tracked — bind it to a copy name
 *     or add it to core by hand.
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
import {
  COPY_ARRAY_PROPS,
  isCopyNamedTarget,
  isProsePattern,
  isStaticCopyProp,
  scanResidualSource,
} from "./check-i18n-residual.mjs";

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
 * Copy-named identifier (round 51 expansion): the round-47
 * last-segment copy words (title, pageTitle, metaDescription,
 * SITE_TITLE, headings, placeholder, alt, ...) unioned with
 * check-i18n-residual.mjs's position-tier name parts anywhere in
 * the name (helperText, errorText, titleText, hint, tooltip,
 * headline, subheading, desc, ...), so the frontmatter and .ts
 * tiers agree on what a copy-bearing name is. placeholder/alt
 * stay copy words here even though the position tier excludes
 * placeholder (format examples in .ts code): a frontmatter
 * placeholder/alt default is page copy by construction.
 */
const COPY_NAME_WORDS = new Set([
  "title", "titles", "description", "descriptions", "heading",
  "headings", "subtitle", "subtitles", "label", "labels",
  "caption", "captions", "placeholder", "placeholders",
  "message", "messages", "alt",
]);
function nameSegments(ident) {
  return ident
    .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1_$2")
    .toLowerCase()
    .split(/[^a-z]+/)
    .filter(Boolean);
}
function isCopyName(ident) {
  const segments = nameSegments(ident);
  return isCopyNamedTarget(ident)
    || (segments.length > 0 && COPY_NAME_WORDS.has(segments[segments.length - 1]));
}

/**
 * Copy-array variable names the copy-name test misses (round
 * 51): bullets/notes/steps/features/benefits/highlights (and
 * bulletPoints/featureList-style suffixes) hold copy lines, but
 * only prose elements pin — an enum array (steps: ['install',
 * 'build']) stays unscanned, mirroring the residual static
 * tier's copy-array prose rule. headings/titles/labels arrays
 * already pin every element via isCopyName.
 */
const COPY_ARRAY_WORDS = new Set([
  "bullet", "bullets", "note", "notes", "step", "steps",
  "feature", "features", "benefit", "benefits",
  "highlight", "highlights",
]);
const COPY_ARRAY_SUFFIXES = new Set(["points", "list", "items", "lines", "entries"]);
function isCopyArrayName(ident) {
  const segments = nameSegments(ident);
  if (!segments.length) return false;
  if (COPY_ARRAY_WORDS.has(segments[segments.length - 1])) return true;
  return segments.length > 1
    && COPY_ARRAY_WORDS.has(segments[segments.length - 2])
    && COPY_ARRAY_SUFFIXES.has(segments[segments.length - 1]);
}

/**
 * Object-prop keys whose string values are copy (round 51:
 * the residual static tier's isStaticCopyProp set — text/hint/
 * tooltip/headline/subheading/helperText/emptyText/header/
 * footer/body/desc/ariaLabel and *Label/*Title/*Message-style
 * suffixed keys — plus aria-label), minus exact label:/title:.
 * A plain unquoted label:/title: literal is already required
 * core by check-i18n.mjs's round-43 tier in .astro files, so it
 * is not double-pinned; the forms that tier cannot see (quoted
 * "label": keys, branch/array/concat/template values,
 * parenthesized literals) are scanned here.
 */
function isCopyPropKey(key) {
  if (key === "label" || key === "title") return false;
  if (key === "aria-label" || isStaticCopyProp(key)) return true;
  // Plural copy props (labels:, headings:, titles:) hold copy
  // lines like their singular forms; copy-array props
  // (notes:, descriptions:, ...) are handled prose-only by
  // the caller before this test.
  const singular = key.endsWith("s") ? key.slice(0, -1) : key;
  return singular === "label" || singular === "title"
    || isStaticCopyProp(singular);
}

/**
 * Static parts of the template literal at code[pos] === "`":
 * { parts, end, interpolated }, or null. parseJsString joins
 * the parts; pattern pinning needs them separate so each
 * substitution becomes one {…} placeholder.
 */
function parseTemplateParts(code, pos) {
  if (code[pos] !== "`") return null;
  const parts = [];
  let part = "";
  let i = pos + 1;
  const n = code.length;
  while (i < n && code[i] !== "`") {
    if (code[i] === "\\") {
      const e = code[i + 1];
      if (e === undefined) { i++; break; }
      const simple = { n: "\n", r: "\r", t: "\t", b: "\b", f: "\f", v: "\v", 0: "\0" };
      part += simple[e] ?? e;
      i += 2;
      continue;
    }
    if (code[i] === "$" && code[i + 1] === "{") {
      parts.push(part);
      part = "";
      i = findExpressionEnd(code, i + 1);
      continue;
    }
    part += code[i];
    i++;
  }
  parts.push(part);
  return { parts, end: Math.min(n, i + 1), interpolated: parts.length > 1 };
}

/** Is a composed {…} pattern copy by its static parts? */
function isCopyPatternText(pattern, parts) {
  if (pattern.includes("://")) return false;
  return isProsePattern(pattern)
    || parts.some((part) => isCopyCandidate(part.trim()));
}

/**
 * Render branches of a top-level ternary/logical expression:
 * [{ text, offset }] for the arms that can render (ternary
 * then/else, both sides of ||/??, the right of &&), or null
 * when the expression has no top-level branch operator. This
 * keeps a branch concatenation (cond ? 'Hi ' + name : 'Hello')
 * from being misread as one top-level concatenation.
 */
function splitRenderBranches(body) {
  const n = body.length;
  let depth = 0;
  for (let i = 0; i < n; i++) {
    const c = body[i];
    if (c === '"' || c === "'" || c === "`") {
      i = parseJsString(body, i).end - 1;
      continue;
    }
    if (c === "(" || c === "[" || c === "{") depth++;
    else if (c === ")" || c === "]" || c === "}") depth--;
    else if (depth === 0 && c === "?" && body[i + 1] !== "." && body[i + 1] !== "?") {
      // Find the matching ':' (nested ternaries count up).
      let nested = 1;
      let innerDepth = 0;
      for (let j = i + 1; j < n; j++) {
        const d = body[j];
        if (d === '"' || d === "'" || d === "`") {
          j = parseJsString(body, j).end - 1;
          continue;
        }
        if (d === "(" || d === "[" || d === "{") innerDepth++;
        else if (d === ")" || d === "]" || d === "}") innerDepth--;
        else if (innerDepth === 0 && d === "?" && body[j + 1] !== "." && body[j + 1] !== "?") nested++;
        else if (innerDepth === 0 && d === ":" && --nested === 0) {
          return [
            { text: body.slice(i + 1, j), offset: i + 1 },
            { text: body.slice(j + 1), offset: j + 1 },
          ];
        }
      }
      return null;
    } else if (depth === 0 && (body.startsWith("||", i) || body.startsWith("??", i))) {
      return [
        { text: body.slice(0, i), offset: 0 },
        { text: body.slice(i + 2), offset: i + 2 },
      ];
    } else if (depth === 0 && body.startsWith("&&", i)) {
      return [{ text: body.slice(i + 2), offset: i + 2 }];
    }
  }
  return null;
}

/**
 * Copy findings of one frontmatter value expression: plain /
 * ternary / logical string leaves (jsxExpressionStringLeaves),
 * plus a single {…} pattern finding when the value itself is a
 * concatenation or interpolated template building copy
 * ('Welcome ' + name, `Welcome ${name}` — a composed string can
 * never match a core key, so it pins as a pattern exactly like
 * the residual template/concat tiers; promotion means
 * restructuring, not translating the pattern). With
 * skipPlainStatic, a bare plain literal is dropped (the
 * check-i18n.mjs-owned label:/title: form; see isCopyPropKey).
 * Offsets are relative to `expr`.
 */
function frontmatterValueFindings(expr, { skipPlainStatic = false } = {}) {
  const lead = expr.length - expr.trimStart().length;
  let body = expr.trim();
  let bodyOffset = lead;
  // Strip whole-expression parentheses: ('Hi ' + name) is the
  // same composed copy; a parenthesized plain literal is NOT
  // the check-i18n-owned form, so it must still pin below.
  let parenthesized = false;
  while (body.startsWith("(") && findExpressionEnd(body, 0) === body.length) {
    parenthesized = true;
    body = body.slice(1, -1);
    bodyOffset += 1 + (body.length - body.trimStart().length);
    body = body.trim();
  }
  const branches = splitRenderBranches(body);
  if (branches) {
    // Branch leaves are never the check-i18n-owned plain form,
    // so skipPlainStatic does not propagate into the arms.
    return branches.flatMap((branch) =>
      frontmatterValueFindings(branch.text)
        .map((finding) => ({ ...finding, offset: bodyOffset + branch.offset + finding.offset })));
  }
  const operands = splitConcat(body);
  if (operands.length > 1) {
    let pattern = "";
    const parts = [];
    let hasLiteral = false;
    for (const operand of operands) {
      const trimmed = operand.text.trim();
      const parsed = parseJsString(trimmed, 0);
      const template = parseTemplateParts(trimmed, 0);
      if (parsed && !parsed.interpolated && parsed.end === trimmed.length) {
        pattern += parsed.text;
        parts.push(parsed.text);
        hasLiteral = true;
      } else if (template && template.end === trimmed.length) {
        pattern += template.parts.join("{…}");
        parts.push(...template.parts);
        hasLiteral = true;
      } else {
        pattern += "{…}";
      }
    }
    if (!hasLiteral || !isCopyPatternText(pattern.trim(), parts)) return [];
    return [{ text: pattern.trim(), offset: bodyOffset, pattern: true }];
  }
  const template = parseTemplateParts(body, 0);
  if (template?.interpolated && template.end === body.length) {
    const pattern = template.parts.join("{…}").trim();
    if (!isCopyPatternText(pattern, template.parts)) return [];
    return [{ text: pattern, offset: bodyOffset, pattern: true }];
  }
  const plain = parseJsString(body, 0);
  if (skipPlainStatic && !parenthesized
      && plain && !plain.interpolated && plain.end === body.length) {
    return [];
  }
  return jsxExpressionStringLeaves(expr)
    .map((leaf) => ({ text: leaf.text, offset: leaf.offset }));
}

/**
 * Copy elements of the array literal at code[pos] === "["
 * (round 51: mixed, nested and branch/template elements, not
 * only the round-47 pure string arrays). Object elements are
 * skipped here — their copy props are scanned by the
 * object-prop rule wherever they nest. Returns
 * [{ text, offset, pattern? }] with offsets relative to code.
 */
function parseArrayCopyElements(code, pos) {
  const items = [];
  const n = code.length;
  let i = pos + 1;
  while (i < n) {
    while (i < n && /[\s,]/.test(code[i])) i++;
    if (i >= n || code[i] === "]") break;
    const elementStart = i;
    const elementEnd = expressionExtent(code, i);
    const element = code.slice(elementStart, elementEnd);
    const trimmed = element.trim();
    const trimmedStart = elementStart + (element.length - element.trimStart().length);
    if (trimmed.startsWith("[")) {
      items.push(...parseArrayCopyElements(code, trimmedStart));
    } else if (!trimmed.startsWith("{")) {
      for (const finding of frontmatterValueFindings(element)) {
        items.push({ ...finding, offset: elementStart + finding.offset });
      }
    }
    i = Math.max(elementEnd, elementStart + 1);
  }
  return items;
}

/**
 * Frontmatter residual copy (round 47 category c, expanded
 * round 51): string literals bound to copy-named identifiers
 * (assignment or default, incl. array elements), renamed
 * destructuring/parameter defaults under a copy source key
 * ({ description: desc = '...' }, { title: titleText = '...' }
 * — the target name carries no copy signal, the source key
 * does), copy-array variables (prose elements only), and
 * object-prop values under copy keys (see isCopyPropKey;
 * copy-array props pin prose elements only). Composed
 * concat/template values pin as {…} patterns. This is unioned
 * with the residual scanner's tiers over the same code in
 * scanAstroSource (return/assignment prose, member assignments,
 * sink arguments, branch/template/concat forms in every copy
 * position); the rules here cover what those tiers deliberately
 * leave out (placeholder/alt defaults, single-word label/title
 * arrays, quoted and array label:/title: forms). `code` is the
 * frontmatter body; returned offsets are relative to it.
 * Eligibility filtering happens in the caller, except the
 * prose-only rule, which is applied here.
 */
function scanFrontmatterResidual(code) {
  const clean = blankComments(code);
  const found = [];
  const recordValue = (pos, { proseOnly = false, skipPlainStatic = false } = {}) => {
    // pos is just past '=' or ':' plus whitespace.
    const findings = clean[pos] === "["
      ? parseArrayCopyElements(clean, pos)
      : frontmatterValueFindings(
        clean.slice(pos, expressionExtent(clean, pos)),
        { skipPlainStatic },
      ).map((finding) => ({ ...finding, offset: pos + finding.offset }));
    for (const finding of findings) {
      if (proseOnly && !isProsePattern(finding.text.trim())) continue;
      found.push(finding);
    }
  };
  // ident = '...' / ident = [...] — declarations, destructuring
  // and parameter defaults. (?<![\w$.]) keeps member assignments
  // and longer identifiers out; (?![=>]) keeps ==/=> out. The
  // copy-name test is the false-positive filter: imports, route
  // params and path constants never match it.
  for (const m of clean.matchAll(/(?<![\w$.])([A-Za-z_$][\w$]*)\s*=(?![=>])\s*/g)) {
    const pos = m.index + m[0].length;
    if (isCopyName(m[1])) recordValue(pos);
    else if (isCopyArrayName(m[1]) && clean[pos] === "[") {
      recordValue(pos, { proseOnly: true });
    }
  }
  // key: target = '...' — renamed destructuring and parameter
  // defaults (also title: string = '...' annotations). The
  // source key is the copy signal, whatever the target is
  // called. An object-literal { title: x = '...' } assignment
  // expression matches too; its value is copy under title:
  // either way.
  for (const m of clean.matchAll(
    /(?<![\w$-])([A-Za-z][\w-]*|"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')\s*:\s*[A-Za-z_$][\w$]*\s*=(?![=>])\s*/g,
  )) {
    let key = m[1];
    if (key.startsWith('"') || key.startsWith("'")) key = parseJsString(key, 0)?.text ?? key;
    if (COPY_ARRAY_PROPS.has(key)) {
      recordValue(m.index + m[0].length, { proseOnly: true });
    } else if (key === "label" || key === "title" || isCopyPropKey(key) || isCopyName(key)) {
      recordValue(m.index + m[0].length);
    }
  }
  // key: '...' / key: [...] — object props. Quoted keys included;
  // the lookbehind keeps aria-label: from also matching label:
  // style suffixes and member access out.
  for (const m of clean.matchAll(/(?<![\w$-])([A-Za-z][\w-]*|"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')\s*:\s*/g)) {
    let key = m[1];
    const quoted = key.startsWith('"') || key.startsWith("'");
    if (quoted) key = parseJsString(key, 0)?.text ?? key;
    const pos = m.index + m[0].length;
    if (COPY_ARRAY_PROPS.has(key)) {
      recordValue(pos, { proseOnly: true });
    } else if (key === "label" || key === "title") {
      // Plain unquoted literal: check-i18n.mjs round-43 tier.
      // Quoted keys and every other form pin here.
      recordValue(pos, { skipPlainStatic: !quoted });
    } else if (isCopyPropKey(key)) {
      recordValue(pos);
    }
  }
  // {['title']: '...'} / {["description"]: desc = '...'} —
  // computed copy keys (round 51 finish). check-i18n.mjs's
  // static label:/title: regex cannot see this form, so even a
  // plain literal pins here (no skipPlainStatic).
  // The [{,] prefix keeps a ternary arm (cond ? arr['title'] :
  // 'fallback') from matching as a computed key.
  for (const m of clean.matchAll(
    /(?:^|[{,])\s*\[\s*("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')\s*\]\s*:\s*(?:[A-Za-z_$][\w$]*\s*=(?![=>])\s*)?/g,
  )) {
    const key = parseJsString(m[1], 0)?.text ?? m[1];
    const pos = m.index + m[0].length;
    if (COPY_ARRAY_PROPS.has(key)) {
      recordValue(pos, { proseOnly: true });
    } else if (key === "label" || key === "title" || isCopyPropKey(key) || isCopyName(key)) {
      recordValue(pos);
    }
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
    { re: /\.(textContent|innerText|innerHTML|outerHTML)\s*\+?=(?!=)\s*/g, html: (m) => m[1] === "innerHTML" || m[1] === "outerHTML" },
    // el.title = ... (document.title included) and the other
    // tracked-attribute properties (round 51 finish;
    // .label/.value stay out: both are as often data as copy).
    { re: /\.(?:title|placeholder|ariaLabel|ariaDescription|alt)\s*\+?=(?!=)\s*/g, html: () => false },
    // el.insertAdjacentHTML('beforeend', ...) / insertAdjacentText
    { re: /\.insertAdjacentHTML\s*\(\s*(?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')\s*,\s*/g, html: () => true },
    { re: /\.insertAdjacentText\s*\(\s*(?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')\s*,\s*/g, html: () => false },
    // el.append('...') / prepend / before / after /
    // replaceChildren — string arguments become text nodes.
    // (appendChild takes a node, so createTextNode is the sink.)
    { re: /\.(?:append|prepend|before|after|replaceChildren)\s*\(\s*/g, html: () => false, multi: true },
    { re: /\bdocument\.createTextNode\s*\(\s*/g, html: () => false },
    { re: /\bdocument\.write(?:ln)?\s*\(\s*/g, html: () => true, multi: true },
    // alert(...) / confirm(...) / prompt(...)
    { re: /(?<![\w$.])(?:alert|confirm|prompt)\s*\(\s*/g, html: () => false },
    // el.setAttribute('aria-label', ...) for tracked attributes
    { re: /\.setAttribute\s*\(\s*(?:"(?:placeholder|title|aria-label|aria-description|alt|label|aria-valuetext|aria-roledescription)"|'(?:placeholder|title|aria-label|aria-description|alt|label|aria-valuetext|aria-roledescription)')\s*,\s*/g, html: () => false },
  ];
  for (const { re, html, multi } of sinks) {
    for (const m of clean.matchAll(re)) {
      const isHtml = html(m);
      // multi sinks (append/write family) take several string
      // arguments; every argument is a text node.
      let argStart = m.index + m[0].length;
      for (;;) {
        const exprStart = argStart;
        const exprEnd = expressionExtent(clean, exprStart);
        const expr = clean.slice(exprStart, exprEnd);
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
        } else {
          for (const leaf of jsxExpressionStringLeaves(expr)) {
            found.push({ text: leaf.text, offset: exprStart + leaf.offset, html: isHtml });
          }
        }
        if (!multi || clean[exprEnd] !== ",") break;
        argStart = exprEnd + 1;
        while (argStart < clean.length && /\s/.test(clean[argStart])) argStart++;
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

/**
 * Scan one .astro source string. Returns [{ text, line }] for
 * every eligible frontmatter literal (rounds 47+51; see
 * header). Exported for tests.
 */
export function scanAstroFrontmatterSource(src) {
  return scanAstroSource(src).residual
    .filter(({ category }) => category === "frontmatter")
    .map(({ text, line }) => ({ text, line }));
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
   * eligibility-filtered like template text. preFiltered
   * findings (composed {…} patterns and the residual scanner's
   * own tiers, round 51) already passed their eligibility
   * rules, so only normalization applies. Frontmatter findings
   * dedupe on text+line: the frontmatter rules and the residual
   * tiers intentionally overlap there.
   */
  function recordResidualAtLine(raw, line, category, { html = false, preFiltered = false } = {}) {
    const fragments = html ? raw.split(/<[^>]*>/) : [raw];
    for (const fragment of fragments) {
      const text = normalizeAstroText(fragment);
      if (!text || (!preFiltered && !isCopyCandidate(text))) continue;
      if (category === "frontmatter"
          && foundResidual.some((r) => r.category === category && r.text === text && r.line === line)) {
        continue;
      }
      foundResidual.push({ text, line, category });
    }
  }
  function recordResidual(raw, start, category, html = false) {
    recordResidualAtLine(raw, lineAt(start), category, { html });
  }

  // Frontmatter copy (category c) — scanned before the template
  // walk; data-i18n-skip cannot apply to server-side code.
  // Round 51 unions two scanners over the same code: the
  // frontmatter rules above (copy-named/rename-default/array
  // forms) and check-i18n-residual.mjs's gated tiers, because
  // frontmatter is plain TS — every copy position those tiers
  // guard in .ts/.tsx (copy props, sink arguments, return /
  // variable / assignment / arrow prose, branch/template/concat
  // patterns, throw/push/DOM-sink imperative forms) is equally
  // user-visible when it feeds a page title, description or
  // template prop. console.* stays dev-only and ungated, as in
  // the residual guard.
  const fm = frontmatterRange(src);
  if (fm) {
    const code = src.slice(fm[0], fm[1]);
    for (const { text, offset, pattern } of scanFrontmatterResidual(code)) {
      recordResidualAtLine(text, lineAt(fm[0] + offset), "frontmatter", {
        preFiltered: Boolean(pattern),
      });
    }
    const baseLine = lineAt(fm[0]);
    // The residual guard's zero-ceiling tiers only (explicit
    // allowlist): word/call carry baselined missing sets in
    // .ts/.tsx, classname is attribute-shaped and consoleDev is
    // dev-only, so none of those pin here — frontmatter
    // single-word returns / generic call arguments stay in the
    // documented-residual list instead of hard-failing against
    // this guard's zero ceiling.
    const FRONTMATTER_RESIDUAL_TIERS = new Set([
      "branch", "template", "concat", "static", "imperative", "position",
    ]);
    for (const [tier, findings] of Object.entries(scanResidualSource(code))) {
      if (!FRONTMATTER_RESIDUAL_TIERS.has(tier)) continue;
      for (const { text, line } of findings) {
        recordResidualAtLine(text, baseLine + line - 1, "frontmatter", {
          preFiltered: true,
        });
      }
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
        // <input type="submit|button|reset" value="..."> is a
        // button label (round 51 finish); other input values
        // are data and stay unscanned.
        if (tag === "input") {
          const typeAttr = attrs.attrs.find((a) => a.name === "type");
          const type = typeAttr ? attrValue(typeAttr) : null;
          const valueAttr = attrs.attrs.find((a) => a.name === "value");
          if (type && /^(submit|button|reset)$/i.test(type.trim()) && valueAttr) {
            for (const value of attrCopyStrings(valueAttr)) {
              recordResidual(value, valueAttr.pos, "meta");
            }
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
        if (tag === "style" && !i18nSkip) {
          // Pseudo-element copy (round 51 finish):
          // content: "..." strings render as text the runtime
          // can never reach. content: ""/none/url()/attr()/
          // counter() carry no string literal and stay unscanned.
          const css = src.slice(contentStart, closeAt)
            .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, " "));
          for (const m of css.matchAll(/(?<![\w-])content\s*:\s*([^;}]+)/g)) {
            for (const s of m[1].matchAll(/"((?:\\.|[^"\\])*)"|'((?:\\.|[^'\\])*)'/g)) {
              const text = (s[1] ?? s[2]).replace(/\\(.)/g, "$1");
              recordResidual(text, contentStart + m.index, "style");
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
      // delegate to the JSX scanner. An excluded ancestor
      // (data-i18n-skip / aria-hidden / icon) suppresses it all.
      const parent = elements[elements.length - 1];
      const baseLine = lineAt(i);
      if (!parent?.excluded) {
        for (const { text, line } of scanJsxTextSource(inner)) {
          found.push({ text, line: baseLine + line - 1 });
        }
        // String children of the expression itself (round 51
        // finish): {'Copy'}, ternary/logical leaves, concat /
        // interpolated-template {…} patterns and array children
        // render as text nodes. frontmatterValueFindings gives
        // exactly the render-position leaves (call arguments and
        // markup arms yield none — markup is delegated above);
        // a direct skipTag parent (<code>{'...'}</code>) mirrors
        // record()'s runtime exclusion.
        if (!(parent && SKIP_TAGS.has(parent.tag))) {
          const cleanInner = blankComments(inner);
          const trimmed = cleanInner.trim();
          const findings = trimmed.startsWith("[")
            ? parseArrayCopyElements(cleanInner, cleanInner.indexOf("["))
            : frontmatterValueFindings(cleanInner);
          for (const { text, offset, pattern } of findings) {
            const normalized = normalizeAstroText(text);
            if (!normalized) continue;
            if (!pattern && !isCopyCandidate(normalized)) continue;
            found.push({
              text: normalized,
              line: lineAt(i + 1 + (offset ?? 0)),
            });
          }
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

  // Residual tier (round 47): script/meta/frontmatter/style copy, with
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
  // Per-category unique-literal counts (first occurrence wins,
  // as in astroResidualLiterals) so the frontmatter tier's
  // size is visible without splitting the shared baseline.
  const residualByCategory = {
    script: { literals: 0, inCore: 0, missing: 0 },
    meta: { literals: 0, inCore: 0, missing: 0 },
    frontmatter: { literals: 0, inCore: 0, missing: 0 },
    style: { literals: 0, inCore: 0, missing: 0 },
  };
  for (const [literal, { category }] of residualLiterals) {
    const bucket = residualByCategory[category];
    bucket.literals++;
    if (coreSet.has(literal)) bucket.inCore++;
    else bucket.missing++;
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
      residualByCategory,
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
    `astro-residual: ${stats.residualLiterals} eligible Astro script/meta/frontmatter/style literals, ` +
      `${stats.residualInCore} in core, ${stats.residualMissing} missing ` +
      `(baseline ${stats.residualBaseline}/${stats.residualBaselineMax})`,
  );
  const fmStats = stats.residualByCategory.frontmatter;
  console.log(
    `astro-frontmatter: ${fmStats.literals} eligible Astro frontmatter literals, ` +
      `${fmStats.inCore} in core, ${fmStats.missing} missing ` +
      `(shared residual baseline ${stats.residualBaseline}/${stats.residualBaselineMax})`,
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
