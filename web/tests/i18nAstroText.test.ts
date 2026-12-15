/**
 * Astro template text-node i18n guard (round 45): raw text in
 * .astro templates was the last unscanned literal tier —
 * check-i18n.mjs covers explicit translate() literals, static
 * attribute literals (round 42, .astro included) and label:/title:
 * object-prop literals (round 43), and check-jsx-text.mjs covers
 * JSX text in .tsx/.jsx (round 44), but a hardcoded
 * <p>Some English</p> in an .astro page missing from core silently
 * fell back to English in every locale. The round-45 audit found 7
 * eligible template text literals across the 32 .astro files in
 * web/src, 3 already core keys and 4 missing (landing/callback/
 * index); those 4 were pinned in
 * web/scripts/i18n-astro-text-baseline.json as a shrink-only
 * ratchet and promoted to core in round 46, leaving an empty
 * baseline with a zero ceiling. Round 46 also adds the Astro
 * attribute-branch tier (tracked-attribute expression leaves,
 * core required, no baseline — none existed at introduction).
 * Round 47 adds the residual tier for the categories those
 * rounds left unscanned — inline-script DOM-text-sink strings,
 * meta/head copy attributes, and frontmatter copy-named
 * constants/object props — with its own shrink-only baseline
 * (11 at introduction: 9 callback.astro script strings, Layout's
 * meta description and default title; 1 eligible literal,
 * 'Copied!', was already core). Round 51 expands the
 * frontmatter category (renamed defaults, hint/tooltip-style
 * names and props, quoted/branch/array label:/title: forms,
 * copy arrays, {…} patterns, plus the residual guard's
 * zero-ceiling tiers run over the frontmatter code) and wires
 * Layout's previously ignored description prop to the meta tag;
 * the baseline stays at ceiling 0. The round-51 finish closes
 * the remaining unscanned forms the audit found: template
 * {expression} string children, computed frontmatter copy keys,
 * extra inline-script sinks (append/createTextNode/outerHTML/
 * tracked-attribute properties/document.write), <style>
 * content: strings and submit/button/reset input value= — all
 * with zero eligible literals in the current tree, so every
 * count and baseline is unchanged. It also pins the frontmatter
 * residual union to the zero-ceiling tiers: the residual
 * guard's word/call tiers carry baselined missing sets, so
 * frontmatter single-word returns and generic call arguments
 * stay documented residuals instead of hard-failing here.
 * Head copy (<title>/<meta>)
 * stays English at runtime — the runtime only walks
 * document.body — so core membership pins the source string,
 * not a localized tab/social preview (see guard header).
 * See the web/scripts/check-astro-text.mjs header for the
 * design, the precise scope, and the exclusion rules.
 *
 * The planted tests build tiny temp src trees (plus temp core-key
 * and baseline files) and prove the guard fails on a new hardcoded
 * string and on a stale baseline entry, without touching the real
 * tree. The scanner unit tests pin the exclusions (frontmatter,
 * comments, script/style contents, attribute values, icon
 * ligatures, data-i18n-skip, aria-hidden, runtime skipTags,
 * non-copy tokens) and the whitespace/entity normalization the
 * core-key lookup depends on.
 *
 * Run with: node --test web/tests/i18nAstroText.test.ts
 * (or `node web/scripts/check-astro-text.mjs` for the
 * human-readable summary).
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
// @ts-expect-error plain .mjs guard script, no type declarations
import {
  checkAstroText,
  scanAstroTextSource,
  scanAstroAttrBranchSource,
  scanAstroResidualSource,
  scanAstroFrontmatterSource,
  ASTRO_TEXT_BASELINE_MAX,
  ASTRO_RESIDUAL_BASELINE_MAX,
} from "../scripts/check-astro-text.mjs";

function withTempTree(
  files: Record<string, string>,
  baseline: string[],
  fn: (opts: {
    srcDir: string;
    baselinePath: string;
    residualBaselinePath: string;
    coreKeysPath?: string;
  }) => void,
  coreKeys?: string[],
  residualBaseline: string[] = [],
) {
  const dir = mkdtempSync(path.join(tmpdir(), "openproxy-astro-text-"));
  try {
    for (const [name, content] of Object.entries(files)) {
      writeFileSync(path.join(dir, name), content);
    }
    const baselinePath = path.join(dir, "baseline.json");
    writeFileSync(baselinePath, JSON.stringify(baseline));
    const residualBaselinePath = path.join(dir, "residual-baseline.json");
    writeFileSync(residualBaselinePath, JSON.stringify(residualBaseline));
    // Default to the real core keys; a test may plant its own.
    const coreKeysPath = path.join(dir, "core-keys.json");
    if (coreKeys) writeFileSync(coreKeysPath, JSON.stringify(coreKeys));
    fn({
      srcDir: dir,
      baselinePath,
      residualBaselinePath,
      ...(coreKeys ? { coreKeysPath } : {}),
    });
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test("real tree: no new hardcoded Astro template text, baseline ratchet unchanged", () => {
  const { errors, stats } = checkAstroText();
  assert.deepEqual(errors, []);
  // Round-45 audit numbers; files/literals/inCore may only grow as
  // copy is promoted to core, missing/baseline may only shrink.
  // The exact ceiling assertion pins the ratchet so a baseline
  // edit cannot silently reopen it.
  assert.equal(ASTRO_TEXT_BASELINE_MAX, 0); // all 4 promoted round 46
  assert.ok(stats.files >= 32, `.astro files: ${stats.files}`);
  assert.ok(stats.literals >= 7, `eligible literals: ${stats.literals}`);
  assert.equal(stats.inCore, stats.literals);
  assert.equal(stats.missing, 0);
  assert.equal(stats.attrBranchMissing, 0);
  assert.equal(stats.baseline, stats.missing);
  assert.ok(stats.baseline <= ASTRO_TEXT_BASELINE_MAX);
  // Round-47 residual audit: 12 eligible script/meta/frontmatter
  // literals, 1 already core ('Copied!'), 11 baselined missing;
  // round 48 promoted all 11 to core, so the ceiling is 0. The
  // exact ceiling assertion pins the ratchet so a baseline edit
  // cannot silently reopen it; literals/inCore may grow as copy
  // is promoted, missing/baseline may only shrink together.
  assert.equal(ASTRO_RESIDUAL_BASELINE_MAX, 0);
  assert.ok(stats.residualLiterals >= 12, `residual literals: ${stats.residualLiterals}`);
  assert.ok(stats.residualInCore >= 12, `residual in core: ${stats.residualInCore}`);
  assert.equal(stats.residualMissing, 0);
  assert.equal(stats.residualBaseline, stats.residualMissing);
  assert.ok(stats.residualBaseline <= ASTRO_RESIDUAL_BASELINE_MAX);
  // Round-51 frontmatter audit: Layout's default title and
  // default description are the eligible frontmatter literals,
  // both already core, so the expanded scan adds no missing
  // literal and the shared baseline stays at its zero ceiling.
  const fm = stats.residualByCategory.frontmatter;
  assert.ok(fm.literals >= 2, `frontmatter literals: ${fm.literals}`);
  assert.equal(fm.inCore, fm.literals);
  assert.equal(fm.missing, 0);
  // Round-51 finish categories: no meta/style copy exists yet
  // (Layout's description default is frontmatter now), so both
  // buckets are empty-but-gated.
  for (const category of ["meta", "style"] as const) {
    const bucket = stats.residualByCategory[category];
    assert.equal(bucket.inCore, bucket.literals, `${category} in core`);
    assert.equal(bucket.missing, 0, `${category} missing`);
  }
});

test("Layout description prop is wired to the meta tag with a core default", () => {
  // Round 51: Props declared description but the meta tag was a
  // hardcoded literal, so a page passing description= was
  // silently ignored. The default is the same core string the
  // meta literal carried; head copy still renders English at
  // runtime (document.body-only walk, see guard header).
  const layout = readFileSync(
    new URL("../src/layouts/Layout.astro", import.meta.url),
    "utf8",
  );
  assert.ok(
    layout.includes("description: pageDescription = 'One endpoint for all your AI providers."),
    "Layout frontmatter must default pageDescription",
  );
  assert.ok(
    layout.includes('<meta name="description" content={pageDescription} />'),
    "meta description must render pageDescription",
  );
});

test("planted new hardcoded template text fails, naming string and location", () => {
  withTempTree(
    {
      "Planted.astro":
        "---\nconst label = \"Frontmatter strings are not template text\";\n---\n" +
        "<main>\n  <p>Brand new untranslated copy</p>\n</main>\n",
    },
    [],
    (opts) => {
      const { errors } = checkAstroText(opts);
      assert.ok(
        errors.some(
          (e: string) =>
            e.includes('"Brand new untranslated copy"') && e.includes("Planted.astro:5"),
        ),
        `expected a planted-string error, got: ${errors.join("; ")}`,
      );
    },
  );
});

test("planted fragment around an expression fails too", () => {
  withTempTree(
    { "Planted.astro": "<p>Purge {name}? This action is permanent.</p>\n" },
    [],
    (opts) => {
      const { errors } = checkAstroText(opts);
      assert.ok(
        errors.some((e: string) => e.includes('"Purge"')),
        `expected a Purge fragment error, got: ${errors.join("; ")}`,
      );
      assert.ok(
        errors.some((e: string) => e.includes('"? This action is permanent."')),
        `expected a trailing fragment error, got: ${errors.join("; ")}`,
      );
    },
  );
});

test("core-key template text passes with an empty baseline", () => {
  // "Cancel" is a core key in every locale.
  withTempTree(
    { "Ok.astro": "---\nimport Layout from './Layout.astro';\n---\n<Layout><button>Cancel</button></Layout>\n" },
    [],
    (opts) => {
      assert.deepEqual(checkAstroText(opts).errors, []);
    },
  );
});

test("planted core-keys override: promoting the string to core passes", () => {
  withTempTree(
    { "Planted.astro": "<p>Brand new untranslated copy</p>\n" },
    [],
    (opts) => {
      assert.deepEqual(checkAstroText(opts).errors, []);
    },
    ["Brand new untranslated copy"],
  );
});

test("stale baseline entry fails until pruned (ratchet only shrinks)", () => {
  withTempTree(
    { "Ok.astro": "<button>Cancel</button>\n" },
    ["Some copy that was promoted or removed"],
    (opts) => {
      const { errors, stale } = checkAstroText(opts);
      assert.deepEqual(stale, ["Some copy that was promoted or removed"]);
      assert.ok(
        errors.some((e: string) => e.includes("stale entry")),
        `expected a stale-entry error, got: ${errors.join("; ")}`,
      );
    },
  );
});

test("baselining is closed at ceiling zero; unbaselined string fails", () => {
  // Round 46 promoted the last 4 baseline literals, so even a
  // live baseline entry now fails the zero ceiling — new copy
  // must be translated, never baselined.
  const src = "<p>Legacy untranslated copy</p>\n";
  withTempTree({ "Legacy.astro": src }, ["Legacy untranslated copy"], (opts) => {
    const { errors } = checkAstroText(opts);
    assert.equal(errors.length, 1);
    assert.ok(errors[0].includes("ratchet ceiling"));
  });
  withTempTree({ "Legacy.astro": src }, [], (opts) => {
    assert.ok(
      checkAstroText(opts).errors.some((e: string) =>
        e.includes('"Legacy untranslated copy"'),
      ),
    );
  });
});

test("baseline above the ceiling fails even when every entry is live", () => {
  const copy = [
    "Alpha legacy copy",
    "Bravo legacy copy",
    "Charlie legacy copy",
    "Delta legacy copy",
    "Echo legacy copy",
  ];
  const src = copy.map((c) => `<p>${c}</p>`).join("\n") + "\n";
  withTempTree({ "Legacy.astro": src }, copy, (opts) => {
    const { errors } = checkAstroText(opts);
    assert.ok(
      errors.some((e: string) => e.includes("ratchet ceiling")),
      `expected a ceiling error, got: ${errors.join("; ")}`,
    );
  });
});

test("scanner exclusions: frontmatter, comments, script/style, attributes, icons, skip regions, non-copy", () => {
  const src = `---
const title = "Frontmatter copy here";
const fallback = 'More frontmatter copy';
---
<!-- HTML comment copy -->
{/* expression comment copy */}
<div title="Attribute copy here" alt="Alt copy here" aria-label="Aria copy here" placeholder="Placeholder copy here">
  <span aria-hidden="true" class="material-symbols-outlined">expand_more</span>
  <span class="material-symbols-outlined">check_circle</span>
  <div data-i18n-skip><p>Editor chrome stays English</p></div>
  <div aria-hidden={true}><p>Decorative duplicate label</p></div>
  <code>defaultRaw</code>
  <pre>cargo run -- --port 4623</pre>
  <p>—</p>
  <p>https://example.com/docs</p>
  <p>console.example.com</p>
  <p>ms</p>
  <p>OpenAI</p>
  <p>/dashboard</p>
  <p>snake_case_token</p>
  <p>{format("yyyy-MM-dd")}{cn("flex items-center")}</p>
</div>
<script>var s = "Script copy here"; document.title = "More script copy";</script>
<style>.x::after { content: "Style copy here"; }</style>
`;
  // Attribute values are excluded here on purpose: the round-42
  // attribute tier in check-i18n.mjs already requires
  // placeholder/title/aria-label/alt literals in .astro files to
  // be core keys (see check-astro-text.mjs header).
  assert.deepEqual(scanAstroTextSource(src), []);
});

test("scanner: markup nested in expressions is template copy", () => {
  const src =
    "<div>{cond && <p>Conditional copy here</p>}" +
    "{items.map((x) => <li>Row label copy</li>)}</div>\n" +
    "<div data-i18n-skip>{cond && <p>Hidden conditional copy</p>}</div>\n" +
    "<p>{cond && <span>Don't have an account yet?</span>}</p>\n";
  assert.deepEqual(
    scanAstroTextSource(src).map((r: { text: string }) => r.text),
    ["Conditional copy here", "Row label copy", "Don't have an account yet?"],
  );
});

test("scanner normalization: whitespace collapsing, entities, fragments", () => {
  const src =
    "<p>\n  Multi\n  line   copy &amp; entities &rarr; done\n</p>\n" +
    "<p>Fish &amp; Chips</p>\n" +
    "<p>Continue to <a href=\"/dashboard\">/dashboard</a>.</p>\n" +
    "<p>Scores a < b and c > d overall</p>\n";
  assert.deepEqual(
    scanAstroTextSource(src).map((r: { text: string }) => r.text),
    [
      "Multi line copy & entities → done",
      "Fish & Chips",
      "Continue to",
      "Scores a < b and c > d overall",
    ],
  );
});

test("scanner: title, slot fallback and textarea text are copy; unclosed frontmatter is code", () => {
  const src =
    "<html><head><title>Static tab title copy</title></head>" +
    "<body><slot>Fallback slot copy</slot>" +
    "<textarea>Default textarea copy</textarea></body></html>\n";
  assert.deepEqual(
    scanAstroTextSource(src).map((r: { text: string }) => r.text),
    ["Static tab title copy", "Fallback slot copy", "Default textarea copy"],
  );
  assert.deepEqual(
    scanAstroTextSource("---\nconst x = \"Never template copy\";\n<p>Also code copy</p>\n"),
    [],
  );
});

test("planted new Astro attribute-branch string fails", () => {
  withTempTree(
    {
      "Planted.astro":
        "---\nconst on = true;\n---\n" +
        '<div title={on ? "Brand new astro title" : "Cancel"}>Cancel</div>\n',
    },
    [],
    (opts) => {
      const { errors } = checkAstroText(opts);
      assert.ok(
        errors.some(
          (e: string) =>
            e.includes('"Brand new astro title"') && e.includes("Planted.astro:4"),
        ),
        `expected a planted attribute-branch error, got: ${errors.join("; ")}`,
      );
      assert.ok(!errors.some((e: string) => e.includes('"Cancel"')));
    },
  );
});

test("attribute-branch scanner: branches, nested markup, skip, static", () => {
  const src =
    "---\nconst label = cond ? \"Frontmatter branch copy\" : \"Other\";\n---\n" +
    '<div title="Static title copy" aria-label={on ? "Aria branch copy" : "Cancel"}></div>\n' +
    '<div data-i18n-skip><span title={on ? "Skipped astro title" : "Cancel"}></span></div>\n' +
    '<div>{cond && <span title={on ? "Nested markup title" : "Cancel"}>Cancel</span>}</div>\n' +
    '<span class="x" data-state={on ? "State copy here" : "Other state"}></span>\n';
  assert.deepEqual(
    scanAstroAttrBranchSource(src).map((r: { text: string }) => r.text),
    ["Aria branch copy", "Cancel", "Nested markup title", "Cancel"],
  );
});

test("planted new script-sink, meta and frontmatter strings fail by category", () => {
  withTempTree(
    {
      "Planted.astro":
        "---\nconst { title: pageTitle = 'Brand new default title' } = Astro.props;\n---\n" +
        '<meta property="og:description" content="Brand new social description" />\n' +
        "<script>el.textContent = 'Brand new script status';</script>\n",
    },
    [],
    (opts) => {
      const { errors } = checkAstroText(opts);
      for (const [category, literal] of [
        ["frontmatter", "Brand new default title"],
        ["meta", "Brand new social description"],
        ["script", "Brand new script status"],
      ]) {
        assert.ok(
          errors.some(
            (e: string) =>
              e.includes(`Astro residual ${category} string "${literal}"`) &&
              e.includes("Planted.astro:"),
          ),
          `expected a planted ${category} error, got: ${errors.join("; ")}`,
        );
      }
    },
  );
});

test("residual scanner: script sinks, concatenation, innerHTML fragments", () => {
  const src =
    "<script>\n" +
    "  title.textContent = ok ? 'Alpha status copy' : 'Bravo status copy';\n" +
    "  msg.innerHTML = 'Read the <strong>setup guide</strong> first.';\n" +
    "  msg.innerHTML = 'Joined ' + 'literal copy here';\n" +
    "  url.textContent = 'Full address: ' + location.href;\n" +
    "  document.title = 'Tab title copy';\n" +
    "  el.insertAdjacentHTML('beforeend', '<p>Inserted copy here</p>');\n" +
    "  alert('Alert copy here');\n" +
    "  btn.setAttribute('aria-label', 'Close dialog copy');\n" +
    "  btn.textContent = 'Copied!';\n" +
    "</script>\n";
  assert.deepEqual(
    scanAstroResidualSource(src).map((r: { text: string; category: string }) => [r.category, r.text]),
    [
      ["script", "Alpha status copy"],
      ["script", "Bravo status copy"],
      ["script", "Read the"],
      ["script", "setup guide"],
      ["script", "first."],
      ["script", "Joined literal copy here"],
      ["script", "Full address:"],
      ["script", "Tab title copy"],
      ["script", "Inserted copy here"],
      ["script", "Alert copy here"],
      ["script", "Close dialog copy"],
      ["script", "Copied!"],
    ],
  );
});

test("residual scanner exclusions: non-sink script strings, external/JSON scripts, skip", () => {
  // Layout.astro's theme script shape: storage keys, class names,
  // media queries and style values are not copy and need no
  // allowlist because only DOM-text sinks are scanned.
  const src =
    "<script is:inline>\n" +
    "  var theme = localStorage.getItem('theme') || 'system';\n" +
    "  if (theme === 'dark') document.documentElement.classList.add('dark');\n" +
    "  var mq = window.matchMedia('(prefers-color-scheme: dark)');\n" +
    "  el.className = 'mb-3 text-xl font-semibold';\n" +
    "  el.style.cssText = 'margin-top: 1rem; color: white;';\n" +
    "  channel.postMessage({ type: 'oauth_callback' });\n" +
    "  el.setAttribute('data-state', 'State copy here');\n" +
    "  // el.textContent = 'Commented copy here';\n" +
    "</script>\n" +
    '<script src="/widget.js">el.textContent = "External copy here";</script>\n' +
    '<script type="application/ld+json">{"name": "Json copy here"}</script>\n' +
    "<div data-i18n-skip><script>el.textContent = 'Skipped copy here';</script></div>\n";
  assert.deepEqual(scanAstroResidualSource(src), []);
});

test("residual scanner: meta/head attributes and non-copy meta exclusions", () => {
  const src =
    "<head>\n" +
    '  <meta charset="utf-8" />\n' +
    '  <meta name="viewport" content="width=device-width" />\n' +
    '  <meta name="theme-color" content="#0a0a0a" />\n' +
    '  <meta name="generator" content={Astro.generator} />\n' +
    '  <meta property="og:image" content="https://example.com/card.png" />\n' +
    '  <meta name="twitter:card" content="summary_large_image" />\n' +
    "  <meta name=\"description\" content={'Meta description copy'} />\n" +
    '  <meta property="og:title" content="Social title copy" />\n' +
    '  <meta name="twitter:description" content="Tweet description copy" />\n' +
    "  <meta property=\"og:description\" content={compact ? 'Short social copy' : 'Long social copy'} />\n" +
    "</head>\n" +
    '<Layout title="Tracked title copy" description="Prop description copy" />\n' +
    '<div set:text="Set text copy" aria-valuetext="Value text copy"></div>\n' +
    '<div set:html="<p>Set <em>html</em> copy</p>"></div>\n';
  // title= is absent on purpose: check-i18n.mjs's attribute tier
  // already requires it core in .astro files (no double-pin).
  assert.deepEqual(
    scanAstroResidualSource(src).map((r: { text: string; category: string }) => [r.category, r.text]),
    [
      ["meta", "Meta description copy"],
      ["meta", "Social title copy"],
      ["meta", "Tweet description copy"],
      ["meta", "Short social copy"],
      ["meta", "Long social copy"],
      ["meta", "Prop description copy"],
      ["meta", "Set text copy"],
      ["meta", "Value text copy"],
      ["meta", "Set"],
      ["meta", "html"],
      ["meta", "copy"],
    ],
  );
});

test("residual scanner: frontmatter constants/objects and non-copy exclusions", () => {
  const src =
    "---\n" +
    "import Layout from '@/layouts/Layout.astro';\n" +
    "// const pageTitle = 'Commented title copy';\n" +
    "const { title: pageTitle = 'Default page title', clientRouter = true } = Astro.props;\n" +
    "const SITE_DESCRIPTION = 'Site description copy';\n" +
    "const labels = ['Alpha label copy', 'Bravo label copy'];\n" +
    "const card = { description: 'Card description copy', heading: 'Card heading copy' };\n" +
    "const subtitle = compact ? 'Short subtitle copy' : 'Long subtitle copy';\n" +
    "const isDashboard = Astro.url.pathname.startsWith('/dashboard');\n" +
    "export function getStaticPaths() { return [{ params: { id: '_dynamic' } }]; }\n" +
    "const nav = { label: 'Nav label copy', title: 'Nav title copy' };\n" +
    "---\n<Layout><p>Cancel</p></Layout>\n";
  // label:/title: object props are absent on purpose:
  // check-i18n.mjs's round-43 tier already requires them core in
  // .astro files (no double-pin). Imports, path prefixes and
  // route params carry no copy signal.
  assert.deepEqual(
    scanAstroResidualSource(src).map((r: { text: string; category: string }) => [r.category, r.text]),
    [
      ["frontmatter", "Default page title"],
      ["frontmatter", "Site description copy"],
      ["frontmatter", "Alpha label copy"],
      ["frontmatter", "Bravo label copy"],
      ["frontmatter", "Card description copy"],
      ["frontmatter", "Card heading copy"],
      ["frontmatter", "Short subtitle copy"],
      ["frontmatter", "Long subtitle copy"],
    ],
  );
});

test("planted new frontmatter defaults/patterns/prose fail by category", () => {
  withTempTree(
    {
      "Planted.astro":
        "---\n" +
        "const { description: desc = 'Brand new renamed description' } = Astro.props;\n" +
        "const pageTitle = 'Welcome to ' + name;\n" +
        "const bullets = ['Brand new bullet copy here'];\n" +
        "function fallback() { return 'Brand new returned prose copy'; }\n" +
        "---\n<p>Cancel</p>\n",
    },
    [],
    (opts) => {
      const { errors } = checkAstroText(opts);
      for (const literal of [
        "Brand new renamed description",
        "Welcome to {…}",
        "Brand new bullet copy here",
        "Brand new returned prose copy",
      ]) {
        assert.ok(
          errors.some(
            (e: string) =>
              e.includes(`Astro residual frontmatter string "${literal}"`) &&
              e.includes("Planted.astro:"),
          ),
          `expected a planted frontmatter error for ${literal}, got: ${errors.join("; ")}`,
        );
      }
    },
  );
});

test("frontmatter scanner round 51: renamed defaults, copy names/props, arrays, patterns", () => {
  const src =
    "---\n" +
    "const { description: desc = 'Renamed description copy', title: titleText = 'Renamed title copy' } = Astro.props;\n" +
    "const helperText = 'Helper text copy';\n" +
    "const hint = 'Hint copy here';\n" +
    "const card = { text: 'Card text copy', tooltip: 'Card tooltip copy', pageTitle: 'Card page title', errorMessage: 'Card error message', \"label\": 'Quoted label copy', \"title\": 'Quoted title copy', label: compact ? 'Short label copy' : 'Long label copy', labels: ['Save', 'Cancel'] };\n" +
    "const labels = [['Nested label copy'], other, compact ? 'Alpha branch label' : 'Bravo branch label', compact ? 'Hi ' + name : 'Hello there friend'];\n" +
    "const bullets = ['First bullet copy here', 'install'];\n" +
    "const notes = { notes: ['First note copy here'] };\n" +
    "const greeting = `Welcome back, ${name}`;\n" +
    "const pageTitle = 'Welcome to ' + name;\n" +
    "props.title = 'Member title copy';\n" +
    "const fallback = 'Something went wrong, please retry.';\n" +
    "---\n<p>Cancel</p>\n";
  assert.deepEqual(
    scanAstroFrontmatterSource(src).map((r: { text: string }) => r.text),
    [
      "Renamed description copy",
      "Renamed title copy",
      "Helper text copy",
      "Hint copy here",
      "Card text copy",
      "Card tooltip copy",
      "Card page title",
      "Card error message",
      "Quoted label copy",
      "Quoted title copy",
      "Short label copy",
      "Long label copy",
      "Save",
      "Cancel",
      "Nested label copy",
      "Alpha branch label",
      "Bravo branch label",
      "Hi {…}",
      "Hello there friend",
      "First bullet copy here",
      "First note copy here",
      "Welcome back, {…}",
      "Welcome to {…}",
      "Member title copy",
      "Something went wrong, please retry.",
    ],
  );
});

test("frontmatter scanner exclusions: imports, params, enums, console, class lists", () => {
  const src =
    "---\n" +
    "import Layout from '@/layouts/Layout.astro';\n" +
    "const isDashboard = Astro.url.pathname.startsWith('/dashboard');\n" +
    "export function getStaticPaths() { return [{ params: { id: '_dynamic' } }]; }\n" +
    "const mode = compact ? 'configured' : 'other';\n" +
    "const theme = 'dark';\n" +
    "const cls = 'mb-3 text-xl font-semibold';\n" +
    "const steps = ['install', 'build'];\n" +
    "console.log('Frontmatter debug copy here');\n" +
    "function status() { return 'Expired'; }\n" +
    "const note = format('Generic call prose copy');\n" +
    "// const pageTitle = 'Commented title copy';\n" +
    "---\n<Layout><p>Cancel</p></Layout>\n";
  // console.* is dev-only and ungated (residual guard parity);
  // enum/class/path/route-param strings carry no copy signal.
  // Single-word returns and generic call arguments are the
  // residual guard's baselined word/call tiers in .ts/.tsx, so
  // they stay documented residuals in frontmatter too rather
  // than hard-failing against this guard's zero ceiling.
  assert.deepEqual(scanAstroFrontmatterSource(src), []);
});

test("stale residual baseline entry fails until pruned (ratchet only shrinks)", () => {
  withTempTree(
    { "Ok.astro": "<script>btn.textContent = 'Copied!';</script>\n" },
    [],
    (opts) => {
      const { errors, residualStale } = checkAstroText(opts);
      assert.deepEqual(residualStale, ["Some residual copy that was promoted"]);
      assert.ok(
        errors.some(
          (e: string) =>
            e.includes("i18n-astro-residual-baseline.json: stale entry"),
        ),
        `expected a stale residual entry error, got: ${errors.join("; ")}`,
      );
    },
    undefined,
    ["Some residual copy that was promoted"],
  );
});

test("residual baseline above the ceiling fails even when every entry is live", () => {
  const copy = Array.from(
    { length: ASTRO_RESIDUAL_BASELINE_MAX + 1 },
    (_, idx) => `Legacy residual copy ${idx}`,
  );
  const src =
    "<script>\n" +
    copy.map((c) => `el.textContent = '${c}';`).join("\n") +
    "\n</script>\n";
  withTempTree(
    { "Legacy.astro": src },
    [],
    (opts) => {
      const { errors } = checkAstroText(opts);
      assert.ok(
        errors.some(
          (e: string) =>
            e.includes("i18n-astro-residual-baseline.json") &&
            e.includes("ratchet ceiling"),
        ),
        `expected a residual ceiling error, got: ${errors.join("; ")}`,
      );
    },
    undefined,
    [...copy].sort(),
  );
});

test("planted template expression string child fails", () => {
  withTempTree(
    { "Planted.astro": '<p>{cond ? "Brand new expr copy" : "Cancel"}</p>\n' },
    [],
    (opts) => {
      const { errors } = checkAstroText(opts);
      assert.ok(
        errors.some(
          (e: string) =>
            e.includes('"Brand new expr copy"') && e.includes("Planted.astro:1"),
        ),
        `expected a planted expression-child error, got: ${errors.join("; ")}`,
      );
      assert.ok(!errors.some((e: string) => e.includes('"Cancel"')));
    },
  );
});

test("scanner: template expression string children, patterns, arrays, exclusions", () => {
  const src =
    '<p>{"Plain expr copy"}</p>\n' +
    '<p>{cond ? "Alpha expr copy" : "Bravo expr copy"}</p>\n' +
    '<p>{"Welcome " + name}</p>\n' +
    "<p>{`Welcome back, ${name}`}</p>\n" +
    '<p>{["Alpha array copy", cond ? "Bravo array copy" : "Charlie array copy"]}</p>\n' +
    '<p>{cond ? <span>Markup arm copy</span> : "String arm copy"}</p>\n' +
    "<title>{'Brand new tab copy'}</title>\n" +
    '<p>{format("yyyy-MM-dd")}{cn("flex items-center")}{pageTitle}</p>\n' +
    '<div data-i18n-skip><p>{"Skipped expr copy"}</p></div>\n' +
    '<code>{"Code expr copy"}</code>\n';
  assert.deepEqual(
    scanAstroTextSource(src).map((r: { text: string }) => r.text),
    [
      "Plain expr copy",
      "Alpha expr copy",
      "Bravo expr copy",
      "Welcome {…}",
      "Welcome back, {…}",
      "Alpha array copy",
      "Bravo array copy",
      "Charlie array copy",
      "Markup arm copy",
      "String arm copy",
      "Brand new tab copy",
    ],
  );
});

test("residual scanner: expanded script sinks (round 51 finish)", () => {
  const src =
    "<script>\n" +
    "  el.append('Append copy here', 'Second append copy');\n" +
    "  el.appendChild(document.createTextNode('Text node copy'));\n" +
    "  el.replaceChildren('Replace copy here');\n" +
    "  el.insertAdjacentText('beforeend', 'Adjacent copy here');\n" +
    "  el.outerHTML = '<p>Outer copy here</p>';\n" +
    "  document.write('Write copy here');\n" +
    "  el.title = 'Title prop copy';\n" +
    "  el.placeholder = 'Placeholder prop copy';\n" +
    "  el.ariaLabel = 'Aria prop copy';\n" +
    "  btn.value = 'Button value copy';\n" +
    "  el.className = 'mb-3 text-xl';\n" +
    "</script>\n";
  // .value/.className stay unscanned: as often data as copy.
  assert.deepEqual(
    scanAstroResidualSource(src).map((r: { text: string }) => r.text).sort(),
    [
      "Adjacent copy here",
      "Append copy here",
      "Aria prop copy",
      "Outer copy here",
      "Placeholder prop copy",
      "Replace copy here",
      "Second append copy",
      "Text node copy",
      "Title prop copy",
      "Write copy here",
    ],
  );
});

test("residual scanner: style content strings and button input value", () => {
  const src =
    '<style>.x::after { content: "Style pseudo copy"; }' +
    '.y::before { content: ""; }' +
    ".z::after { content: attr(data-label); }" +
    '/* content: "Commented style copy" */</style>\n' +
    '<input type="submit" value="Brand new submit copy" />\n' +
    '<input type="text" value="Data value copy" />\n';
  assert.deepEqual(
    scanAstroResidualSource(src).map(
      (r: { text: string; category: string }) => [r.category, r.text],
    ),
    [
      ["style", "Style pseudo copy"],
      ["meta", "Brand new submit copy"],
    ],
  );
});

test("frontmatter scanner: computed copy keys pin, ternary index does not", () => {
  const src =
    "---\n" +
    "const card = { ['title']: 'Computed title copy', [\"description\"]: \"Computed desc copy\" };\n" +
    "const { ['heading']: h = 'Computed heading copy' } = props;\n" +
    "const picked = cond ? arr['title'] : 'fallback';\n" +
    "---\n<p>Cancel</p>\n";
  assert.deepEqual(
    scanAstroFrontmatterSource(src).map((r: { text: string }) => r.text),
    ["Computed title copy", "Computed desc copy", "Computed heading copy"],
  );
});
