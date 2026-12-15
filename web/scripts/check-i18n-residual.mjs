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
 * "other"), so that remains a documented residual.
 *
 * Round 48 expands the scanned positions with two more tiers,
 * each with its own shrink-only baseline and ceiling, without
 * changing the branch/template/concat tiers' scope or counts:
 *
 *   static     plain static string leaves in the expanded copy
 *              positions above (description: "…", message={"…"},
 *              notify.error("…"), setError("…") — round 47
 *              guarded only their branch/template/concat forms),
 *              plus the positions that form exposes: static
 *              attribute values (hint="…", message="…", which
 *              the lexer previously treated as opaque),
 *              copy-bearing names outside the round-47 sets
 *              (desc:, ariaLabel=, and *Label/*Placeholder/
 *              *Hint/*Caption/*Heading/*Subtitle/*Description/
 *              *Message/*Tooltip/*Title props and attributes,
 *              incl. quoted object keys — "label": "…" escapes
 *              the round-43 regex tier), plain string elements
 *              of array literals in those positions
 *              (description: ["…", "…"]), and prose string
 *              elements of copy-array props / copy-named array
 *              variables (notes: ["…"], const BULLETS = ["…"];
 *              prose rule, so enum arrays like options:
 *              ["web", "news"] stay unscanned). Static label:/
 *              title: object props, static tracked attributes
 *              and translate("…") stay owned by check-i18n.mjs
 *              (no double-pin); placeholder-only literals
 *              ("{{model}}") are substitution slots, not copy.
 *              Branch/template/concat forms under the new
 *              names, inside arrays, or under quoted keys are
 *              NOT scanned (only the static form is pinned
 *              here) — a documented residual, so the round-47
 *              form tiers keep their exact counts.
 *   imperative string leaves of every form (static, branch,
 *              template/concat patterns) in imperative copy
 *              positions no tier scanned: throw new Error(…)
 *              (and TypeError/RangeError/…; the message surfaces
 *              through catch handlers into notify/setError UI),
 *              throw "…", .push(…) first arguments
 *              (activeModes.push("On reset"); router.push paths
 *              are excluded by eligibility), DOM text-sink
 *              assignments (.textContent/.innerText/.innerHTML
 *              = and +=, document.title =, insertAdjacentHTML's
 *              HTML argument — static HTML is split into its
 *              text fragments — and setAttribute values for the
 *              runtime-tracked attributes), and the prompt /
 *              window.alert / window.confirm / window.prompt
 *              sinks (bare alert/confirm were already round-47
 *              sinks; prompt and the window.* forms were not).
 *
 * Round 50 adds one more tier for the positions rounds 47-48
 * left unscanned, plus an explicit dev-only classification:
 *
 *   position   static/branch string leaves in return statements
 *              and concise arrow bodies, scalar variable
 *              declarations, and generic assignments (plain,
 *              member and element-access targets; =, +=, ||=,
 *              ??=, &&= — which also covers parameter /
 *              destructuring defaults, class fields and enum
 *              members). Assignment and arrow positions also
 *              pin template/concat patterns (return/variable
 *              template/concat already pin in their round-47
 *              tiers; a copy-named variable template/concat
 *              below the prose rule pins here instead, so no
 *              literal is double-pinned). These positions do
 *              not by themselves prove user visibility, so
 *              eligibility is stricter than the copy positions
 *              above (isPositionCopyCandidate): prose (the
 *              isProsePattern rule) in any of them, or a
 *              copy-named target (label/message/errorText/…
 *              name parts; placeholder is deliberately not a
 *              copy part — placeholder-named variables hold
 *              format examples) with a non-enum-shaped literal.
 *              Utility-class lists, shell commands, markup /
 *              JSON / config snippets, hyphenated tokens and
 *              lowercase single tokens (enum/icon/command
 *              shaped) are excluded, as are the DOM text-sink
 *              assignments the imperative tier already owns.
 *              Single-word return/arrow literals and generic
 *              call arguments stay unscanned: the audit found
 *              them dominated by enum/status tokens and
 *              non-copy arguments respectively.
 *   console.*  scanned and inventoried (scanResidualSource's
 *              consoleDev list, counted in the CLI summary)
 *              but classified dev-only and NOT gated: console
 *              output reaches developer tools, not the UI, so
 *              no baseline pins it and new log lines do not
 *              fail the guard or need translating. A string
 *              that is also assigned/returned for display is
 *              still caught by the position tier at that site.
 *
 * Round 51 closes the three residuals the round-50 header
 * left documented, as three more shrink-only tiers (own
 * baselines/ceilings, disjoint from the position tier so its
 * baseline is untouched):
 *
 *   word       single-word static/branch leaves in return
 *              statements and concise arrow bodies, but only
 *              capitalised label shapes ("Expired", "Now",
 *              "Per-Turn", "Saving..."). Lowercase single
 *              tokens stay unscanned: the audit found them
 *              dominated by enum/status/locale/icon tokens
 *              (configured, other, not_configured,
 *              folder_shared, en, browser, password), and a
 *              return/arrow position carries no target name
 *              to prove copy the way the position tier's
 *              copy-named targets do. ALL-CAPS tokens stay
 *              unscanned too (error-badge codes AUTH/QUOTA/
 *              ERR, timezone UTC — tags, not labels), as do
 *              paths, URLs, colours, versions and symbols
 *              (isCopyCandidate). A lowercase label returned
 *              by a *Label helper (queued/testing) therefore
 *              remains a documented residual.
 *   call       prose string leaves / template / concat
 *              patterns in generic call arguments — any call
 *              or new expression no earlier tier owns
 *              (announceCopy("Copy failed"),
 *              setTsProgress("Waiting for …"),
 *              requestUserAuth(url, "Open Login Page"),
 *              describeFailure(res, "delete alias"),
 *              backendErrorMessage(data, "Failed to …"),
 *              useState("Hello, this is …"), a non-thrown
 *              new Error("Failed to read file"), tagged
 *              templates, calls nested in template
 *              substitutions). Eligibility is the prose rule
 *              (isProsePattern) plus the position tier's
 *              class-list/shell/CSS/markup exclusions; static
 *              HTML arguments pin their text fragments
 *              (document.write("<p>Connecting to …</p>")).
 *              Single-word call arguments stay unscanned
 *              (enum/key/format tokens: "Binding", "RIFF"),
 *              as do match-needle and DOM-query callees
 *              (includes/startsWith/replace/split,
 *              querySelector/getAttribute/createElement/
 *              addEventListener/classList, …), clipboard
 *              payload callees (copy/handleCopy/writeText —
 *              the payload is copied, not displayed), the
 *              sinks earlier tiers own (translate/alert/
 *              confirm/prompt/notify methods, set*Error|
 *              Message|Warning, console methods, .push,
 *              insertAdjacentHTML/
 *              setAttribute, thrown Error constructors), and
 *              prose nested in array/object arguments
 *              (foo(["Save changes"]) — copy-named object
 *              props are the static tier's).
 *   classname  className/class attribute values (static,
 *              expression, template and its substitution
 *              branches), cn/clsx/classNames/twMerge/cva
 *              arguments, classList.* arguments and
 *              className: object props, scanned for the
 *              opposite anomaly: a token that is not
 *              class-shaped. Class tokens are lowercase
 *              utility/custom names with -/_/:/[/] etc.
 *              (flex, text-text-muted, hover:bg-primary/10,
 *              bg-[#262626], top-[calc(100%+10px)],
 *              material-symbols-outlined) and never pin; a
 *              capitalised label word or sentence punctuation
 *              inside a class position (className={`flex
 *              ${x} Save changes`}) pins the whole literal/
 *              pattern, since copy there renders nothing and
 *              was almost certainly misplaced. Lowercase
 *              prose in a class position is indistinguishable
 *              from a class list and stays a documented
 *              residual. Round-51 audit: every className/cn
 *              literal in the tree is pure class tokens, so
 *              this tier starts at zero eligible / zero
 *              missing with a zero ceiling.
 * Round-51 audit: word 9 eligible, 7 in core, 2 missing
 * (Expired, Now — formatTimeRemaining/formatRelativeTime);
 * call 39 eligible, 23 in core, 16 missing; classname 0
 * eligible. The word/call missing sets are disjoint from
 * the position baseline (and from each other); three call
 * literals already in core also appear in the branch/
 * position tiers at other sites, as with earlier tiers.
 * Inventories cross-checked against the TypeScript compiler
 * AST at introduction (identical eligible sets). Round 52
 * promoted all 18 word/call entries (see the ceiling
 * comment), so every residual baseline is now 0.
 *
 * Round 55 audits the tiers rounds 50-51 left documented as
 * unscanned (cross-checked against the TypeScript compiler
 * AST: identical word/call/classname sets) and closes every
 * subset that carries a copy signal, without pinning the
 * enum-dominated remainder:
 *
 *   word       extended to lowercase single-word return/arrow
 *              leaves inside label/format helpers only
 *              (isLabelHelperName: Label/Title-suffixed or
 *              format-/fmt-prefixed — the name proves the
 *              value renders as copy). Audit: 71 unique
 *              lowercase returns overall (65 missing, enum/
 *              locale/icon dominated: configured/other,
 *              locale codes, status variants) and 7 ALL-CAPS
 *              badge codes/timezone (AUTH/ERR/MODEL/NET/
 *              QUOTA/RUNTIME/UTC), both still unscanned in
 *              general; the helper subset was 6 eligible at
 *              audit (queued/testing/success/failed from
 *              getOneByOneLabel, never from fmtWhen, limits
 *              from formatClaudeResetClears), 1 in core, 5
 *              promoted (limits then restructured onto
 *              translate() below, so the tier now pins 14
 *              eligible, all in core). Status-suffixed names
 *              are not a label signal
 *              (getConfigStatus/getConnectionStatus return
 *              enum tokens); the one genuine status-label
 *              helper, claudeGrantStatus, was wrapped in
 *              translate() instead (paused/expired/
 *              unavailable promoted, pinned by the translate
 *              tier), and formatClaudeResetClears now
 *              composes translate("{0} limits", …) over
 *              translated limit names (session/weekly/Opus
 *              weekly/Sonnet weekly promoted).
 *   call       extended to capitalised single-word label
 *              arguments (setTsProgress("Connecting..."),
 *              truncate("Unknown", …): the audit's only 2,
 *              both already core), with Map/Headers/FormData
 *              member key access excluded (headers.get(
 *              "Retry-After"), headers.set("Content-Type", …)
 *              are header names; bare set(…) stays scanned —
 *              it is the zustand setter). Lowercase
 *              single-word arguments stay unscanned: 97
 *              unique / 87 missing, enum/key/format tokens
 *              (apikey, asc, en, error, …).
 *   nested     new tier: prose leaves nested in array/object
 *              generic call arguments, including objects
 *              returned from callback arguments
 *              (set({ error: "Failed to fetch settings" }),
 *              JSON.stringify({ name: "Default Key" }),
 *              map((node) => ({ name: node.name || "OpenAI
 *              Compatible" }))). Copy-prop values stay with
 *              the static tier, copy-array props with its
 *              prose rule, className with classname — no
 *              double-pin. Introduction: 15 eligible, 6 in
 *              core, 9 missing, all promoted (zero ceiling,
 *              no baseline entry ever needed). The AST audit
 *              of direct array/object arguments found 79
 *              unique prose literals (76 in core, mostly
 *              copy-prop values the static tier already
 *              owns); the scanner's callback/branch descent
 *              found the 6 further missing literals the
 *              direct-argument audit could not see.
 *   classname  extended to class strings held in plain
 *              variables/assignments (isClassNamedTarget:
 *              cls, accentClass, el.className = …, typed
 *              declarations, parameter/destructuring
 *              defaults). Audit: 10 unique such literals,
 *              all pure class tokens; tier stays 0 eligible.
 *              Lowercase prose in a class position remains
 *              indistinguishable from a class list (1948
 *              unique class-position literals, 0 non-class
 *              tokens) and stays a documented residual, as
 *              do class strings under names with no class
 *              signal (NAV_ITEM_BASE).
 *   frontmatter .astro frontmatter now also scans here for
 *              the tiers check-astro-text.mjs's frontmatter
 *              allowlist excludes (word/call/classname, plus
 *              nested), same zero ceilings, no double-pin
 *              against the Astro residual baseline. Audit:
 *              0 eligible in all four tiers across the 32
 *              .astro files. console.* stays dev-only and
 *              ungated everywhere (142 unique, unchanged).
 *
 * Still documented residuals: lowercase single-word
 * return/arrow tokens outside label/format helpers, ALL-CAPS
 * single-word returns (badge codes/timezones), lowercase
 * single-word generic call arguments, nested single words
 * under non-copy keys, lowercase prose in class positions,
 * class strings under names with no class signal, plain
 * object values under non-copy keys outside a generic call
 * argument, and .astro frontmatter console.* (dev-only).
 * Round-50 audit: position 83 eligible, 43 in core, 40 missing
 * (pinned); consoleDev 142 unique dev-only literals/patterns
 * inventoried, none gated. The earlier tiers' eligible sets
 * were unchanged by the round-50 anchors on the same tree
 * (branch 118, template 0, concat 0, static 401,
 * imperative 36).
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
 * all missing. Round-48 audit (pre-merge tree, see the ceiling
 * comment): static 401 eligible, 110 in core, 291 missing;
 * imperative 67 eligible, 12 in core, 55 missing; branch/
 * template/concat sets unchanged by the round-48 expansion on
 * the same tree. The scanner is a small hand-written JSX-aware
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
  decodeEntities,
  isCopyCandidate,
  TRANSLATABLE_ATTRIBUTES,
} from "./check-jsx-text.mjs";

const WEB_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Ratchet ceilings: the round-47 counts of eligible literals
 * missing from core per form (concat lowered 4 -> 0 in round 48
 * when all 4 sites were restructured onto core-key fragments /
 * a single static literal; branch lowered 90 -> 0 in round 48
 * when all 90 branch literals were promoted to core and
 * translated into all 34 locales; template lowered 175 -> 47
 * in round 48 when 128 patterns were restructured onto
 * core-key fragments / JSX fragment text nodes, +103 core
 * keys translated into all 34 locales, then 47 -> 0 in
 * round 49 when the remaining long-prose/singleton-label
 * patterns were restructured into full-sentence placeholder
 * keys (translate("Wait {0}s", n); runtime substitutes values
 * into the translated sentence), +54 core keys translated
 * into all 34 locales). Lower as entries are
 * promoted / restructured and pruned; never raise to make new
 * copy pass.
 */
export const RESIDUAL_BRANCH_BASELINE_MAX = 0;
export const RESIDUAL_TEMPLATE_BASELINE_MAX = 0;
export const RESIDUAL_CONCAT_BASELINE_MAX = 0;
/**
 * Round-48 static/imperative ceilings: the introduction counts
 * of eligible literals missing from core (static 401 eligible /
 * 110 in core / 291 missing; imperative 67 / 12 / 55). Same
 * shrink-only rule thereafter. Imperative lowered 55 -> 0 in
 * round 49 when all 55 were promoted: the 27 static literals
 * added to core and translated into all 34 locales (the two
 * window.prompt literals also wrapped in translate(), since
 * prompt text is not a DOM text node), and the 28 composed
 * patterns restructured onto translate() fragments (+23 new
 * fragment keys; the other pattern fragments were already
 * core or among the 27 statics).
 */
// Round 49 (static batch 1): first 100 baseline entries (sorted
// "$10 free credit…" through "Fast explorer subagent…") promoted
// to core and translated into all 34 locales; 291 -> 191.
// Round 49 (static batch 2): next 100 baseline entries (sorted
// "Final response to client" through "Please paste CLIProxyAPI
// auth JSON") promoted likewise; 191 -> 91.
// Round 50: final 91 baseline entries (sorted "Please paste at
// least one proxy line." through the xAI Grok Bedrock note)
// promoted likewise; 91 -> 0.
export const RESIDUAL_STATIC_BASELINE_MAX = 0;
export const RESIDUAL_IMPERATIVE_BASELINE_MAX = 0;
/**
 * Round-50 position ceiling: the introduction count of eligible
 * return/variable/assignment/arrow literals missing from core
 * (see the audit note in the header). Same shrink-only rule.
 * Console literals are dev-only and have no ceiling/baseline.
 * Lowered 39 -> 0 in round 51 when all 39 pinned entries were
 * promoted: the 35 static literals added to core and translated
 * into all 34 locales, and the 4 composed patterns restructured
 * onto full-sentence placeholder keys (translate("Connect {0}",
 * name), "Failed to add {0} ({1})", "Legacy: {0}", "in {0}"),
 * likewise translated into all 34 locales.
 */
export const RESIDUAL_POSITION_BASELINE_MAX = 0;
/**
 * Round-51 word/call/classname ceilings: the introduction
 * counts of eligible literals missing from core (see the
 * header; classname starts at zero — the audit found only
 * class tokens). Same shrink-only rule thereafter. Word/call
 * lowered 2/16 -> 0 in round 52 when all 18 pinned entries
 * were promoted: the 2 word and 12 static call literals added
 * to core and translated into all 34 locales (the TTS sample
 * sentence and embedding pangram identical-by-design), 3 call
 * patterns restructured onto placeholder keys
 * (translate("Downloading cloudflared... {0}%", n),
 * "Request failed ({0})", "request failed ({0})"), the
 * `{…} mock mode` pattern restructured onto the already-core
 * "enable mock mode"/"disable mock mode" branch literals, and
 * the document.write Tailscale string wrapped in translate()
 * (a fresh tab has no runtime DOM observer).
 */
export const RESIDUAL_WORD_BASELINE_MAX = 0;
export const RESIDUAL_CALL_BASELINE_MAX = 0;
export const RESIDUAL_CLASSNAME_BASELINE_MAX = 0;
/**
 * Round-55 nested ceiling: starts at zero — introduction
 * found 15 eligible non-copy-key nested literals, 6 in core
 * and 9 missing, all 9 promoted to core in the same round,
 * so no baseline entry was ever needed. Same shrink-only
 * rule thereafter.
 */
export const RESIDUAL_NESTED_BASELINE_MAX = 0;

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

/**
 * Round-48 static tier name sets: the round-47 copy names plus
 * desc / ariaLabel and copy-suffixed names (inputLabel,
 * errorMessage, pageTitle, authHint, …). Exact label/title are
 * excluded by the caller where check-i18n.mjs already owns them.
 */
const COPY_NAME_SUFFIX =
  /^[A-Za-z_$][\w$]*(?:Label|Placeholder|Hint|Caption|Heading|Subtitle|Description|Message|Tooltip|Title)$/;
export function isStaticCopyProp(name) {
  return COPY_OBJECT_PROPS.has(name) || name === "desc" || COPY_NAME_SUFFIX.test(name);
}
export function isStaticCopyAttribute(name) {
  return COPY_ATTRIBUTES.has(name) || name === "desc" || name === "ariaLabel"
    || COPY_NAME_SUFFIX.test(name);
}

/**
 * Object props / component props whose array elements render as
 * copy lines (prose rule applies; enum arrays stay unscanned).
 */
export const COPY_ARRAY_PROPS = new Set([
  "notes", "bullets", "hints", "warnings", "steps", "guideSteps",
  "features", "benefits", "highlights", "descriptions", "messages",
]);

/** Copy-named array variables (const BULLETS = […], const hints = […]). */
const COPY_ARRAY_VAR =
  /(?:^|_)(?:LABELS?|TITLES?|HEADINGS?|MESSAGES?|HINTS?|DESCRIPTIONS?|CAPTIONS?|STEPS?|BULLETS?|NOTES?|WARNINGS?|FEATURES?|BENEFITS?|HIGHLIGHTS?)(?:_|$)|(?:Label|Title|Heading|Message|Hint|Description|Caption|Step|Bullet|Note|Warning|Feature|Benefit|Highlight)s?$/;

/** Static-tier eligibility: copy candidate, not a {{slot}} alone. */
export function isStaticCopyCandidate(text) {
  if (/^\{\{[^{}]*\}\}$/.test(text) || /^\{[^{}]*\}$/.test(text)) return false;
  // Utility-class lists in copy-named props (text:
  // "text-green-800 dark:text-green-400") are styling, not copy.
  const tokens = text.split(/\s+/);
  const classShaped = (tok) =>
    /^[a-z][a-z0-9]*(?:[-/:][a-z0-9[\].%]+)+$/.test(tok);
  if (tokens.every(classShaped)
      && (tokens.length > 1 || /[0-9:/]/.test(tokens[0]))) return false;
  return isCopyCandidate(text);
}

const ERROR_CONSTRUCTORS = new Set([
  "Error", "TypeError", "RangeError", "SyntaxError",
  "ReferenceError", "EvalError", "URIError", "AggregateError",
]);
const DOM_TEXT_SINKS = new Set(["textContent", "innerText", "innerHTML"]);
/** setAttribute names whose value renders as copy (astro parity). */
const SET_ATTRIBUTE_COPY = new Set([
  ...TRANSLATABLE_ATTRIBUTES, "aria-valuetext", "aria-roledescription",
]);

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

/**
 * Round-50 position tier: name parts that prove a variable /
 * assignment target holds copy (errorMessage, modalTitle,
 * sortLabel, streamErr, …). Tokenised on camelCase/snake_case
 * boundaries so outputExt does not match "text". placeholder,
 * status, name and body are deliberately absent: variables so
 * named hold format examples, enum tokens, entity names and
 * request payloads at least as often as copy (their prose
 * values still pin via the prose rule).
 */
const COPY_TARGET_PARTS = new Set([
  "label", "title", "message", "text", "hint", "caption",
  "heading", "subheading", "subtitle", "description", "tooltip",
  "error", "warning", "notice", "helper", "headline", "desc",
  "msg", "err",
]);
export function isCopyNamedTarget(name) {
  if (!name) return false;
  const parts = name
    .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1_$2")
    .split(/[^A-Za-z]+/)
    .filter(Boolean)
    .map((part) => part.toLowerCase());
  // cssText / styleText / classLabel hold styling, not copy.
  if (parts.some((part) => ["css", "class", "style"].includes(part)))
    return false;
  return parts.some((part) => COPY_TARGET_PARTS.has(part));
}

/** CSS declaration block ("position:absolute;width:1px;…"). */
function isCssDeclarations(text) {
  return /^(?:[a-z-]+:[^;]+;)+[a-z-]*:?[^;]*$/.test(text);
}

const SHELL_COMMAND =
  /^(cargo|npm|pnpm|npx|yarn|bun|deno|node|pip|pip3|brew|apt|apt-get|curl|wget|git|docker|kubectl|go|python3?|openproxy|sudo|systemctl)\s+(install|add|run|exec|settings|update|build|start|dev|test|clone|pull|push|get|apply|check)\b/;

/** Utility-class list ("relative flex items-center gap-3 …"). */
function isClassList(text) {
  const tokens = text.split(/\s+/);
  if (tokens.length < 3) return false;
  if (!tokens.every((tok) => /^[a-z][a-z0-9]*(?:[-/:][a-z0-9[\].%]+)*$/.test(tok)))
    return false;
  const utility = tokens.filter((tok) => /[-/:]/.test(tok) || /\d/.test(tok));
  return utility.length / tokens.length >= 0.4;
}

/**
 * Round-50 position eligibility for a static/branch literal:
 * prose in any return/variable/assignment/arrow position, or a
 * copy-named target with a literal that is not enum-shaped.
 * Markup/JSON/config snippets, shell commands, class lists,
 * hyphenated tokens and lowercase single tokens never pin.
 */
export function isPositionCopyCandidate(text, targetName = null) {
  if (!isStaticCopyCandidate(text)) return false;
  if (text.includes("\n") || text.includes("=")) return false;
  if (/^[<[{]/.test(text)) return false; // markup / JSON / code snippet
  if (/^[a-z][a-z0-9]*(?:-[a-z0-9]+)+$/.test(text)) return false;
  if (SHELL_COMMAND.test(text)) return false;
  if (isClassList(text) || isCssDeclarations(text)) return false;
  if (isProsePattern(text)) return true;
  if (!isCopyNamedTarget(targetName)) return false;
  // Copy-named but enum/icon/command shaped ("hermes" under
  // runHint, "failed" under message): lowercase single tokens
  // stay unscanned; capitalised labels ("Save") pin.
  if (!/\s/.test(text) && /^[a-z]/.test(text)) return false;
  return true;
}

/**
 * Round-50 position eligibility for a template/concat pattern
 * ({…} placeholders): prose pattern, or copy-named target
 * (the parser already required a copy-candidate static part).
 */
export function isPositionPatternCandidate(pattern, targetName = null) {
  if (isNonCopyPattern(pattern)) return false;
  if (pattern.includes("\n") || /^[<[{]/.test(pattern)) return false;
  if (SHELL_COMMAND.test(pattern)) return false;
  if (isClassList(pattern.replaceAll("{…}", "x"))) return false;
  if (isCssDeclarations(pattern)) return false;
  return isProsePattern(pattern) || isCopyNamedTarget(targetName);
}

/** Copy-position eligibility for a composed pattern + its static parts. */
function isCopyPattern(pattern, parts) {
  if (isNonCopyPattern(pattern)) return false;
  return parts.some((part) => isCopyCandidate(part.trim()));
}

/**
 * Round-51 word eligibility: a single-word return/arrow leaf
 * that is label-shaped — capitalised word, optionally
 * hyphen/apostrophe-joined or carrying trailing ellipsis /
 * sentence punctuation ("Expired", "Per-Turn", "Saving...").
 * Lowercase tokens (enum/status/locale/icon) and ALL-CAPS
 * tokens (badge codes, timezones) never pin; see header.
 */
export function isSingleWordLabel(text) {
  if (/\s/.test(text) || !isCopyCandidate(text)) return false;
  return /^[A-Z][a-z]+(?:[-'][A-Z]?[a-z]+)*[.…!?:]?$/.test(text)
    || /^[A-Z][a-z]+\.\.\.$/.test(text);
}

/**
 * Round-55 word eligibility, lowercase half: a lowercase
 * single-word return/arrow leaf pins only inside a helper
 * whose name proves the return value is rendered copy — a
 * Label/Title-suffixed helper (getOneByOneLabel returning
 * "queued" / "testing" / "success" into a badge) or a
 * format-/fmt-prefixed
 * formatter (fmtWhen returning "never"). Everywhere else the
 * round-55 audit found lowercase returns enum/locale/icon
 * dominated (71 unique, 65 missing: configured/other x13-15,
 * locale codes, status variants), so they stay unscanned;
 * *Status is deliberately not a label signal (getConfigStatus
 * / getConnectionStatus return enum tokens). ALL-CAPS returns
 * stay unscanned too (7 unique badge codes/timezone: AUTH,
 * ERR, MODEL, NET, QUOTA, RUNTIME, UTC).
 */
export function isLowerSingleWordLabel(text) {
  if (/\s/.test(text) || !isCopyCandidate(text)) return false;
  return /^[a-z][a-z]+(?:[-'][a-z]+)*[.…!?:]?$/.test(text)
    || /^[a-z][a-z]+\.\.\.$/.test(text);
}
export function isLabelHelperName(name) {
  return /^(?:label|title)$/i.test(name)
    || /(?:Label|Title)$/.test(name)
    || /^(?:format|fmt)[A-Z]/.test(name);
}

/**
 * Round-55 classname positions, plain-variable half: a
 * variable/assignment target whose name proves it holds a
 * class list (accentClass, bgClass, cls, el.className = …).
 * The round-55 audit found 10 unique such literals, all pure
 * class tokens. A class string under a name with no class
 * signal (NAV_ITEM_BASE) stays a documented residual.
 */
export function isClassNamedTarget(name) {
  if (!name) return false;
  return /^(?:cls|className|classNames)$/.test(name)
    || /(?:Class|ClassName|Classes)$/.test(name)
    || /_CLASS(?:NAME)?$/.test(name);
}

/**
 * Round-51 call eligibility: prose (the isProsePattern rule)
 * in a generic call argument, minus class lists, shell
 * commands, CSS declarations and markup/selector/config
 * shapes. Applies to static/branch leaves and to template/
 * concat patterns ({…} placeholders) alike; single-word
 * arguments are never prose, so enum/key tokens stay out
 * (round 55 pins capitalised single-word labels separately
 * in the call slice, not here). Static HTML is split into
 * text fragments by the caller
 * before this check, like the imperative tier.
 */
export function isCallCopyCandidate(text) {
  if (!isProsePattern(text)) return false;
  if (/^([<[]|\{(?!…\})|[.#])/.test(text)) return false; // markup/JSON/selector, not a {…} placeholder
  if (SHELL_COMMAND.test(text)) return false;
  if (isClassList(text.replaceAll("{…}", "x"))) return false;
  if (isCssDeclarations(text)) return false;
  return true;
}

/**
 * Round-51 classname eligibility: a literal/pattern in a
 * class position pins only when some whitespace-separated
 * token is not class-shaped. Class tokens are lowercase
 * utility/custom names, optionally variant-prefixed and/or
 * carrying arbitrary values (hover:bg-primary/10,
 * bg-[#262626], top-[calc(100%+10px)], shadow-[var(--x)],
 * material-symbols-outlined, -mt-2, !font-bold, w-1/2).
 * A capitalised label word, an apostrophe, or sentence
 * punctuation is copy-shaped, not a class.
 */
export function isClassToken(token) {
  // Arbitrary values/variants ([...]) may carry uppercase hex,
  // CSS vars and calc() expressions; strip them before the
  // lowercase-token test. The important modifier may lead
  // (!flex), follow a variant (dark:!text-…) or trail (p-4!).
  const stripped = token.replace(/\[[^\]]*\]/g, "[]");
  return /^[!]?-?[a-z0-9][a-z0-9\-_/:.\[\]()%#,+!]*$/.test(stripped)
    || /^\[\](?::.*)?$/.test(stripped);
}
export function isClassNameCopyCandidate(text) {
  const tokens = text.replaceAll("{…}", " ").split(/\s+/).filter(Boolean);
  if (!tokens.length) return false;
  return tokens.some((token) => !isClassToken(token)
    && /[A-Za-z]/.test(token));
}

/** Class-list builder callees routed to the classname tier. */
const CLASS_BUILDER_IDENTS = new Set([
  "cn", "clsx", "classNames", "twMerge", "cva",
]);
/**
 * Generic-call callees whose string argument is a needle,
 * key, selector, event/type name or payload, never displayed
 * copy (round 51; see header). Matched on the final callee
 * name, bare or member, except the copy-payload set, which
 * is bare-only so announceCopy-style sinks still pin.
 */
const NON_COPY_CALL_METHODS = new Set([
  // string/array match needles, separators, transforms
  "includes", "startsWith", "endsWith", "indexOf", "lastIndexOf",
  "match", "matchAll", "search", "replace", "replaceAll",
  "split", "join", "padStart", "padEnd",
  // DOM query / construction / attribute & event names
  "querySelector", "querySelectorAll", "getElementById",
  "getElementsByClassName", "getElementsByTagName",
  "getElementsByTagNameNS", "getElementsByName",
  "createElement", "createElementNS", "closest", "matches",
  "getAttribute", "hasAttribute", "removeAttribute",
  "addEventListener", "removeEventListener", "execCommand",
  "setProperty", "removeProperty", "getPropertyValue",
  // storage keys, binary writers, locale formatters
  "getItem", "setItem", "removeItem", "writeString", "matchMedia",
  "toLocaleString", "toLocaleDateString", "toLocaleTimeString",
]);
/**
 * Round-55: Map/Headers/FormData key access, member calls only
 * (headers.get("Retry-After"), headers.set("Content-Type", …)
 * are header names, not copy). Bare set(…) is the zustand store
 * setter, whose nested { error: "…" } argument is copy and
 * pins in the nested tier, so these names must not exclude a
 * bare call.
 */
const MEMBER_KEY_METHODS = new Set(["get", "has", "set", "delete", "append"]);
const COPY_PAYLOAD_IDENTS = new Set([
  "copy", "handleCopy", "copyToClipboard",
]);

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
            // Round 48: static attribute values are copy
            // positions for the static tier (hint="…").
            if (sink === tokens) {
              regions.push({
                kind: "attr-static", name, value, pos: start,
                element, ancestorSkip,
              });
            }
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
    // Round 55 nested tier: stamp leaves recorded while the
    // parser is descended into an array/object argument, so
    // the caller can keep only those (direct arguments are
    // the call tier's).
    const nested = Boolean(opts.nestedProse && opts.nestedDepth > 0);
    if (branched && !opts.noBranch && isCopyCandidate(trimmed)) {
      records.push({ form: "branch", text: trimmed, pos: tokenPos, nested });
    } else if (!branched) {
      // Static records are speculative (a following || / ?? / as
      // upgrades them to branch); keepStatic marks slices the
      // round-48 static tier owns, proseStatic its prose rule.
      records.push({
        form: "static", text: trimmed, pos: tokenPos, nested,
        keepStatic: Boolean(opts.collectStatic),
        proseStatic: Boolean(opts.proseStatic),
      });
    }
  }
  function recordPattern(form, pattern, parts, tokenPos) {
    const trimmed = pattern.trim();
    if (!trimmed) return;
    const eligible = opts.proseOnly
      ? isProsePattern(trimmed)
      : isCopyPattern(trimmed, parts);
    if (eligible) {
      records.push({
        form, text: trimmed, pos: tokenPos,
        nested: Boolean(opts.nestedProse && opts.nestedDepth > 0),
      });
    }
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
    if (atPunct("[")) {
      // Round 55 nested tier: descend into array elements of a
      // generic call argument (foo(["Save changes"])); every
      // leaf form is recorded and stamped nested, the caller
      // keeps prose only.
      if (opts.nestedProse) {
        pos++; // [
        opts.nestedDepth++;
        while (pos < end && !atPunct("]")) {
          if (atPunct(",")) { pos++; continue; }
          parseConditional(false, false);
        }
        opts.nestedDepth--;
        if (atPunct("]")) pos++;
        return { kind: "opaque" };
      }
      // Round 48: plain string elements of an array literal in a
      // static-tier position are static copy (description:
      // ["…"]). Branch/template/concat elements stay unscanned
      // (filtered out below), and elements never upgrade to
      // branch via a following || — the array renders as-is.
      if (opts.collectStatic && !branched) {
        pos++; // [
        while (pos < end && !atPunct("]")) {
          if (atPunct(",")) { pos++; continue; }
          const mark = records.length;
          parseConditional(false, false);
          const kept = records.splice(mark)
            .filter((r) => r.form === "static")
            .map((r) => ({ ...r, noUpgrade: true }));
          records.push(...kept);
        }
        if (atPunct("]")) pos++;
      } else {
        skipBalanced("[", "]");
      }
      return { kind: "opaque" };
    }
    if (atPunct("{")) {
      // Round 55 nested tier: descend into object values of a
      // generic call argument (set({ error: "Failed to …" })).
      // Copy-prop values stay with the static tier, copy-array
      // props with its prose rule, className with the
      // classname tier — none of those record here, so no
      // literal is double-pinned. Method bodies are skipped
      // (their returns are the position/word tiers').
      if (!opts.nestedProse) {
        skipBalanced("{", "}");
        return { kind: "opaque" };
      }
      pos++; // {
      while (pos < end && !atPunct("}")) {
        if (atPunct(",")) { pos++; continue; }
        if (atPunct("...")) {
          pos++;
          parseConditional(false, false);
          continue;
        }
        // get/set/async modifiers precede the real key.
        const t0 = peek();
        if (t0?.type === "ident"
            && ["get", "set", "async"].includes(t0.value)
            && (tokens[pos + 1]?.type === "ident"
              || tokens[pos + 1]?.type === "string"
              || (tokens[pos + 1]?.type === "punct"
                && tokens[pos + 1].value === "["))) {
          pos++;
        }
        let keyName = null;
        const key = peek();
        if (key?.type === "ident" || key?.type === "string") {
          keyName = key.value;
          pos++;
        } else if (atPunct("[")) {
          skipBalanced("[", "]"); // computed key: no copy signal
        } else if (key?.type === "number") {
          pos++;
        } else {
          pos++; // defensive: always make progress
          continue;
        }
        if (atPunct("(")) { // method: skip params, type, body
          skipBalanced("(", ")");
          while (pos < end && !atPunct("{") && !atPunct(",") && !atPunct("}")) {
            if (atPunct("(")) skipBalanced("(", ")");
            else if (atPunct("[")) skipBalanced("[", "]");
            else pos++;
          }
          if (atPunct("{")) skipBalanced("{", "}");
          continue;
        }
        const owned = keyName !== null
          && (isStaticCopyProp(keyName) || COPY_ARRAY_PROPS.has(keyName)
            || keyName === "className");
        if (atPunct(":") || atPunct("=")) {
          pos++; // : value, or shorthand default { error = "…" }
          if (owned) {
            const mark = records.length;
            parseConditional(false, false);
            records.length = mark;
          } else {
            opts.nestedDepth++;
            parseConditional(false, false);
            opts.nestedDepth--;
          }
        }
        // Shorthand { error } records nothing.
      }
      if (atPunct("}")) pos++;
      return { kind: "opaque" };
    }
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
      if (records[k].form !== "static" || records[k].noUpgrade) continue;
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
  // allowComma=false inside array elements, where a top-level
  // comma separates elements instead of forming a comma expr.
  function parseConditional(branched, allowComma = true) {
    const mark = records.length;
    parseOr(branched);
    if (atPunct("?")) {
      records.length = mark; // test position is not copy
      pos++;
      parseConditional(true, allowComma);
      if (atPunct(":")) pos++;
      parseConditional(true, allowComma);
      return;
    }
    if (allowComma && atPunct(",")) { // comma expr renders its last operand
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
 * { branch: [{text,line}], template: [...], concat: [...],
 *   static: [...], imperative: [...], position: [...],
 *   consoleDev: [...], word: [...], call: [...],
 *   classname: [...], nested: [...] }
 * eligible literals in copy positions (see header; consoleDev
 * is the dev-only inventory, never gated). Exported for tests.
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
  // Parse a slice keeping only static-form records (round-48
  // positions where branch/template/concat stay unscanned, so
  // the round-47 form tiers keep their exact counts).
  const parseStaticSlice = (start, end, opts = {}) => {
    if (start >= end) return;
    const mark = records.length;
    parseExpression(tokens, start, end,
      { noBranch: false, proseOnly: false, collectStatic: true, ...opts },
      records);
    const kept = records.splice(mark).filter((r) => r.form === "static");
    records.push(...kept);
  };
  // Parse a slice as an imperative position: every leaf form
  // (static/branch/template/concat) pins in the imperative tier.
  // With html, static leaves split into text fragments first.
  const parseImperativeSlice = (start, end, { html = false } = {}) => {
    if (start >= end) return;
    const mark = records.length;
    parseExpression(tokens, start, end,
      { noBranch: false, proseOnly: false, collectStatic: true }, records);
    const kept = [];
    for (const r of records.splice(mark)) {
      if (r.form === "static" && html && r.text.includes("<")) {
        for (const fragment of r.text.split(/<[^>]*>/)) {
          const text = decodeEntities(fragment).trim();
          if (text) kept.push({ ...r, form: "imperative", text, staticOrigin: true });
        }
      } else {
        kept.push({ ...r, form: "imperative", staticOrigin: r.form === "static" });
      }
    }
    records.push(...kept);
  };
  // Parse a slice as a round-50 position (return / variable /
  // assignment / concise arrow): static/branch leaves pin under
  // isPositionCopyCandidate; template/concat patterns pin under
  // isPositionPatternCandidate only when allowPatterns (the
  // assignment/arrow positions no earlier tier scans), or when
  // copyNamedPatternOnly and the pattern is below the prose
  // rule the round-47 return/variable tiers already pin (so a
  // prose pattern is never double-pinned). Array elements
  // (noUpgrade) stay with the static tier / unscanned.
  const parsePositionSlice = (start, end, {
    targetName = null, allowPatterns = false, copyNamedPatternOnly = false,
  } = {}) => {
    if (start >= end) return;
    const mark = records.length;
    parseExpression(tokens, start, end,
      { noBranch: false, proseOnly: false, collectStatic: true }, records);
    const kept = [];
    for (const r of records.splice(mark)) {
      if (r.noUpgrade) continue;
      if (r.form === "static" || r.form === "branch") {
        if (isPositionCopyCandidate(r.text, targetName))
          kept.push({ ...r, form: "position" });
      } else if (allowPatterns
          && isPositionPatternCandidate(r.text, targetName)) {
        kept.push({ ...r, form: "position" });
      } else if (copyNamedPatternOnly && !isProsePattern(r.text)
          && isPositionPatternCandidate(r.text, targetName)) {
        kept.push({ ...r, form: "position" });
      }
    }
    records.push(...kept);
  };
  // Parse one console.* argument slice into the dev-only
  // inventory: every leaf form that looks like copy, never
  // gated (see header). Eligibility is plain isCopyCandidate —
  // log lines are prose, but they are not UI copy.
  const parseConsoleSlice = (start, end) => {
    if (start >= end) return;
    const mark = records.length;
    parseExpression(tokens, start, end,
      { noBranch: false, proseOnly: false, collectStatic: true }, records);
    const kept = [];
    for (const r of records.splice(mark)) {
      if (r.noUpgrade) continue;
      if ((r.form === "static" || r.form === "branch")
          && !isCopyCandidate(r.text)) continue;
      kept.push({ ...r, form: "consoleDev" });
    }
    records.push(...kept);
  };
  // Round 51: parse a slice of an arbitrary token array (the
  // main stream, or a template substitution's own array, where
  // calls/returns hide from the main anchors) into one of the
  // word/call/classname tiers. Every leaf form is considered;
  // the tier's eligibility function decides. With htmlSplit, a
  // static HTML leaf pins its text fragments instead of the
  // markup (document.write("<p>Connecting to …</p>")).
  const parseTierSlice = (toks, start, end, form, eligible,
    { htmlSplit = false, nestedProse = false } = {}) => {
    if (start >= end) return;
    const mark = records.length;
    parseExpression(toks, start, end,
      {
        noBranch: false, proseOnly: false, collectStatic: true,
        nestedProse, nestedDepth: 0,
      }, records);
    const kept = [];
    for (const r of records.splice(mark)) {
      if (r.noUpgrade && form !== "classname") continue;
      // Round 55 nested tier keeps only leaves the parser
      // stamped while descended into an array/object argument.
      if (nestedProse && !r.nested) continue;
      if (htmlSplit && r.form === "static" && r.text.includes("<")) {
        for (const fragment of r.text.split(/<[^>]*>/)) {
          const text = decodeEntities(fragment).trim();
          if (text && eligible(text)) kept.push({ ...r, form, text });
        }
      } else if (eligible(r.text)) {
        kept.push({ ...r, form });
      }
    }
    records.push(...kept);
  };
  const parseWordSlice = (toks, start, end) =>
    parseTierSlice(toks, start, end, "word",
      (text) => isSingleWordLabel(text));
  // Round 55: lowercase single-word leaves, only scanned
  // inside label/format helpers (scanLabelHelperAnchors).
  const parseLowerWordSlice = (toks, start, end) =>
    parseTierSlice(toks, start, end, "word",
      (text) => isLowerSingleWordLabel(text));
  // Round 55: a generic call argument also pins a capitalised
  // single-word label (setTsProgress("Connecting..."),
  // truncate("Unknown", …) — the round-55 audit's only two
  // such literals, both already core once header-name callees
  // are excluded). Lowercase single-word arguments stay
  // unscanned: 97 unique / 87 missing in the audit, dominated
  // by enum/key/format tokens (apikey, asc, en, error, …).
  const parseCallSlice = (toks, start, end) =>
    parseTierSlice(toks, start, end, "call",
      (text) => isCallCopyCandidate(text) || isSingleWordLabel(text),
      { htmlSplit: true });
  // Round 55 nested tier: prose leaves nested in array/object
  // generic call arguments, same eligibility as the call tier
  // minus the single-word extension (a nested single word
  // under a non-copy key is a value/enum, not a label).
  const parseNestedSlice = (toks, start, end) => {
    // Cheap pre-check: no array/object/template token, no
    // nested literal can exist in this argument.
    let possible = false;
    for (let m = start; m < end; m++) {
      const t = toks[m];
      if (t.type === "template"
          || (t.type === "punct" && (t.value === "{" || t.value === "["))) {
        possible = true;
        break;
      }
    }
    if (!possible) return;
    parseTierSlice(toks, start, end, "nested",
      (text) => isCallCopyCandidate(text),
      { htmlSplit: true, nestedProse: true });
  };
  const parseClassNameSlice = (toks, start, end) =>
    parseTierSlice(toks, start, end, "classname",
      (text) => isClassNameCopyCandidate(text));

  // JSX regions: children (template/concat only — branch strings
  // are the round-45 tier) and copy attributes (branch only for
  // non-tracked names — tracked branches are the round-46 tier;
  // static leaves of non-tracked names are the round-48 static
  // tier, tracked statics stay with check-i18n.mjs).
  for (const region of regions) {
    if (region.kind === "jsx-child") {
      if (region.element.excluded) continue;
      if (SKIP_TAGS.has(region.element.tag)) continue;
      parseSlice(region.start, region.end, { noBranch: true, proseOnly: false });
    } else if (region.kind === "attr-static"
        && (region.name === "className" || region.name === "class")) {
      // Round 51 classname tier: static class values pin only
      // a non-class token (see header); data-i18n-skip does not
      // exempt a misplaced label from the anomaly check.
      const text = decodeEntities(region.value).trim();
      if (text && isClassNameCopyCandidate(text)) {
        records.push({ form: "classname", text, pos: region.pos });
      }
    } else if (region.kind === "attr"
        && (region.name === "className" || region.name === "class")) {
      parseClassNameSlice(tokens, region.start, region.end);
    } else if (region.kind === "attr-static") {
      if (region.ancestorSkip || region.element.i18nSkip) continue;
      if (!isStaticCopyAttribute(region.name)) continue;
      if (TRANSLATABLE_ATTRIBUTES.has(region.name)) continue;
      const text = decodeEntities(region.value).trim();
      if (text) {
        records.push({
          form: "static", text, pos: region.pos,
          keepStatic: true, proseStatic: false,
        });
      }
    } else if (COPY_ATTRIBUTES.has(region.name)) {
      if (region.ancestorSkip || region.element.i18nSkip) continue;
      parseSlice(region.start, region.end, {
        noBranch: TRANSLATABLE_ATTRIBUTES.has(region.name),
        proseOnly: false,
        collectStatic: !TRANSLATABLE_ATTRIBUTES.has(region.name),
      });
    } else if (COPY_ARRAY_PROPS.has(region.name)) {
      if (region.ancestorSkip || region.element.i18nSkip) continue;
      parseStaticSlice(region.start, region.end, { proseStatic: true });
    } else if (isStaticCopyAttribute(region.name)) {
      if (region.ancestorSkip || region.element.i18nSkip) continue;
      parseStaticSlice(region.start, region.end);
    }
  }

  const isPunct = (k, v) => tokens[k]?.type === "punct" && tokens[k].value === v;
  const isIdent = (k, v) => tokens[k]?.type === "ident" && (v === undefined || tokens[k].value === v);

  // Round 50: console.* call spans. Position anchors inside a
  // console argument are dev-only (the string's only position
  // is the log call); earlier tiers' anchors are unaffected.
  const CONSOLE_METHODS = new Set([
    "log", "info", "warn", "error", "debug", "trace",
    "dir", "table", "group", "groupCollapsed", "assert",
  ]);
  const isConsoleCall = (k) =>
    isIdent(k, "console")
    && (isPunct(k + 1, ".") || isPunct(k + 1, "?."))
    && isIdent(k + 2) && CONSOLE_METHODS.has(tokens[k + 2].value)
    && isPunct(k + 3, "(")
    && (!isPunct(k - 1, ".") && !isPunct(k - 1, "?.")
      || isIdent(k - 2, "window") || isIdent(k - 2, "globalThis")
      || isIdent(k - 2, "self"));
  const consoleFlags = new Array(tokens.length).fill(false);
  for (let k = 0; k < tokens.length; k++) {
    if (!isConsoleCall(k)) continue;
    const end = sliceEnd(tokens, k + 4, new Set());
    for (let m = k + 1; m < end; m++) consoleFlags[m] = true;
  }
  const inConsole = (k) => Boolean(consoleFlags[k]);
  const POSITION_ASSIGN_OPS = new Set(["=", "+=", "||=", "??=", "&&="]);

  // Round 51 word tier: return / concise-arrow anchors over a
  // token array (main stream, then template substitutions).
  // Independent of the position anchors so the two baselines
  // stay disjoint: a capitalised single word is never prose
  // and a return/arrow has no copy-named target.
  const scanWordAnchors = (toks, skipAt = () => false) => {
    for (let k = 0; k < toks.length; k++) {
      const t = toks[k];
      if (!skipAt(k) && t.type === "ident" && t.value === "return"
          && !(toks[k - 1]?.type === "punct"
            && (toks[k - 1].value === "." || toks[k - 1].value === "?."))) {
        parseWordSlice(toks, k + 1, sliceEnd(toks, k + 1, new Set([";"])));
      } else if (!skipAt(k) && t.type === "punct" && t.value === "=>"
          && !(toks[k + 1]?.type === "punct" && toks[k + 1].value === "{")) {
        parseWordSlice(toks, k + 1,
          sliceEnd(toks, k + 1, new Set([",", ";"])));
      }
      if (t.type === "template") {
        for (const sub of t.subs) {
          scanWordAnchors(sub, skipAt(k) ? () => true : undefined);
        }
      }
    }
  };
  scanWordAnchors(tokens, inConsole);

  // Round 55 word tier, lowercase half: return/concise-arrow
  // leaves inside label/format helpers only (isLabelHelperName
  // — the name proves the value renders as copy; see the
  // eligibility comment). Helper shapes: function name(…) {},
  // name = (…) => …, name: (…) => …, name(…) {} methods,
  // async/function-expression variants, optional type
  // annotations. Returns of functions nested inside a helper
  // body scan too (flat token walk, like the other anchors);
  // a lowercase enum return from a non-helper stays unscanned.
  const scanLabelHelperAnchors = (toks, skipAt = () => false) => {
    const punctAt = (k, v) =>
      toks[k]?.type === "punct" && toks[k].value === v;
    const identAt = (k, v) =>
      toks[k]?.type === "ident" && (v === undefined || toks[k].value === v);
    // Index of the } matching the { just before start, or of
    // the ) matching the ( just before start (sliceEnd shape).
    const matchClose = (start) => sliceEnd(toks, start, new Set());
    // Body brace after a parameter list / return-type
    // annotation: the first depth-0 {, unless it is an object
    // return type immediately followed by the real body {.
    const findBodyBrace = (from) => {
      let depth = 0;
      for (let m = from; m < toks.length; m++) {
        const t = toks[m];
        if (t.type !== "punct") continue;
        if (t.value === "(" || t.value === "[") depth++;
        else if (t.value === ")" || t.value === "]") {
          if (depth === 0) return -1;
          depth--;
        } else if (t.value === "{" && depth === 0) {
          const close = matchClose(m + 1);
          return punctAt(close + 1, "{") ? close + 1 : m;
        } else if (depth === 0
            && (t.value === ";" || t.value === "," || t.value === "}")) {
          return -1;
        }
      }
      return -1;
    };
    const scanLowerReturns = (start, end) => {
      for (let m = start; m < end; m++) {
        const t = toks[m];
        if (t.type === "template") {
          for (const sub of t.subs) scanLowerReturnsInSub(sub);
          continue;
        }
        if (identAt(m, "return") && !punctAt(m - 1, ".")
            && !punctAt(m - 1, "?.")) {
          parseLowerWordSlice(toks, m + 1,
            Math.min(sliceEnd(toks, m + 1, new Set([";"])), end));
        }
      }
    };
    const scanLowerReturnsInSub = (sub) => {
      for (let m = 0; m < sub.length; m++) {
        const t = sub[m];
        if (t.type === "template") {
          for (const inner of t.subs) scanLowerReturnsInSub(inner);
        } else if (identAt2(sub, m, "return")) {
          parseLowerWordSlice(sub, m + 1,
            sliceEnd(sub, m + 1, new Set([";"])));
        } else if (t.type === "punct" && t.value === "=>"
            && !(sub[m + 1]?.type === "punct" && sub[m + 1].value === "{")) {
          parseLowerWordSlice(sub, m + 1,
            sliceEnd(sub, m + 1, new Set([",", ";"])));
        }
      }
    };
    const identAt2 = (arr, k, v) =>
      arr[k]?.type === "ident" && arr[k].value === v
      && !(arr[k - 1]?.type === "punct"
        && (arr[k - 1].value === "." || arr[k - 1].value === "?."));
    // Scan a helper body starting at index start: a { block
    // (its return leaves) or a concise arrow expression.
    const scanBody = (start) => {
      if (start < 0 || start >= toks.length) return;
      if (punctAt(start, "{")) {
        scanLowerReturns(start + 1, matchClose(start + 1));
      } else {
        parseLowerWordSlice(toks, start,
          sliceEnd(toks, start, new Set([",", ";"])));
      }
    };
    // Body index for an arrow/function RHS starting at start
    // (after = or :), or -1 when the RHS is neither.
    const rhsBody = (start) => {
      let m = start;
      if (identAt(m, "async")) m++;
      if (identAt(m, "function")) {
        m++;
        if (identAt(m)) m++; // optional function name
        if (punctAt(m, "<")) { // type parameters
          let depth = 0;
          while (m < toks.length) {
            const t = toks[m++];
            if (t.type !== "punct") continue;
            if (t.value === "<" || t.value === "<<") depth += t.value.length;
            else if (/^>+$/.test(t.value)) {
              depth -= t.value.length;
              if (depth <= 0) break;
            }
          }
        }
        if (!punctAt(m, "(")) return -1;
        return findBodyBrace(matchClose(m + 1) + 1);
      }
      if (punctAt(m, "(")) {
        const afterParams = matchClose(m + 1) + 1;
        // Optional return-type annotation, then =>.
        let depth = 0;
        for (let n = afterParams; n < toks.length; n++) {
          const t = toks[n];
          if (t.type !== "punct") continue;
          if (t.value === "(" || t.value === "[" || t.value === "{") depth++;
          else if (t.value === ")" || t.value === "]" || t.value === "}") {
            if (depth === 0) return -1;
            depth--;
          } else if (t.value === "=>" && depth === 0) return n + 1;
          else if (depth === 0 && (t.value === ";" || t.value === ",")) {
            return -1;
          }
        }
        return -1;
      }
      if (identAt(m) && punctAt(m + 1, "=>")) return m + 2;
      return -1;
    };
    for (let k = 0; k < toks.length; k++) {
      const t = toks[k];
      if (t.type === "template") {
        for (const sub of t.subs) {
          scanLabelHelperAnchors(sub, skipAt(k) ? () => true : undefined);
        }
        continue;
      }
      if (t.type !== "ident" || skipAt(k) || !isLabelHelperName(t.value)) {
        continue;
      }
      if (identAt(k - 1, "function")) {
        // function name(…) [: type] { … }
        let m = k + 1;
        if (punctAt(m, "<")) {
          let depth = 0;
          while (m < toks.length) {
            const u = toks[m++];
            if (u.type !== "punct") continue;
            if (u.value === "<" || u.value === "<<") depth += u.value.length;
            else if (/^>+$/.test(u.value)) {
              depth -= u.value.length;
              if (depth <= 0) break;
            }
          }
        }
        if (punctAt(m, "(")) scanBody(findBodyBrace(matchClose(m + 1) + 1));
      } else if (punctAt(k + 1, "=")) {
        scanBody(rhsBody(k + 2));
      } else if (punctAt(k + 1, ":")
          && (identAt(k - 1, "const") || identAt(k - 1, "let")
            || identAt(k - 1, "var"))) {
        // Typed declaration: const getLabel: () => string =
        // () => "queued". Find the depth-0 = before , / ;
        // (the annotation itself may contain => and string
        // literal types, which must not pin) and scan its RHS.
        let depth = 0;
        for (let m = k + 2; m < toks.length; m++) {
          const u = toks[m];
          if (u.type !== "punct") continue;
          if (u.value === "(" || u.value === "[" || u.value === "{") depth++;
          else if (u.value === ")" || u.value === "]" || u.value === "}") {
            if (depth === 0) break;
            depth--;
          } else if (depth === 0 && u.value === "=") {
            scanBody(rhsBody(m + 1));
            break;
          } else if (depth === 0 && (u.value === "," || u.value === ";")) {
            break;
          }
        }
      } else if (punctAt(k + 1, ":")
          && (punctAt(k - 1, "{") || punctAt(k - 1, ","))) {
        // Object prop: { getLabel: () => "queued" }. The
        // predecessor check keeps ternaries/labels out.
        scanBody(rhsBody(k + 2));
      } else if (punctAt(k + 1, "(")
          && (k === 0 || punctAt(k - 1, "{") || punctAt(k - 1, ",")
            || punctAt(k - 1, ";") || punctAt(k - 1, "}")
            || (identAt(k - 1)
              && ["public", "private", "protected", "static", "async",
                "get", "set", "readonly", "override", "abstract"]
                .includes(toks[k - 1].value)))) {
        // Method definition; the predecessor check keeps call
        // sites (if (formatDate(x)) { … }) out.
        scanBody(findBodyBrace(matchClose(k + 2) + 1));
      }
    }
  };
  scanLabelHelperAnchors(tokens, inConsole);

  // Round 51 call/classname tiers: every call-shaped '(' in a
  // token array (main stream, then template substitutions,
  // where describeFailure/backendErrorMessage calls hide).
  // The callee chain is recovered by walking back over
  // .ident / ?.ident; element-access callees take their name
  // from a string key, call-result callees are unnamed. Owned
  // sinks and non-copy callees are excluded (see header);
  // class builders and classList.* route to classname.
  const CALL_KEYWORDS = new Set([
    "if", "for", "while", "switch", "catch", "with", "function",
    "return", "typeof", "void", "delete", "else", "do", "case",
    "in", "of", "instanceof", "yield", "await", "throw", "new",
    "class", "extends", "const", "let", "var",
  ]);
  const scanCallAnchors = (toks, skipAt = () => false) => {
    const punctAt = (k, v) =>
      toks[k]?.type === "punct" && toks[k].value === v;
    const identAt = (k, v) =>
      toks[k]?.type === "ident" && (v === undefined || toks[k].value === v);
    for (let k = 0; k < toks.length; k++) {
      const t = toks[k];
      if (t.type === "template") {
        // Tagged template: foo`Save changes here` is a call
        // argument; a bare/returned/awaited template is not.
        if (!skipAt(k) && identAt(k - 1)
            && !CALL_KEYWORDS.has(toks[k - 1].value)) {
          const name = toks[k - 1].value;
          if (CLASS_BUILDER_IDENTS.has(name)) {
            parseClassNameSlice(toks, k, k + 1);
          } else if (!NON_COPY_CALL_METHODS.has(name)
              && !COPY_PAYLOAD_IDENTS.has(name)
              && !SINK_IDENTS.has(name) && name !== "prompt") {
            parseCallSlice(toks, k, k + 1);
          }
        }
        for (const sub of t.subs) {
          scanCallAnchors(sub, skipAt(k) ? () => true : undefined);
        }
        continue;
      }
      if (!punctAt(k, "(") || skipAt(k)) continue;
      // Recover the callee chain ending just before '('.
      let chain = null;
      let calleeStart = k;
      if (identAt(k - 1)) {
        chain = [toks[k - 1].value];
        calleeStart = k - 1;
        while ((punctAt(calleeStart - 1, ".")
            || punctAt(calleeStart - 1, "?."))
            && identAt(calleeStart - 2)) {
          chain.unshift(toks[calleeStart - 2].value);
          calleeStart -= 2;
        }
      } else if (punctAt(k - 1, "?.") && identAt(k - 2)) {
        chain = [toks[k - 2].value];
        calleeStart = k - 2;
        while ((punctAt(calleeStart - 1, ".")
            || punctAt(calleeStart - 1, "?."))
            && identAt(calleeStart - 2)) {
          chain.unshift(toks[calleeStart - 2].value);
          calleeStart -= 2;
        }
      } else if (punctAt(k - 1, "]")) {
        chain = toks[k - 2]?.type === "string" && punctAt(k - 3, "[")
          ? [toks[k - 2].value] : [];
        calleeStart = k - 1;
      } else if (punctAt(k - 1, ")") || toks[k - 1]?.type === "template") {
        chain = []; // call-result / IIFE callee: unnamed
        calleeStart = k - 1;
      } else {
        continue; // grouping, condition, parameter list, …
      }
      const name = chain[chain.length - 1];
      if (name !== undefined && CALL_KEYWORDS.has(name)) continue;
      // Method/function declaration: a body brace (possibly
      // after a return-type annotation) follows the parameter
      // list. Mixin calls (class X extends Bar(…)) are calls.
      const close = sliceEnd(toks, k + 1, new Set());
      let after = close + 1;
      if (punctAt(after, ":")) {
        let depth = 0;
        after++;
        while (after < toks.length) {
          const u = toks[after];
          if (u.type === "punct") {
            if (u.value === "(" || u.value === "[" || u.value === "{") {
              if (u.value === "{" && depth === 0) break;
              depth++;
            } else if (u.value === ")" || u.value === "]"
                || u.value === "}") {
              if (depth === 0) break;
              depth--;
            } else if (depth === 0
                && (u.value === ";" || u.value === "=")) break;
          }
          after++;
        }
      }
      if (punctAt(after, "{") && !identAt(calleeStart - 1, "extends")
          && !identAt(calleeStart - 1, "new")) continue;
      // Route or exclude by callee (see header).
      const bare = chain.length === 1;
      const isClassCall = (name !== undefined
          && CLASS_BUILDER_IDENTS.has(name))
        || (chain.includes("classList")
          && ["add", "remove", "toggle", "replace", "contains"]
            .includes(name));
      if (!isClassCall) {
        if (chain[0] === "console"
            || (["window", "globalThis", "self"].includes(chain[0])
              && chain[1] === "console")) continue;
        if (bare && (SINK_IDENTS.has(name) || name === "prompt"
            || SINK_SETTER.test(name)
            || COPY_PAYLOAD_IDENTS.has(name))) continue;
        if (chain.length === 2 && chain[0] === "notify"
            && NOTIFY_METHODS.has(name)) continue;
        if (chain.length === 2 && chain[0] === "window"
            && ["alert", "confirm", "prompt"].includes(name)) continue;
        if (name === "push" || name === "insertAdjacentHTML"
            || name === "setAttribute") continue;
        if (name !== undefined && NON_COPY_CALL_METHODS.has(name)) continue;
        // Round 55: headers.get/set, params.delete, fd.append
        // key access (member only; bare set is zustand).
        if (!bare && name !== undefined && MEMBER_KEY_METHODS.has(name)) continue;
        if (name === "writeText") continue; // clipboard payload
        if (bare && name === "RegExp") continue;
        if (chain[0] === "Intl") continue;
        // Thrown Error constructors are the imperative tier's;
        // a non-thrown new Error("…") pins here.
        if (bare && ERROR_CONSTRUCTORS.has(name)
            && identAt(calleeStart - 1, "new")
            && identAt(calleeStart - 2, "throw")) continue;
      }
      let argStart = k + 1;
      for (;;) {
        const argEnd = sliceEnd(toks, argStart, new Set([","]));
        if (isClassCall) {
          parseClassNameSlice(toks, argStart, argEnd);
        } else {
          parseCallSlice(toks, argStart, argEnd);
          // Round 55 nested tier: prose inside array/object
          // arguments of the same generic call.
          parseNestedSlice(toks, argStart, argEnd);
        }
        if (!punctAt(argEnd, ",")) break;
        argStart = argEnd + 1;
      }
    }
  };
  scanCallAnchors(tokens, inConsole);

  for (let k = 0; k < tokens.length; k++) {
    const t = tokens[k];

    // Quoted copy object key: { "label": "Save" } escapes the
    // round-43 regex tier; static form only (round 48). The
    // {/ , predecessor keeps ternary branches ("desc" : "asc")
    // from looking like keys.
    if (t.type === "string" && isStaticCopyProp(t.value)
        && isPunct(k + 1, ":")
        && (isPunct(k - 1, "{") || isPunct(k - 1, ","))) {
      parseStaticSlice(k + 2, sliceEnd(tokens, k + 2, new Set([",", ";"])));
      continue;
    }
    // Quoted className object key (round 51 classname tier).
    if (t.type === "string" && t.value === "className"
        && isPunct(k + 1, ":")
        && (isPunct(k - 1, "{") || isPunct(k - 1, ","))) {
      parseClassNameSlice(tokens, k + 2,
        sliceEnd(tokens, k + 2, new Set([",", ";"])));
      continue;
    }
    // Element-access assignment: obj["label"] = "Save" (round 50).
    if (t.type === "string" && isPunct(k - 1, "[") && isPunct(k + 1, "]")
        && tokens[k + 2]?.type === "punct"
        && POSITION_ASSIGN_OPS.has(tokens[k + 2].value)
        && !inConsole(k)) {
      parsePositionSlice(k + 3, sliceEnd(tokens, k + 3, new Set([",", ";"])),
        { targetName: t.value, allowPatterns: true });
      // Round 55: obj["className"] = "flex Brandnew" is a
      // class position held in a plain assignment.
      if (isClassNamedTarget(t.value)) {
        parseClassNameSlice(tokens, k + 3,
          sliceEnd(tokens, k + 3, new Set([",", ";"])));
      }
      continue;
    }
    // Concise arrow body is a return position (round 50):
    // () => "View pricing", () => cond ? "Save changes" : "…".
    // Block bodies are covered by their return statements.
    if (isPunct(k, "=>") && !isPunct(k + 1, "{") && !inConsole(k)) {
      parsePositionSlice(k + 1, sliceEnd(tokens, k + 1, new Set([",", ";"])),
        { allowPatterns: true });
      continue;
    }
    // Computed assignment target: arr[0] = "Prose copy here".
    if (isPunct(k, "]") && tokens[k + 1]?.type === "punct"
        && POSITION_ASSIGN_OPS.has(tokens[k + 1].value)
        && !inConsole(k)) {
      parsePositionSlice(k + 2, sliceEnd(tokens, k + 2, new Set([",", ";"])),
        { allowPatterns: true });
      continue;
    }
    if (t.type !== "ident") continue;

    // console.* (round 50): dev-only inventory, never gated.
    // Each argument is parsed separately (a comma expression
    // would otherwise keep only the last argument's leaves).
    if (isConsoleCall(k)) {
      let argStart = k + 4;
      for (;;) {
        const argEnd = sliceEnd(tokens, argStart, new Set([","]));
        parseConsoleSlice(argStart, argEnd);
        if (!isPunct(argEnd, ",")) break;
        argStart = argEnd + 1;
      }
      continue;
    }

    // className object prop (round 51 classname tier):
    // { className: `flex ${x}` } pins only a non-class token.
    if (t.value === "className" && isPunct(k + 1, ":")
        && !isPunct(k - 1, ".") && !isPunct(k - 1, "?.")
        && !isPunct(k - 1, "?")) {
      parseClassNameSlice(tokens, k + 2,
        sliceEnd(tokens, k + 2, new Set([",", ";"])));
      continue;
    }
    // Copy-bearing object prop: { label: cond ? "Save" : "Cancel" }
    // Static leaves pin in the static tier, except label:/title:
    // statics, which check-i18n.mjs already requires in core.
    if (COPY_OBJECT_PROPS.has(t.value) && isPunct(k + 1, ":")
        && !isPunct(k - 1, ".") && !isPunct(k - 1, "?.") && !isPunct(k - 1, "?")) {
      parseSlice(k + 2, sliceEnd(tokens, k + 2, new Set([",", ";"])),
        {
          noBranch: false, proseOnly: false,
          collectStatic: t.value !== "label" && t.value !== "title",
        });
      continue;
    }
    // Extended copy prop (desc:, inputLabel:, …) and copy-array
    // prop (notes: […], prose rule): static form only (round 48).
    if (isPunct(k + 1, ":")
        && !isPunct(k - 1, ".") && !isPunct(k - 1, "?.") && !isPunct(k - 1, "?")
        && (isStaticCopyProp(t.value) || COPY_ARRAY_PROPS.has(t.value))) {
      parseStaticSlice(k + 2, sliceEnd(tokens, k + 2, new Set([",", ";"])),
        { proseStatic: COPY_ARRAY_PROPS.has(t.value) && !isStaticCopyProp(t.value) });
      continue;
    }

    // UI-sink call: notify.error(…), setError(…), alert(…), …
    // Static leaves pin in the static tier, except translate(…),
    // whose statics check-i18n.mjs already requires in core.
    if (t.value === "notify" && isPunct(k + 1, ".")
        && isIdent(k + 2) && NOTIFY_METHODS.has(tokens[k + 2].value)
        && isPunct(k + 3, "(")) {
      parseSlice(k + 4, sliceEnd(tokens, k + 4, new Set([","])),
        { noBranch: false, proseOnly: false, collectStatic: true });
      continue;
    }
    if ((SINK_IDENTS.has(t.value) || SINK_SETTER.test(t.value))
        && isPunct(k + 1, "(") && !isPunct(k - 1, ".")) {
      parseSlice(k + 2, sliceEnd(tokens, k + 2, new Set([","])),
        {
          noBranch: false, proseOnly: false,
          collectStatic: t.value !== "translate",
        });
      continue;
    }

    // Imperative sinks (round 48): prompt(…), window.alert /
    // confirm / prompt (bare alert/confirm are round-47 sinks).
    if (t.value === "prompt" && isPunct(k + 1, "(") && !isPunct(k - 1, ".")) {
      parseImperativeSlice(k + 2, sliceEnd(tokens, k + 2, new Set([","])));
      continue;
    }
    if (t.value === "window" && isPunct(k + 1, ".")
        && isIdent(k + 2)
        && ["alert", "confirm", "prompt"].includes(tokens[k + 2].value)
        && isPunct(k + 3, "(")) {
      parseImperativeSlice(k + 4, sliceEnd(tokens, k + 4, new Set([","])));
      continue;
    }

    // throw new Error(…) / throw "…" (round 48 imperative tier).
    if (t.value === "throw" && !isPunct(k - 1, ".")) {
      if (isIdent(k + 1, "new") && isIdent(k + 2)
          && ERROR_CONSTRUCTORS.has(tokens[k + 2].value)
          && isPunct(k + 3, "(")) {
        parseImperativeSlice(k + 4, sliceEnd(tokens, k + 4, new Set([","])));
      } else {
        parseImperativeSlice(k + 1, sliceEnd(tokens, k + 1, new Set([";"])));
      }
      continue;
    }

    // Member imperative positions (round 48): .push(…),
    // .textContent/.innerText/.innerHTML = …, document.title = …,
    // insertAdjacentHTML(pos, …), setAttribute("aria-label", …).
    if (isPunct(k - 1, ".") || isPunct(k - 1, "?.")) {
      if (t.value === "push" && isPunct(k + 1, "(")) {
        parseImperativeSlice(k + 2, sliceEnd(tokens, k + 2, new Set([","])));
        continue;
      }
      if (DOM_TEXT_SINKS.has(t.value)
          && (isPunct(k + 1, "=") || isPunct(k + 1, "+="))) {
        parseImperativeSlice(k + 2, sliceEnd(tokens, k + 2, new Set([";", ","])),
          { html: t.value === "innerHTML" });
        continue;
      }
      if (t.value === "title" && isIdent(k - 2, "document")
          && (isPunct(k + 1, "=") || isPunct(k + 1, "+="))) {
        parseImperativeSlice(k + 2, sliceEnd(tokens, k + 2, new Set([";", ","])));
        continue;
      }
      if (t.value === "insertAdjacentHTML" && isPunct(k + 1, "(")) {
        const arg2 = sliceEnd(tokens, k + 2, new Set([","])) + 1;
        parseImperativeSlice(arg2, sliceEnd(tokens, arg2, new Set([","])),
          { html: true });
        continue;
      }
      if (t.value === "setAttribute" && isPunct(k + 1, "(")
          && tokens[k + 2]?.type === "string"
          && SET_ATTRIBUTE_COPY.has(tokens[k + 2].value)
          && isPunct(k + 3, ",")) {
        parseImperativeSlice(k + 4, sliceEnd(tokens, k + 4, new Set([","])));
        continue;
      }
    }

    // Generic assignment (round 50): label = "Save",
    // state.errorMessage = cond ? "…" : "…", msg += "…",
    // label ||= "Default label". Also covers parameter /
    // destructuring defaults, class fields and enum members,
    // which share the ident = expr shape. DOM text-sink and
    // document.title assignments continued above (imperative
    // tier); type aliases / import-equals are not assignments.
    if (tokens[k + 1]?.type === "punct"
        && POSITION_ASSIGN_OPS.has(tokens[k + 1].value)
        && !isIdent(k - 1, "type") && !isIdent(k - 1, "import")
        && !KEYWORDS_BEFORE_EXPR.has(t.value)
        && !["const", "let", "var", "function", "class"].includes(t.value)
        && !inConsole(k)) {
      parsePositionSlice(k + 2, sliceEnd(tokens, k + 2, new Set([",", ";"])),
        { targetName: t.value, allowPatterns: true });
      // Round 55: class strings held in plain variables /
      // assignments (const cls = …, el.className = …,
      // parameter/destructuring defaults) are class positions;
      // only a non-class token pins, like className attributes.
      if (isClassNamedTarget(t.value)) {
        parseClassNameSlice(tokens, k + 2,
          sliceEnd(tokens, k + 2, new Set([",", ";"])));
      }
      continue;
    }

    // Return statement: prose template/concat (round 47) plus
    // prose static/branch leaves (round 50 position tier).
    if (t.value === "return" && !isPunct(k - 1, ".")) {
      const end = sliceEnd(tokens, k + 1, new Set([";"]));
      parseSlice(k + 1, end, { noBranch: true, proseOnly: true });
      if (!inConsole(k)) parsePositionSlice(k + 1, end);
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
        // Round 50: scalar variable static/branch leaves (prose
        // or copy-named), plus copy-named template/concat below
        // the prose rule. Later declarators and destructuring
        // defaults reach the position tier via the assignment
        // anchor above.
        if (!inConsole(k)) {
          parsePositionSlice(eq + 1,
            sliceEnd(tokens, eq + 1, new Set([",", ";"])),
            { targetName: tokens[k + 1].value, copyNamedPatternOnly: true });
        }
        // Round 55: typed class-named declaration (const cls:
        // string = "flex Brandnew") — the untyped form reaches
        // the classname tier via the assignment anchor above.
        if (isClassNamedTarget(tokens[k + 1].value)) {
          parseClassNameSlice(tokens, eq + 1,
            sliceEnd(tokens, eq + 1, new Set([",", ";"])));
        }
        // Copy-named array variable (round 48): prose string
        // elements pin in the static tier.
        if (COPY_ARRAY_VAR.test(tokens[k + 1].value)) {
          parseStaticSlice(eq + 1,
            sliceEnd(tokens, eq + 1, new Set([",", ";"])),
            { proseStatic: true });
        }
      }
    }
  }

  const out = {
    branch: [], template: [], concat: [], static: [], imperative: [],
    position: [], consoleDev: [], word: [], call: [], classname: [],
    nested: [],
  };
  // Position/console anchors overlap by design (a declarator is
  // also an assignment shape; chained assignments share a leaf),
  // as do the round-51 anchors (a return inside a concise
  // arrow, a call inside a className template substitution),
  // so those lists dedupe by text+line.
  const seenPosition = new Set();
  for (const record of records) {
    if (record.form === "static") {
      if (!record.keepStatic) continue;
      if (!isStaticCopyCandidate(record.text)) continue;
      if (record.proseStatic && !isProsePattern(record.text)) continue;
    }
    if (record.form === "imperative" && record.staticOrigin
        && !isStaticCopyCandidate(record.text)) continue;
    const entry = { text: record.text, line: lineAt(record.pos) };
    if (["position", "consoleDev", "word", "call", "classname", "nested"]
        .includes(record.form)) {
      const key = `${record.form}\0${entry.line}\0${entry.text}`;
      if (seenPosition.has(key)) continue;
      seenPosition.add(key);
    }
    out[record.form].push(entry);
  }
  return out;
}

function walkAstro(dir, out = []) {
  for (const entry of readdirSync(dir)) {
    const p = path.join(dir, entry);
    if (statSync(p).isDirectory()) walkAstro(p, out);
    else if (entry.endsWith(".astro")) out.push(p);
  }
  return out;
}

/**
 * Round 55: .astro frontmatter is plain TS, so the tiers
 * check-astro-text.mjs deliberately does not run over it
 * (word/call/classname — its frontmatter allowlist covers
 * branch/template/concat/static/imperative/position, and
 * consoleDev is dev-only) plus the new nested tier scan the
 * frontmatter code here instead, with the same zero ceilings.
 * No double-pin: the Astro guard's residual baseline never
 * contains these forms. Round-55 audit: 0 eligible frontmatter
 * literals in all four tiers across the 32 .astro files.
 * Extraction mirrors check-astro-text.mjs's frontmatterRange.
 */
const FRONTMATTER_TIERS = new Set(["word", "call", "classname", "nested"]);
function frontmatterCode(src) {
  const open = /^\uFEFF?---[^\S\n]*\r?\n/.exec(src);
  if (!open) return null;
  const start = open[0].length;
  const close = /\r?\n---[^\S\n]*(\r?\n|$)/.exec(src.slice(start));
  const code = close ? src.slice(start, start + close.index) : src.slice(start);
  const baseLine = src.slice(0, start).split("\n").length;
  return { code, baseLine };
}

function tierLiterals(srcDir, form) {
  const found = new Map();
  for (const file of walkSrc(srcDir).sort()) {
    const src = readFileSync(file, "utf8");
    for (const { text, line } of scanResidualSource(src)[form]) {
      if (!found.has(text)) found.set(text, `${path.relative(srcDir, file)}:${line}`);
    }
  }
  if (FRONTMATTER_TIERS.has(form)) {
    for (const file of walkAstro(srcDir).sort()) {
      const fm = frontmatterCode(readFileSync(file, "utf8"));
      if (!fm) continue;
      for (const { text, line } of scanResidualSource(fm.code)[form]) {
        if (!found.has(text)) {
          found.set(text,
            `${path.relative(srcDir, file)}:${fm.baseLine + line - 1}`);
        }
      }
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
export function residualStaticLiterals(srcDir) {
  return tierLiterals(srcDir, "static");
}
export function residualImperativeLiterals(srcDir) {
  return tierLiterals(srcDir, "imperative");
}
export function residualPositionLiterals(srcDir) {
  return tierLiterals(srcDir, "position");
}
export function residualWordLiterals(srcDir) {
  return tierLiterals(srcDir, "word");
}
export function residualCallLiterals(srcDir) {
  return tierLiterals(srcDir, "call");
}
export function residualClassNameLiterals(srcDir) {
  return tierLiterals(srcDir, "classname");
}
export function residualNestedLiterals(srcDir) {
  return tierLiterals(srcDir, "nested");
}
/** Dev-only console.* inventory (round 50): counted, never gated. */
export function consoleDevLiterals(srcDir = path.join(WEB_ROOT, "src")) {
  return tierLiterals(srcDir, "consoleDev");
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
/** Static expanded-position residual guard (round 48). See header. */
export const checkResidualStatic = makeCheck(
  "static", "i18n-residual-static-baseline.json",
  RESIDUAL_STATIC_BASELINE_MAX, "residual static string",
);
/** Imperative-position residual guard (round 48). See header. */
export const checkResidualImperative = makeCheck(
  "imperative", "i18n-residual-imperative-baseline.json",
  RESIDUAL_IMPERATIVE_BASELINE_MAX, "residual imperative string",
);
/** Return/variable/assignment/arrow residual guard (round 50). */
export const checkResidualPosition = makeCheck(
  "position", "i18n-residual-position-baseline.json",
  RESIDUAL_POSITION_BASELINE_MAX, "residual position string",
);
/** Single-word return/arrow residual guard (round 51). */
export const checkResidualWord = makeCheck(
  "word", "i18n-residual-word-baseline.json",
  RESIDUAL_WORD_BASELINE_MAX, "residual single-word string",
);
/** Generic call-argument residual guard (round 51). */
export const checkResidualCall = makeCheck(
  "call", "i18n-residual-call-baseline.json",
  RESIDUAL_CALL_BASELINE_MAX, "residual call-argument string",
);
/** className-template residual guard (round 51). */
export const checkResidualClassName = makeCheck(
  "classname", "i18n-residual-classname-baseline.json",
  RESIDUAL_CLASSNAME_BASELINE_MAX, "residual className string",
);
/** Nested generic-call array/object residual guard (round 55). */
export const checkResidualNested = makeCheck(
  "nested", "i18n-residual-nested-baseline.json",
  RESIDUAL_NESTED_BASELINE_MAX, "residual nested string",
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
    {
      label: "residual-static",
      noun: "eligible residual static string literals",
      baselineFile: "i18n-residual-static-baseline.json",
      newMissingPrefix: "residual static string ",
      ...checkResidualStatic(),
    },
    {
      label: "residual-imperative",
      noun: "eligible residual imperative string literals",
      baselineFile: "i18n-residual-imperative-baseline.json",
      newMissingPrefix: "residual imperative string ",
      ...checkResidualImperative(),
    },
    {
      label: "residual-position",
      noun: "eligible residual position string literals",
      baselineFile: "i18n-residual-position-baseline.json",
      newMissingPrefix: "residual position string ",
      ...checkResidualPosition(),
    },
    {
      label: "residual-word",
      noun: "eligible residual single-word return/arrow literals",
      baselineFile: "i18n-residual-word-baseline.json",
      newMissingPrefix: "residual single-word string ",
      ...checkResidualWord(),
    },
    {
      label: "residual-call",
      noun: "eligible residual generic call-argument literals",
      baselineFile: "i18n-residual-call-baseline.json",
      newMissingPrefix: "residual call-argument string ",
      ...checkResidualCall(),
    },
    {
      label: "residual-classname",
      noun: "eligible residual className literals",
      baselineFile: "i18n-residual-classname-baseline.json",
      newMissingPrefix: "residual className string ",
      ...checkResidualClassName(),
    },
    {
      label: "residual-nested",
      noun: "eligible residual nested call-argument literals",
      baselineFile: "i18n-residual-nested-baseline.json",
      newMissingPrefix: "residual nested string ",
      ...checkResidualNested(),
    },
  ];
  for (const { label, noun, stats } of tiers) {
    console.log(
      `${label}: ${stats.literals} ${noun}, ${stats.inCore} in core, ` +
        `${stats.missing} missing (baseline ${stats.baseline}/${stats.baselineMax})`,
    );
  }
  console.log(
    `residual-console: ${consoleDevLiterals().size} eligible dev-only ` +
      "console string literals/patterns, excluded from i18n baselines " +
      "(not user-visible; see header)",
  );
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
  console.log("\ncheck-i18n-residual OK: no new hardcoded branch/template/concat/static/imperative/position/word/call/className/nested copy; baseline ratchets unchanged.");
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
