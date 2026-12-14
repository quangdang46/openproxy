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
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
// @ts-expect-error plain .mjs guard script, no type declarations
import {
  checkAstroText,
  scanAstroTextSource,
  scanAstroAttrBranchSource,
  ASTRO_TEXT_BASELINE_MAX,
} from "../scripts/check-astro-text.mjs";

function withTempTree(
  files: Record<string, string>,
  baseline: string[],
  fn: (opts: { srcDir: string; baselinePath: string; coreKeysPath?: string }) => void,
  coreKeys?: string[],
) {
  const dir = mkdtempSync(path.join(tmpdir(), "openproxy-astro-text-"));
  try {
    for (const [name, content] of Object.entries(files)) {
      writeFileSync(path.join(dir, name), content);
    }
    const baselinePath = path.join(dir, "baseline.json");
    writeFileSync(baselinePath, JSON.stringify(baseline));
    // Default to the real core keys; a test may plant its own.
    const coreKeysPath = path.join(dir, "core-keys.json");
    if (coreKeys) writeFileSync(coreKeysPath, JSON.stringify(coreKeys));
    fn({ srcDir: dir, baselinePath, ...(coreKeys ? { coreKeysPath } : {}) });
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
  <p>{"Expression string copy"}</p>
  <p>{cond ? "Ternary branch copy" : "Other branch copy"}</p>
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
