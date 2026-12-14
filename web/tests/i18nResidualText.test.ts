/**
 * Residual i18n guard (round 47): branch/template/concat copy in
 * the positions earlier tiers do not scan — copy-bearing object
 * props ({ label: cond ? "Save" : "Cancel" }), non-tracked copy
 * attributes (message={…}, hint={…}), UI-sink calls
 * (notify.error(…), setError(…)), composed template literals and
 * string concatenation in any copy position (incl. JSX children
 * and tracked attributes), and prose template/concat in return /
 * variable positions. Round-47 audit (cross-checked against the
 * TypeScript compiler AST): branch 114 eligible / 24 in core /
 * 90 missing, template 175 patterns missing, concat 4 patterns
 * missing; those are pinned in the i18n-residual-*-baseline.json
 * shrink-only ratchets. See web/scripts/check-i18n-residual.mjs
 * header for scope, exclusions and documented residuals (static
 * expanded-position strings, branch strings in return/variable
 * positions, string arrays, throw/console copy, .astro).
 *
 * The planted tests build tiny temp src trees (plus temp
 * baselines) and prove the guard fails on new hardcoded copy in
 * each form and on stale/over-ceiling baseline entries, without
 * touching the real tree.
 *
 * Run with: node --test web/tests/i18nResidualText.test.ts
 * (or `pnpm check:i18n-residual` in web/ for the summary).
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
// @ts-expect-error plain .mjs guard script, no type declarations
import {
  checkResidualBranch,
  checkResidualTemplate,
  checkResidualConcat,
  scanResidualSource,
  isProsePattern,
  RESIDUAL_BRANCH_BASELINE_MAX,
  RESIDUAL_TEMPLATE_BASELINE_MAX,
  RESIDUAL_CONCAT_BASELINE_MAX,
} from "../scripts/check-i18n-residual.mjs";

function withTempTree(
  files: Record<string, string>,
  baselines: { branch?: string[]; template?: string[]; concat?: string[] },
  fn: (opts: {
    srcDir: string;
    branchBaselinePath: string;
    templateBaselinePath: string;
    concatBaselinePath: string;
  }) => void,
) {
  const dir = mkdtempSync(path.join(tmpdir(), "openproxy-i18n-residual-"));
  try {
    for (const [name, content] of Object.entries(files)) {
      writeFileSync(path.join(dir, name), content);
    }
    const paths = {
      srcDir: dir,
      branchBaselinePath: path.join(dir, "branch-baseline.json"),
      templateBaselinePath: path.join(dir, "template-baseline.json"),
      concatBaselinePath: path.join(dir, "concat-baseline.json"),
    };
    writeFileSync(paths.branchBaselinePath, JSON.stringify(baselines.branch ?? []));
    writeFileSync(paths.templateBaselinePath, JSON.stringify(baselines.template ?? []));
    writeFileSync(paths.concatBaselinePath, JSON.stringify(baselines.concat ?? []));
    fn(paths);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test("real tree: no new residual copy, baseline ratchets unchanged", () => {
  const branch = checkResidualBranch();
  const template = checkResidualTemplate();
  const concat = checkResidualConcat();
  assert.deepEqual(branch.errors, []);
  assert.deepEqual(template.errors, []);
  assert.deepEqual(concat.errors, []);
  // Round-47 audit numbers; missing/baseline may only shrink.
  assert.equal(RESIDUAL_BRANCH_BASELINE_MAX, 90);
  assert.equal(RESIDUAL_TEMPLATE_BASELINE_MAX, 175);
  assert.equal(RESIDUAL_CONCAT_BASELINE_MAX, 4);
  assert.ok(branch.stats.literals >= 114, `branch eligible: ${branch.stats.literals}`);
  assert.ok(branch.stats.missing <= 90, `branch missing: ${branch.stats.missing}`);
  assert.equal(branch.stats.baseline, branch.stats.missing);
  assert.ok(template.stats.missing <= 175, `template missing: ${template.stats.missing}`);
  assert.equal(template.stats.baseline, template.stats.missing);
  assert.ok(concat.stats.missing <= 4, `concat missing: ${concat.stats.missing}`);
  assert.equal(concat.stats.baseline, concat.stats.missing);
});

test("planted object-prop branch copy fails, naming string and location", () => {
  withTempTree(
    { "Planted.tsx": `export const o = { label: ok ? "Brand new branch copy" : "Save" };\n` },
    {},
    (opts) => {
      const { errors } = checkResidualBranch({
        srcDir: opts.srcDir,
        baselinePath: opts.branchBaselinePath,
      });
      assert.ok(
        errors.some(
          (e: string) =>
            e.includes('"Brand new branch copy"') && e.includes("Planted.tsx:1"),
        ),
        `expected a planted branch error, got: ${errors.join("; ")}`,
      );
      // "Save" is a core key, so it must not error.
      assert.ok(!errors.some((e: string) => e.includes('"Save"')));
    },
  );
});

test("planted template copy in JSX children and sink calls fails", () => {
  withTempTree(
    {
      "Planted.tsx":
        "export const P = ({ name }: { name: string }) => <p>{`Delete ${name} forever?`}</p>;\n" +
        "export const f = (err: string) => notify.error(`Saving failed badly: ${err}`);\n",
    },
    {},
    (opts) => {
      const { errors } = checkResidualTemplate({
        srcDir: opts.srcDir,
        baselinePath: opts.templateBaselinePath,
      });
      assert.ok(
        errors.some((e: string) => e.includes('"Delete {…} forever?"')),
        `expected a planted template error, got: ${errors.join("; ")}`,
      );
      assert.ok(
        errors.some((e: string) => e.includes('"Saving failed badly: {…}"')),
        `expected a planted sink template error, got: ${errors.join("; ")}`,
      );
    },
  );
});

test("planted concatenation copy fails in sink and return positions", () => {
  withTempTree(
    {
      "Planted.ts":
        'export const f = (err: string) => setError("Could not save because " + err);\n' +
        'export const g = (what: string) => { return "Your session expired. Sign in again to " + what + "."; };\n',
    },
    {},
    (opts) => {
      const { errors } = checkResidualConcat({
        srcDir: opts.srcDir,
        baselinePath: opts.concatBaselinePath,
      });
      assert.ok(
        errors.some((e: string) => e.includes('"Could not save because {…}"')),
        `expected a planted concat error, got: ${errors.join("; ")}`,
      );
      assert.ok(
        errors.some(
          (e: string) =>
            e.includes('"Your session expired. Sign in again to {…}."'),
        ),
        `expected a planted return concat error, got: ${errors.join("; ")}`,
      );
    },
  );
});

test("stale and over-ceiling baseline entries fail", () => {
  withTempTree(
    { "Planted.tsx": `export const o = { label: ok ? "Save" : "Cancel" };\n` },
    { branch: ["No longer present copy"] },
    (opts) => {
      const stale = checkResidualBranch({
        srcDir: opts.srcDir,
        baselinePath: opts.branchBaselinePath,
      });
      assert.ok(
        stale.errors.some((e: string) => e.includes("stale entry")),
        `expected a stale-entry error, got: ${stale.errors.join("; ")}`,
      );
      const overCeiling = checkResidualBranch({
        srcDir: opts.srcDir,
        baselinePath: opts.branchBaselinePath,
        baselineMax: 0,
      });
      assert.ok(
        overCeiling.errors.some((e: string) => e.includes("ratchet ceiling")),
        `expected a ceiling error, got: ${overCeiling.errors.join("; ")}`,
      );
    },
  );
});

test("already-guarded and non-copy forms are not rescanned", () => {
  const src = [
    // JSX-child and tracked-attribute branch strings: rounds 45/46.
    `export const A = () => <p>{ok ? "Child branch copy" : "Other child copy"}</p>;`,
    `export const B = () => <button title={ok ? "Attr branch copy" : "Other attr copy"} />;`,
    // Static expanded-position strings: documented residual.
    `export const o = { description: "Static description copy" };`,
    `export const f = () => notify.error("Static sink copy");`,
    // className templates and URL/config variable templates.
    "export const C = ({ x }: { x: string }) => <div className={`flex items-center ${x}`} />;",
    "export const url = `https://example.com/${path}`;",
    "export const file = `openproxy-backup-${id}.json`;",
    // Allowlisted composed pattern (variants already core keys).
    "export const D = ({ label }: { label: string }) => <a>{translate(`Skip past ${label}`)}</a>;",
    // data-i18n-skip and runtime skipTag children.
    "export const E = ({ x }: { x: string }) => <div data-i18n-skip>{`Skipped template ${x} copy`}</div>;",
    "export const F = ({ x }: { x: string }) => <code>{`Code template ${x} copy`}</code>;",
  ].join("\n");
  const found = scanResidualSource(src);
  assert.deepEqual(found.branch, []);
  assert.deepEqual(found.template, []);
  assert.deepEqual(found.concat, []);
});

test("scanner: sub-branch, wrapped plain and prose rules", () => {
  const found = scanResidualSource(
    "export const f = (ok: boolean) => notify.success(`Status is ${ok ? \"fully ready\" : \"not ready\"} now`);\n" +
      `export const o = { label: ("Wrapped plain copy") };\n`,
  );
  assert.deepEqual(
    found.branch.map((r: { text: string }) => r.text).sort(),
    ["Wrapped plain copy", "fully ready", "not ready"],
  );
  assert.deepEqual(
    found.template.map((r: { text: string }) => r.text),
    ["Status is {…} now"],
  );
  assert.equal(isProsePattern("Showing {…}-{…} of {…}"), true);
  assert.equal(isProsePattern("openproxy-db-{…}.json"), false);
  assert.equal(isProsePattern("https://example.com/{…}"), false);
  assert.equal(isProsePattern("npm install -g {…}"), false);
  assert.equal(isProsePattern("{…}/api/health"), false);
});
