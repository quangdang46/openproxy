/**
 * JSX text-node i18n guard (round 44): raw JSX text is the largest
 * literal tier and was never scanned — check-i18n.mjs covers
 * explicit translate() literals, static JSX attribute literals
 * (round 42) and label:/title: object-prop literals (round 43), but
 * a hardcoded <p>Some English</p> missing from core silently fell
 * back to English in every locale. The round-44 audit found 1113
 * eligible JSX text literals in web/src, 689 already core keys and
 * 424 missing; those 424 are pinned in
 * web/scripts/i18n-jsx-text-baseline.json as a shrink-only ratchet
 * (see web/scripts/check-jsx-text.mjs header for the design and the
 * exclusion rules).
 *
 * The planted tests build tiny temp src trees (plus temp baselines)
 * and prove the guard fails on a new hardcoded string and on a
 * stale baseline entry, without touching the real tree. The
 * scanner unit tests pin the exclusions (icon ligatures,
 * data-i18n-skip, aria-hidden, runtime skipTags, non-copy tokens)
 * and the JSX whitespace/entity normalization the runtime lookup
 * depends on.
 *
 * Run with: node --test web/tests/i18nJsxText.test.ts
 * (or `pnpm check:jsx-text` in web/ for the human-readable summary).
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
// @ts-expect-error plain .mjs guard script, no type declarations
import { checkJsxText, scanJsxTextSource, JSX_TEXT_BASELINE_MAX } from "../scripts/check-jsx-text.mjs";

function withTempTree(
  files: Record<string, string>,
  baseline: string[],
  fn: (opts: { srcDir: string; baselinePath: string }) => void,
) {
  const dir = mkdtempSync(path.join(tmpdir(), "openproxy-jsx-text-"));
  try {
    for (const [name, content] of Object.entries(files)) {
      writeFileSync(path.join(dir, name), content);
    }
    const baselinePath = path.join(dir, "baseline.json");
    writeFileSync(baselinePath, JSON.stringify(baseline));
    fn({ srcDir: dir, baselinePath });
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test("real tree: no new hardcoded JSX text, baseline ratchet unchanged", () => {
  const { errors, stats } = checkJsxText();
  assert.deepEqual(errors, []);
  // Round-44 audit numbers; literals/inCore may only grow as copy is
  // promoted to core, missing/baseline may only shrink. The exact
  // ceiling assertion pins the ratchet so a baseline edit cannot
  // silently reopen it.
  assert.equal(JSX_TEXT_BASELINE_MAX, 424);
  assert.ok(stats.literals >= 1113, `eligible literals: ${stats.literals}`);
  assert.ok(stats.inCore >= 689, `in core: ${stats.inCore}`);
  assert.ok(stats.missing <= 424, `missing: ${stats.missing}`);
  assert.equal(stats.baseline, stats.missing);
  assert.ok(stats.baseline <= JSX_TEXT_BASELINE_MAX);
});

test("planted new hardcoded JSX text fails, naming string and location", () => {
  withTempTree(
    { "Planted.tsx": `export const P = () => <p>Brand new untranslated copy</p>;\n` },
    [],
    (opts) => {
      const { errors } = checkJsxText(opts);
      assert.ok(
        errors.some(
          (e: string) =>
            e.includes('"Brand new untranslated copy"') && e.includes("Planted.tsx:1"),
        ),
        `expected a planted-string error, got: ${errors.join("; ")}`,
      );
    },
  );
});

test("planted fragment around an expression fails too", () => {
  withTempTree(
    {
      "Planted.tsx":
        "export const P = ({ name }: { name: string }) => (\n" +
        "  <p>Purge {name}? This action is permanent.</p>\n" +
        ");\n",
    },
    [],
    (opts) => {
      const { errors } = checkJsxText(opts);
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

test("core-key JSX text passes with an empty baseline", () => {
  // "Cancel" is a core key in every locale.
  withTempTree(
    { "Ok.tsx": `export const P = () => <button>Cancel</button>;\n` },
    [],
    (opts) => {
      assert.deepEqual(checkJsxText(opts).errors, []);
    },
  );
});

test("stale baseline entry fails until pruned (ratchet only shrinks)", () => {
  withTempTree(
    { "Ok.tsx": `export const P = () => <button>Cancel</button>;\n` },
    ["Some copy that was promoted or removed"],
    (opts) => {
      const { errors, stale } = checkJsxText(opts);
      assert.deepEqual(stale, ["Some copy that was promoted or removed"]);
      assert.ok(
        errors.some((e: string) => e.includes("stale entry")),
        `expected a stale-entry error, got: ${errors.join("; ")}`,
      );
    },
  );
});

test("baselined pre-existing string passes, unbaselined twin fails", () => {
  const src = `export const P = () => <p>Legacy untranslated copy</p>;\n`;
  withTempTree({ "Legacy.tsx": src }, ["Legacy untranslated copy"], (opts) => {
    assert.deepEqual(checkJsxText(opts).errors, []);
  });
  withTempTree({ "Legacy.tsx": src }, [], (opts) => {
    assert.ok(checkJsxText(opts).errors.length > 0);
  });
});

test("scanner exclusions: icons, skip regions, skipTags, non-copy", () => {
  const src = `
    export const P = () => (
      <div>
        <span aria-hidden="true" className="material-symbols-outlined">expand_more</span>
        <span className="material-symbols-outlined">check_circle</span>
        <div data-i18n-skip="true"><p>Editor chrome stays English</p></div>
        <div aria-hidden="true"><p>Decorative duplicate label</p></div>
        <code>defaultRaw</code>
        <pre>cargo run -- --port 4623</pre>
        <p>—</p>
        <p>https://example.com/docs</p>
        <p>console.example.com</p>
        <p>ms</p>
        <p>OpenAI</p>
      </div>
    );
  `;
  assert.deepEqual(scanJsxTextSource(src), []);
});

test("scanner normalization: JSX whitespace, entities, fragments", () => {
  const src = `
    export const P = ({ name }: { name: string }) => (
      <>
        <p>
          Multi
          line   copy
        </p>
        <p>Fish &amp; Chips &rarr; {name}? Really.</p>
        {/* comment with <p>fake text</p> */}
      </>
    );
    const s = "<p>not jsx text</p>";
    const re = /<p>also not jsx<\\/p>/;
    const cmp = 1 < 2 && 3 > 2;
  `;
  assert.deepEqual(
    scanJsxTextSource(src).map((r: { text: string }) => r.text),
    ["Multi line   copy", "Fish & Chips →", "? Really."],
  );
});

test("scanner: comments between attributes and generic types", () => {
  const src = `
    import { useState } from "react";
    export const P = () => {
      const [value] = useState<string>("x");
      return (
        <div
          id="drawer"
          // comment mentioning <span>markup</span> and a > bracket
          role="dialog"
        >
          Drawer heading copy
          <span>{value}</span>
        </div>
      );
    };
  `;
  assert.deepEqual(
    scanJsxTextSource(src).map((r: { text: string }) => r.text),
    ["Drawer heading copy"],
  );
});
