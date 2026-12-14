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
 * Round 45 adds the expression-children tier: string leaves in
 * render position inside a JSX expression container (ternary and
 * logical branches, nested, plus plain {"…"} leaves) under the
 * same exclusions/eligibility, pinned in the separate shrink-only
 * web/scripts/i18n-jsx-ternary-baseline.json. Round-45 audit: 188
 * eligible unique literals, 92 in core, 96 missing (ternary/
 * logical alone 187/91/96), cross-validated against the
 * TypeScript compiler AST with an identical eligible set. See
 * the check-jsx-text.mjs header for the exact scope and the
 * residuals (template substitutions, call/callback/array
 * nesting).
 *
 * Round 46 adds the attribute-branch tier: render-position
 * string leaves of tracked-attribute expression values
 * (placeholder/title/aria-label/aria-description/alt/label),
 * e.g. title={cond ? "Save" : "Cancel"}. Audit: 78 eligible,
 * 32 in core, 46 missing — all 46 promoted to core in round 46,
 * so the baseline is empty with a zero ceiling. The same round
 * promoted 'All models operational' out of the ternary baseline
 * (95 -> 94). See the check-jsx-text.mjs header for scope.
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
import {
  checkJsxText,
  checkJsxTernary,
  checkJsxAttrBranch,
  scanJsxTextSource,
  scanJsxTernarySource,
  scanJsxAttrBranchSource,
  JSX_TEXT_BASELINE_MAX,
  JSX_TERNARY_BASELINE_MAX,
  JSX_ATTR_BRANCH_BASELINE_MAX,
} from "../scripts/check-jsx-text.mjs";

function withTempTree(
  files: Record<string, string>,
  baseline: string[],
  fn: (opts: {
    srcDir: string;
    baselinePath: string;
    ternaryBaselinePath: string;
    attrBranchBaselinePath: string;
  }) => void,
  ternaryBaseline: string[] = [],
  attrBranchBaseline: string[] = [],
) {
  const dir = mkdtempSync(path.join(tmpdir(), "openproxy-jsx-text-"));
  try {
    for (const [name, content] of Object.entries(files)) {
      writeFileSync(path.join(dir, name), content);
    }
    const baselinePath = path.join(dir, "baseline.json");
    writeFileSync(baselinePath, JSON.stringify(baseline));
    const ternaryBaselinePath = path.join(dir, "ternary-baseline.json");
    writeFileSync(ternaryBaselinePath, JSON.stringify(ternaryBaseline));
    const attrBranchBaselinePath = path.join(dir, "attr-branch-baseline.json");
    writeFileSync(attrBranchBaselinePath, JSON.stringify(attrBranchBaseline));
    fn({ srcDir: dir, baselinePath, ternaryBaselinePath, attrBranchBaselinePath });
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
  assert.equal(JSX_TEXT_BASELINE_MAX, 0); // round 47 promoted the last 92
  assert.ok(stats.literals >= 1113, `eligible literals: ${stats.literals}`);
  assert.ok(stats.inCore >= 1113, `in core: ${stats.inCore}`);
  assert.ok(stats.missing <= 0, `missing: ${stats.missing}`);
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
    // baselineMax override: the real ceiling is 0 since round 47.
    assert.deepEqual(checkJsxText({ ...opts, baselineMax: 1 }).errors, []);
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

test("real tree: no new hardcoded ternary/logical strings, ratchet unchanged", () => {
  const { errors, stats } = checkJsxTernary();
  assert.deepEqual(errors, []);
  // Round-45 audit numbers, same shrink-only reading as the text tier.
  assert.equal(JSX_TERNARY_BASELINE_MAX, 0); // round 46 promoted all 95
  assert.ok(stats.literals >= 188, `eligible literals: ${stats.literals}`);
  assert.ok(stats.inCore >= 188, `in core: ${stats.inCore}`);
  assert.ok(stats.missing <= 0, `missing: ${stats.missing}`);
  assert.equal(stats.baseline, stats.missing);
  assert.ok(stats.baseline <= JSX_TERNARY_BASELINE_MAX);
});

test("planted new ternary branch string fails, naming string and location", () => {
  withTempTree(
    {
      "Planted.tsx":
        "export const P = ({ saving }: { saving: boolean }) => (\n" +
        '  <button>{saving ? "Brand new ternary copy" : "Cancel"}</button>\n' +
        ");\n",
    },
    [],
    (opts) => {
      const { errors } = checkJsxTernary({ srcDir: opts.srcDir, baselinePath: opts.ternaryBaselinePath });
      assert.ok(
        errors.some(
          (e: string) =>
            e.includes('"Brand new ternary copy"') && e.includes("Planted.tsx:2"),
        ),
        `expected a planted ternary error, got: ${errors.join("; ")}`,
      );
      // "Cancel" is a core key and must not error.
      assert.ok(!errors.some((e: string) => e.includes('"Cancel"')));
    },
  );
});

test("planted logical and nested branch strings fail too", () => {
  withTempTree(
    {
      "Planted.tsx": `
        export const P = ({ label, ready, mode }: any) => (
          <div>
            <span>{label || "Brand new fallback copy"}</span>
            <span>{ready && "Brand new logical copy"}</span>
            <span>{mode === "a" ? "First new branch" : mode === "b" ? "Second new branch" : "Cancel"}</span>
            <span>{label ?? "Brand new nullish copy"}</span>
          </div>
        );
      `,
    },
    [],
    (opts) => {
      const { errors } = checkJsxTernary({ srcDir: opts.srcDir, baselinePath: opts.ternaryBaselinePath });
      for (const planted of [
        "Brand new fallback copy",
        "Brand new logical copy",
        "First new branch",
        "Second new branch",
        "Brand new nullish copy",
      ]) {
        assert.ok(
          errors.some((e: string) => e.includes(JSON.stringify(planted))),
          `expected a planted error for ${planted}, got: ${errors.join("; ")}`,
        );
      }
    },
  );
});

test("stale ternary baseline entry fails until pruned (ratchet only shrinks)", () => {
  withTempTree(
    { "Ok.tsx": `export const P = ({ on }: any) => <button>{on ? "Save" : "Cancel"}</button>;\n` },
    [],
    (opts) => {
      const { errors, stale } = checkJsxTernary({
        srcDir: opts.srcDir,
        baselinePath: opts.ternaryBaselinePath,
        baselineMax: 1,
      });
      assert.deepEqual(stale, ["Some ternary copy that was promoted or removed"]);
      assert.ok(
        errors.some((e: string) => e.includes("stale entry")),
        `expected a stale-entry error, got: ${errors.join("; ")}`,
      );
    },
    ["Some ternary copy that was promoted or removed"],
  );
});

test("baselined pre-existing ternary string passes, unbaselined twin fails", () => {
  const src = `export const P = ({ on }: any) => <p>{on ? "Legacy ternary copy" : "Cancel"}</p>;\n`;
  withTempTree(
    { "Legacy.tsx": src },
    [],
    (opts) => {
      assert.deepEqual(
        checkJsxTernary({ srcDir: opts.srcDir, baselinePath: opts.ternaryBaselinePath, baselineMax: 1 }).errors,
        [],
      );
    },
    ["Legacy ternary copy"],
  );
  withTempTree({ "Legacy.tsx": src }, [], (opts) => {
    assert.ok(
      checkJsxTernary({ srcDir: opts.srcDir, baselinePath: opts.ternaryBaselinePath }).errors.length > 0,
    );
  });
});

test("ternary scanner exclusions: icon ligatures, skip regions, skipTags, non-copy", () => {
  const src = `
    export const P = ({ copied, dark, on }: any) => (
      <div>
        <span aria-hidden="true" className="material-symbols-outlined">{copied ? "check" : "content_copy"}</span>
        <span className="material-symbols-outlined">{dark ? "light_mode" : "dark_mode"}</span>
        <div data-i18n-skip="true"><p>{on ? "Editor chrome ternary" : "Still English"}</p></div>
        <div aria-hidden="true"><p>{on ? "Decorative ternary" : "Duplicate label"}</p></div>
        <code>{on ? "defaultRaw" : "model-id"}</code>
        <span>{on ? "expand_more" : "check_circle"}</span>
        <span>{on ? "https://example.com/docs" : "console.example.com"}</span>
        <span>{on ? "ms" : "OpenAI"}</span>
        <span>{on ? "" : "—"}</span>
      </div>
    );
  `;
  assert.deepEqual(scanJsxTernarySource(src), []);
});

test("ternary scanner: ligature words outside an icon element are copy", () => {
  // Exclusion is by ancestor/eligibility, not a wordlist: the same
  // single-word strings rendered as visible text are scanned.
  const src = `export const P = ({ on }: any) => <span>{on ? "check" : "close"}</span>;\n`;
  assert.deepEqual(
    scanJsxTernarySource(src).map((r: { text: string }) => r.text),
    ["check", "close"],
  );
});

test("ternary scanner scope: test position, attributes, calls, templates, concat", () => {
  const src = `
    export const P = ({ status, name, items }: any) => (
      <div title={status ? "Attribute branch copy" : "Other attribute copy"}>
        <span>{status === "active" ? "Active now" : "Inactive now"}</span>
        <span>{translate(status ? "Call argument copy" : "Other call copy")}</span>
        <span>{\`Hello \${status ? "Template branch copy" : "Other template copy"}\`}</span>
        <span>{status ? "Prefix " + name : "Plain branch copy"}</span>
        <span>{(status ? "Compared copy" : "Other compared copy") === "Compared copy" ? "Yes branch" : "No branch"}</span>
        <span>{"Condition copy" && name}</span>
        <span>{items.map((item: any) => <b key={item.id}>{item.ok ? "Mapped branch copy" : "Mapped other copy"}</b>)}</span>
      </div>
    );
  `;
  assert.deepEqual(
    scanJsxTernarySource(src).map((r: { text: string }) => r.text),
    [
      "Active now",
      "Inactive now",
      "Plain branch copy",
      "Yes branch",
      "No branch",
      // The map callback's JSX element has its own expression
      // children, scanned from their own container.
      "Mapped branch copy",
      "Mapped other copy",
    ],
  );
});

test("ternary scanner: plain leaves, wrappers, escapes, trimming", () => {
  const src = `
    export const P = ({ on, label }: any) => (
      <div>
        <span>{"Plain container copy"}</span>
        <span>{on ? ("Parenthesized copy") : "Wrapped copy" as const}</span>
        <span>{label || "  Padded fallback copy  "}</span>
        <span>{on ? 'It\\'s escaped copy' : \`Template leaf copy\`}</span>
        <span>{on ? <b>Nested element text</b> : "Sibling branch copy"}</span>
      </div>
    );
  `;
  assert.deepEqual(
    scanJsxTernarySource(src).map((r: { text: string }) => r.text),
    [
      "Plain container copy",
      "Parenthesized copy",
      "Wrapped copy",
      "Padded fallback copy",
      "It's escaped copy",
      "Template leaf copy",
      "Sibling branch copy",
    ],
  );
  // Nested element text stays with the JSX-text tier, not this one.
  assert.deepEqual(
    scanJsxTextSource(src).map((r: { text: string }) => r.text),
    ["Nested element text"],
  );
});

test("real tree: attribute-branch strings all in core, zero baseline", () => {
  const { errors, stats } = checkJsxAttrBranch();
  assert.deepEqual(errors, []);
  // Round-46 audit: 78 eligible, 32 in core, 46 missing, all 46
  // promoted in the same round — the ceiling is pinned at zero so
  // new hardcoded attribute-branch copy can never be baselined.
  assert.equal(JSX_ATTR_BRANCH_BASELINE_MAX, 0);
  assert.ok(stats.literals >= 78, `eligible literals: ${stats.literals}`);
  assert.equal(stats.inCore, stats.literals);
  assert.equal(stats.missing, 0);
  assert.equal(stats.baseline, 0);
});

test("planted new attribute-branch strings fail, naming string and location", () => {
  withTempTree(
    {
      "Planted.tsx":
        "export const P = ({ on, label, title }: any) => (\n" +
        '  <div title={on ? "Brand new title branch" : "Cancel"}>\n' +
        '    <input placeholder={label || "Brand new placeholder fallback"} />\n' +
        '    <section aria-label={title ? undefined : "Brand new dialog label"} />\n' +
        "  </div>\n" +
        ");\n",
    },
    [],
    (opts) => {
      const { errors } = checkJsxAttrBranch({
        srcDir: opts.srcDir,
        baselinePath: opts.attrBranchBaselinePath,
      });
      for (const planted of [
        "Brand new title branch",
        "Brand new placeholder fallback",
        "Brand new dialog label",
      ]) {
        assert.ok(
          errors.some((e: string) => e.includes(JSON.stringify(planted))),
          `expected a planted attribute-branch error for ${planted}, got: ${errors.join("; ")}`,
        );
      }
      assert.ok(errors.some((e: string) => e.includes("Planted.tsx:2")));
      // "Cancel" is a core key and must not error.
      assert.ok(!errors.some((e: string) => e.includes('"Cancel"')));
    },
  );
});

test("stale attribute-branch baseline entry fails (ceiling is zero)", () => {
  withTempTree(
    { "Ok.tsx": `export const P = ({ on }: any) => <div title={on ? "Save" : "Cancel"} />;\n` },
    [],
    (opts) => {
      const { errors, stale } = checkJsxAttrBranch({
        srcDir: opts.srcDir,
        baselinePath: opts.attrBranchBaselinePath,
      });
      assert.deepEqual(stale, ["Some attribute copy that was promoted or removed"]);
      assert.ok(errors.some((e: string) => e.includes("stale entry")));
      assert.ok(errors.some((e: string) => e.includes("ratchet ceiling")));
    },
    [],
    ["Some attribute copy that was promoted or removed"],
  );
});

test("attribute-branch scanner scope and exclusions", () => {
  const src = `
    export const P = ({ on, status, name }: any) => (
      <div>
        <span title={on ? "Title branch copy" : "Other title copy"} />
        <span aria-hidden="true" title={on ? "Hidden element title" : "Cancel"} />
        <Modal label={on ? "Component label copy" : "Cancel"} />
        <span title={("Parenthesized plain copy")} />
        <div data-i18n-skip="true"><span title={on ? "Skipped ancestor title" : "Cancel"} /></div>
        <span title={on ? "Skipped self title" : "Cancel"} data-i18n-skip="true" />
        <span className={on ? "primary-variant" : "ghost-variant"} data-state={on ? "State copy here" : "Other state"} />
        <span title={"Static plain copy"} placeholder={\`Static template copy\`} />
        <span title={status === "active" ? "Active title" : "Inactive title"} />
        <span title={\`Hello \${on ? "Template branch copy" : "Other template copy"}\`} />
        <span title={translate(on ? "Call argument copy" : "Other call copy")} />
        <span title={on ? "Prefix " + name : "Plain branch copy"} />
      </div>
    );
  `;
  assert.deepEqual(
    scanJsxAttrBranchSource(src).map((r: { text: string }) => r.text),
    [
      "Title branch copy",
      "Other title copy",
      // aria-hidden does not exclude attribute copy: the runtime
      // translates attributes on aria-hidden elements too.
      "Hidden element title",
      "Cancel",
      "Component label copy",
      "Cancel",
      // Parenthesized plain literals escape the static tier's
      // regexes, so this tier scans them; plain {"..."} and
      // {`...`} stay with check-i18n.mjs's static tier.
      "Parenthesized plain copy",
      "Active title",
      "Inactive title",
      "Plain branch copy",
    ],
  );
});
