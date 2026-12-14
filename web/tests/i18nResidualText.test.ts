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
 * Round 50 adds the position tier: static/branch leaves in
 * return / concise-arrow / scalar-variable / generic-assignment
 * positions (prose anywhere, or a copy-named target), template/
 * concat patterns in assignment/arrow positions, pinned in
 * i18n-residual-position-baseline.json (83 eligible / 43 in
 * core / 40 missing at introduction). console.* is scanned
 * into a dev-only inventory (142 unique) and deliberately not
 * gated — log lines are not UI copy and need no translation.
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
  checkResidualStatic,
  checkResidualImperative,
  checkResidualPosition,
  consoleDevLiterals,
  scanResidualSource,
  isProsePattern,
  isCopyNamedTarget,
  isPositionCopyCandidate,
  RESIDUAL_BRANCH_BASELINE_MAX,
  RESIDUAL_TEMPLATE_BASELINE_MAX,
  RESIDUAL_CONCAT_BASELINE_MAX,
  RESIDUAL_STATIC_BASELINE_MAX,
  RESIDUAL_IMPERATIVE_BASELINE_MAX,
  RESIDUAL_POSITION_BASELINE_MAX,
} from "../scripts/check-i18n-residual.mjs";

function withTempTree(
  files: Record<string, string>,
  baselines: {
    branch?: string[]; template?: string[]; concat?: string[];
    static?: string[]; imperative?: string[]; position?: string[];
  },
  fn: (opts: {
    srcDir: string;
    branchBaselinePath: string;
    templateBaselinePath: string;
    concatBaselinePath: string;
    staticBaselinePath: string;
    imperativeBaselinePath: string;
    positionBaselinePath: string;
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
      staticBaselinePath: path.join(dir, "static-baseline.json"),
      imperativeBaselinePath: path.join(dir, "imperative-baseline.json"),
      positionBaselinePath: path.join(dir, "position-baseline.json"),
    };
    writeFileSync(paths.branchBaselinePath, JSON.stringify(baselines.branch ?? []));
    writeFileSync(paths.templateBaselinePath, JSON.stringify(baselines.template ?? []));
    writeFileSync(paths.concatBaselinePath, JSON.stringify(baselines.concat ?? []));
    writeFileSync(paths.staticBaselinePath, JSON.stringify(baselines.static ?? []));
    writeFileSync(paths.imperativeBaselinePath, JSON.stringify(baselines.imperative ?? []));
    writeFileSync(paths.positionBaselinePath, JSON.stringify(baselines.position ?? []));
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
  // Concat: all 4 sites restructured in round 48, ceiling 0.
  assert.equal(RESIDUAL_BRANCH_BASELINE_MAX, 0); // round 48 promoted all 90
  assert.equal(RESIDUAL_TEMPLATE_BASELINE_MAX, 0); // round 48 restructured 128, round 49 the last 47 as full-sentence placeholder keys
  assert.equal(RESIDUAL_CONCAT_BASELINE_MAX, 0);
  assert.ok(branch.stats.literals >= 111, `branch eligible: ${branch.stats.literals}`); // 114 at round 47; template restructure removed 3
  assert.ok(branch.stats.missing <= 0, `branch missing: ${branch.stats.missing}`);
  assert.equal(branch.stats.baseline, branch.stats.missing);
  assert.equal(template.stats.missing, 0, `template missing: ${template.stats.missing}`);
  assert.equal(template.stats.baseline, template.stats.missing);
  assert.equal(concat.stats.missing, 0, `concat missing: ${concat.stats.missing}`);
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
    // Static expanded-position strings: round-48 static tier,
    // not the branch/template/concat tiers asserted below.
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

// --- Round 48: static + imperative expanded positions ---

test("real tree: static/imperative tiers pass their ratchets", () => {
  const statik = checkResidualStatic();
  const imperative = checkResidualImperative();
  assert.deepEqual(statik.errors, []);
  assert.deepEqual(imperative.errors, []);
  // Count-agnostic on purpose: concurrent residual-reduction
  // rounds move these numbers; the baseline file + ceiling in
  // the guard script are the ratchet, this only pins that the
  // baseline exactly covers the missing set within the ceiling.
  assert.equal(RESIDUAL_STATIC_BASELINE_MAX, 0); // round 50 promoted the final 91
  assert.equal(statik.stats.baseline, statik.stats.missing);
  assert.equal(statik.stats.missing, 0, `static missing: ${statik.stats.missing}`);
  assert.equal(imperative.stats.baseline, imperative.stats.missing);
  assert.ok(imperative.stats.missing <= RESIDUAL_IMPERATIVE_BASELINE_MAX);
});

test("planted static copy fails in expanded positions", () => {
  withTempTree(
    {
      "Planted.tsx": [
        `export const o = { description: "Brand new static description", desc: "Brand new desc copy", inputLabel: "Brand new input label" };`,
        `export const q = { "label": "Brand new quoted label" };`,
        `export const P = () => <Input hint="Brand new static hint" message={"Brand new static message"} ariaLabel="Brand new aria label" />;`,
        `export const f = () => notify.error("Brand new static sink copy");`,
        `export const g = () => setError("Brand new static error copy");`,
        `export const a = { description: ["Brand new array line one", "Brand new array line two"] };`,
        `export const n = { notes: ["Brand new note line here"] };`,
        `export const BULLETS = ["Brand new bullet line here"];`,
      ].join("\n") + "\n",
    },
    {},
    (opts) => {
      const { errors } = checkResidualStatic({
        srcDir: opts.srcDir,
        baselinePath: opts.staticBaselinePath,
      });
      for (const planted of [
        "Brand new static description", "Brand new desc copy",
        "Brand new input label", "Brand new quoted label",
        "Brand new static hint", "Brand new static message",
        "Brand new aria label", "Brand new static sink copy",
        "Brand new static error copy", "Brand new array line one",
        "Brand new array line two", "Brand new note line here",
        "Brand new bullet line here",
      ]) {
        assert.ok(
          errors.some((e: string) => e.includes(JSON.stringify(planted))),
          `expected a planted static error for ${planted}, got: ${errors.join("; ")}`,
        );
      }
    },
  );
});

test("planted imperative copy fails in throw/push/DOM/prompt positions", () => {
  withTempTree(
    {
      "Planted.ts": [
        `export const a = () => { throw new Error("Brand new thrown copy"); };`,
        "export const b = (status: number) => { throw new Error(`Brand new load failure (${status}).`); };",
        `export const c = (modes: string[]) => modes.push("Brand new pushed copy");`,
        `export const d = (el: HTMLElement) => { el.textContent = "Brand new DOM copy"; };`,
        `export const e = (el: HTMLElement) => { el.innerHTML = "<b>Brand new HTML copy</b> tail"; };`,
        `export const f = () => { document.title = "Brand new tab title"; };`,
        `export const g = (el: HTMLElement) => el.setAttribute("aria-label", "Brand new setAttribute copy");`,
        `export const h = () => window.prompt("Brand new prompt copy");`,
        `export const i = (ok: boolean) => { throw ok ? "Brand new branch throw" : "Other branch throw"; };`,
      ].join("\n") + "\n",
    },
    {},
    (opts) => {
      const { errors } = checkResidualImperative({
        srcDir: opts.srcDir,
        baselinePath: opts.imperativeBaselinePath,
      });
      for (const planted of [
        "Brand new thrown copy", "Brand new load failure ({…}).",
        "Brand new pushed copy", "Brand new DOM copy",
        "Brand new HTML copy", "Brand new tab title",
        "Brand new setAttribute copy", "Brand new prompt copy",
        "Brand new branch throw", "Other branch throw",
      ]) {
        assert.ok(
          errors.some((e: string) => e.includes(JSON.stringify(planted))),
          `expected a planted imperative error for ${planted}, got: ${errors.join("; ")}`,
        );
      }
    },
  );
});

test("static/imperative exclusions: owned tiers and non-copy stay unscanned", () => {
  const src = [
    // Owned by check-i18n.mjs: label:/title: statics, tracked
    // attribute statics, translate() statics (no double-pin).
    `export const o = { label: "Owned label copy", title: "Owned title copy" };`,
    `export const A = () => <button title="Owned tracked copy" placeholder={"Owned placeholder copy"} />;`,
    `export const t = () => translate("Owned translate copy");`,
    // Enum/config arrays and class lists are not copy.
    `export const e = { options: ["web", "news"], notes: ["auto", "on"] };`,
    `export const c = { text: "text-green-800 dark:text-green-400" };`,
    `export const p = { "title": "{{model}}" };`,
    // Ternary string branches are not quoted object keys.
    `export const s = (ok: boolean) => (ok ? "desc" : "asc");`,
    // router.push paths, console, data-i18n-skip static attrs.
    `export const r = (router: { push: (u: string) => void }) => router.push("/dashboard/providers");`,
    `export const l = () => console.error("Console only copy");`,
    `export const B = () => <div data-i18n-skip><Input hint="Skipped static hint" /></div>;`,
    // setAttribute for non-copy attributes.
    `export const m = (el: HTMLElement) => el.setAttribute("role", "Brand new role copy");`,
  ].join("\n");
  const found = scanResidualSource(src);
  assert.deepEqual(found.static, []);
  assert.deepEqual(found.imperative, []);
});

test("static/imperative stale and over-ceiling baseline entries fail", () => {
  withTempTree(
    { "Planted.ts": `export const o = { description: "Save" };\n` },
    { static: ["No longer present static copy"], imperative: ["No longer present imperative copy"] },
    (opts) => {
      const staleStatic = checkResidualStatic({
        srcDir: opts.srcDir,
        baselinePath: opts.staticBaselinePath,
      });
      assert.ok(
        staleStatic.errors.some((e: string) => e.includes("stale entry")),
        `expected a stale static error, got: ${staleStatic.errors.join("; ")}`,
      );
      const staleImperative = checkResidualImperative({
        srcDir: opts.srcDir,
        baselinePath: opts.imperativeBaselinePath,
      });
      assert.ok(
        staleImperative.errors.some((e: string) => e.includes("stale entry")),
        `expected a stale imperative error, got: ${staleImperative.errors.join("; ")}`,
      );
      const overCeiling = checkResidualStatic({
        srcDir: opts.srcDir,
        baselinePath: opts.staticBaselinePath,
        baselineMax: 0,
      });
      assert.ok(
        overCeiling.errors.some((e: string) => e.includes("ratchet ceiling")),
        `expected a ceiling error, got: ${overCeiling.errors.join("; ")}`,
      );
    },
  );
});

// --- Round 50: return/variable/assignment/arrow positions + console ---

test("real tree: position tier passes its ratchet, console is dev-only", () => {
  const position = checkResidualPosition();
  assert.deepEqual(position.errors, []);
  // Count-agnostic like the static tier: the baseline file +
  // ceiling in the guard script are the ratchet (83 eligible /
  // 43 in core / 40 missing at round-50 introduction).
  assert.equal(position.stats.baseline, position.stats.missing);
  assert.ok(position.stats.missing <= RESIDUAL_POSITION_BASELINE_MAX);
  assert.ok(position.stats.literals >= 40, `position eligible: ${position.stats.literals}`);
  // Console literals are inventoried, never gated: a large
  // dev-only set exists and none of it is in the baseline.
  assert.ok(consoleDevLiterals().size >= 100, `consoleDev: ${consoleDevLiterals().size}`);
});

test("planted position copy fails in return/var/assignment/arrow positions", () => {
  withTempTree(
    {
      "Planted.ts": [
        `export function a(ok: boolean) { return ok ? "Brand new return branch" : "Other return branch copy"; }`,
        `export function b() { return "Brand new return static copy"; }`,
        `export const c = () => "Brand new arrow copy";`,
        `export const modalTitle = ok ? "Brand new title" : "Save";`,
        `export const label = "Brandnewlabel";`,
        `export let message: string; message = "Brand new assigned message";`,
        `export const d = (state: any) => { state.errorMessage = "Brand new member error"; state["hint"] = "Brand new element hint"; };`,
        `export const e = (msg: string) => { msg += " and brand new fragment"; return msg; };`,
        `export const f = (label?: string) => { label ||= "Brand new default label"; return label; };`,
        `export function g(label = "Brand new param label") { return label; }`,
        `export const h = ({ message = "Brand new destructured message" }: any) => message;`,
        "export const i = (name: string) => { let firstError = \"\"; firstError = `Brand new failure for ${name} today`; return firstError; };",
        `export const j = (err: string) => { let text = ""; text = "Brand new concat failure: " + err; return text; };`,
        "export const heading = `Brandnew ${name}`;",
      ].join("\n") + "\n",
    },
    {},
    (opts) => {
      const { errors } = checkResidualPosition({
        srcDir: opts.srcDir,
        baselinePath: opts.positionBaselinePath,
      });
      for (const planted of [
        "Brand new return branch", "Other return branch copy",
        "Brand new return static copy", "Brand new arrow copy",
        "Brand new title", "Brandnewlabel",
        "Brand new assigned message", "Brand new member error",
        "Brand new element hint", "and brand new fragment",
        "Brand new default label", "Brand new param label",
        "Brand new destructured message",
        "Brand new failure for {…} today",
        "Brand new concat failure: {…}", "Brandnew {…}",
      ]) {
        assert.ok(
          errors.some((e: string) => e.includes(JSON.stringify(planted))),
          `expected a planted position error for ${planted}, got: ${errors.join("; ")}`,
        );
      }
      // "Save" is a core key, so it must not error.
      assert.ok(!errors.some((e: string) => e.includes('"Save"')));
    },
  );
});

test("position exclusions: enum/class/shell/example/console stay ungated", () => {
  const src = [
    // Single-word return/arrow literals: enum/status dominated.
    `export function a() { return "configured"; }`,
    `export const b = (ok: boolean) => (ok ? "ready" : "waiting");`,
    // Utility-class lists in variable/assignment positions.
    `export const cls = ok ? "border-red-300 bg-red-50 text-red-800" : "relative flex items-center gap-3 px-3";`,
    `export let bgClass: string; bgClass = "bg-red-500/10 border-red-500/30";`,
    // Shell commands and CSS declarations are displayed code.
    `export function c() { return "cargo install brandnewtool"; }`,
    `export const d = (el: any) => { el.style.cssText = "position:absolute;width:1px;"; };`,
    // Placeholder-named variables hold format examples.
    `export const credentialPlaceholder = ok ? "eyJhbGciOi..." : "xai-...";`,
    'export const PLACEHOLDER = "[\\n {\\"email\\": \\"a@example.com\\"}\\n]";',
    // Type-literal aliases are not assignments.
    `export type Label = "Brand new type literal";`,
    // Lowercase single tokens under copy-ish names: command/enum.
    `export const runHint = ok ? command : "hermes";`,
    `export const outputExt = ok ? "pcm" : "wav";`,
    `export let message: string; message = "failed";`,
    `export let label: string; label = "sign-in";`,
    // DOM sinks belong to the imperative tier, not position.
    `export const e = (el: HTMLElement) => { el.textContent = "Brand new DOM copy"; };`,
    `export const f = () => { document.title = "Brand new tab title"; };`,
    // Generic call arguments stay unscanned.
    `export const x = format("Brand new call argument copy");`,
    // Console output is dev-only: inventoried, never gated.
    `export const g = (err: unknown) => console.error("Brand new console copy", err);`,
    "export const h = (x: string) => console.log(`Brand new console template ${x}`);",
    `export const i = (ok: boolean) => window.console.warn(ok ? "Brand new console branch" : "Other console branch");`,
  ].join("\n");
  const found = scanResidualSource(src);
  assert.deepEqual(found.position, []);
  assert.deepEqual(
    found.consoleDev.map((r: { text: string }) => r.text).sort(),
    [
      "Brand new console branch", "Brand new console copy",
      "Brand new console template {…}", "Other console branch",
    ],
  );
  assert.ok(found.imperative.some((r: { text: string }) => r.text === "Brand new DOM copy"));
});

test("position eligibility: copy-named targets and prose rule", () => {
  assert.equal(isCopyNamedTarget("errorMessage"), true);
  assert.equal(isCopyNamedTarget("modalTitle"), true);
  assert.equal(isCopyNamedTarget("streamErr"), true);
  assert.equal(isCopyNamedTarget("outputExt"), false);
  assert.equal(isCopyNamedTarget("credentialPlaceholder"), false);
  assert.equal(isCopyNamedTarget("cssText"), false);
  assert.equal(isCopyNamedTarget("NAV_ITEM_BASE"), false);
  assert.equal(isPositionCopyCandidate("Save", "label"), true);
  assert.equal(isPositionCopyCandidate("failed", "message"), false);
  assert.equal(isPositionCopyCandidate("Brand new copy", null), true);
  assert.equal(isPositionCopyCandidate("configured", null), false);
  assert.equal(isPositionCopyCandidate("cargo install brandnewtool", null), false);
});

test("position stale and over-ceiling baseline entries fail", () => {
  withTempTree(
    { "Planted.ts": `export function a() { return "Save changes now"; }\n` },
    { position: ["No longer present position copy"] },
    (opts) => {
      const stale = checkResidualPosition({
        srcDir: opts.srcDir,
        baselinePath: opts.positionBaselinePath,
      });
      assert.ok(
        stale.errors.some((e: string) => e.includes("stale entry")),
        `expected a stale position error, got: ${stale.errors.join("; ")}`,
      );
      const overCeiling = checkResidualPosition({
        srcDir: opts.srcDir,
        baselinePath: opts.positionBaselinePath,
        baselineMax: 0,
      });
      assert.ok(
        overCeiling.errors.some((e: string) => e.includes("ratchet ceiling")),
        `expected a ceiling error, got: ${overCeiling.errors.join("; ")}`,
      );
    },
  );
});
