/**
 * Monaco aria skip guard (round 43).
 *
 * Once focus enters Monaco, Tab is captured for indentation and
 * leaving needs the undiscoverable Ctrl+M tab-focus toggle, so a
 * keyboard/screen-reader user tabbing through the Translator page
 * was trapped in each step editor on the way to the Load/Format/
 * Copy controls after it; every step editor also announced Monaco's
 * generic default label. MonacoEditor.tsx now renders the
 * DashboardLayout skip-link pattern around every editor (visually
 * hidden link before it, revealed on focus, jumping to a
 * tabIndex={-1} target after it) and TranslatorPageClient passes a
 * per-step options.ariaLabel, which labels both Monaco's focusable
 * textarea and the skip link.
 *
 * Source guards, same approach as monacoI18nSkip.test.ts /
 * ariaLiveRegions.test.ts: no jsdom in this repo and MonacoEditor
 * pulls in the full monaco bundle, so it cannot render under
 * `node --test`; pin the wiring so it cannot silently regress.
 *
 * Run with: node --test web/tests/monacoAriaSkip.test.ts
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const WEB = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SRC = path.join(WEB, "src");
const monacoEditor = readFileSync(
  path.join(SRC, "components/MonacoEditor.tsx"),
  "utf8",
);

test("skip link before the editor jumps to a focusable target after it", () => {
  const link = monacoEditor.indexOf('href={`#${afterId}`}');
  const editor = monacoEditor.indexOf("<Editor");
  const target = monacoEditor.indexOf("id={afterId}");
  assert.ok(link !== -1, "skip link hrefs the generated after-id");
  assert.ok(editor !== -1, "editor rendered");
  assert.ok(target !== -1, "after-target carries the same id");
  assert.ok(link < editor && editor < target, "link, editor, target in DOM order");
  assert.match(
    monacoEditor,
    /<span id=\{afterId\} tabIndex=\{-1\}/,
    "target takes programmatic focus like #main-content (tabIndex -1)",
  );
});

test("skip link is visually hidden until focused, like the layout skip link", () => {
  const layout = readFileSync(
    path.join(SRC, "shared/components/layouts/DashboardLayout.tsx"),
    "utf8",
  );
  for (const cls of ["sr-only", "focus:not-sr-only", "focus:absolute"]) {
    assert.ok(layout.includes(cls), `layout skip link uses ${cls}`);
    assert.ok(monacoEditor.includes(cls), `Monaco skip link uses ${cls}`);
  }
});

test("after-id is unique per editor instance and fragment-safe", () => {
  assert.match(
    monacoEditor,
    /const afterId = `monaco-after-\$\{useId\(\)\.replace\(\/:\/g, ""\)\}`;/,
    "useId per instance (several editors per page), colons stripped for the href",
  );
});

test("skip link names the editor from the caller's ariaLabel", () => {
  assert.ok(
    monacoEditor.includes("props.options?.ariaLabel"),
    "label read from the same option that labels Monaco's textarea",
  );
  assert.ok(
    monacoEditor.includes("`Skip past ${label}`"),
    "named skip text when labelled",
  );
  assert.ok(
    monacoEditor.includes('"Skip past editor"'),
    "generic skip text fallback when unlabelled",
  );
});

test("every MonacoEditor caller passes a distinguishing ariaLabel", () => {
  const callers: string[] = [];
  const walk = (dir: string) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(full);
      else if (/\.(ts|tsx|astro)$/.test(entry.name)) {
        const src = readFileSync(full, "utf8");
        if (src.includes("MonacoEditor") && !full.endsWith("MonacoEditor.tsx")) {
          callers.push(full);
          assert.match(
            src,
            /ariaLabel:/,
            `${path.relative(SRC, full)} renders Monaco without an ariaLabel`,
          );
        }
      }
    }
  };
  walk(SRC);
  assert.ok(callers.length >= 1, "at least the Translator caller exists");
});

test("Translator step editors are labelled per step", () => {
  const translator = readFileSync(
    path.join(SRC, "components/TranslatorPageClient.tsx"),
    "utf8",
  );
  assert.ok(
    translator.includes("ariaLabel: `${step.label} editor`"),
    "each of the step editors announces its own step, not Monaco's default",
  );
});

test("composed skip-link/editor strings route through translate()", () => {
  // Concatenation alone never matches a literal-map key, and the
  // ariaLabel lands inside the data-i18n-skip wrapper where the
  // runtime attribute pass will not reach it, so both strings must
  // be translated explicitly and re-rendered on locale change.
  assert.ok(
    monacoEditor.includes("translate(`Skip past ${label}`)"),
    "named skip text translated as a whole composed string",
  );
  assert.ok(
    monacoEditor.includes('translate("Skip past editor")'),
    "generic skip text translated (explicit literal: check-i18n pins it as core)",
  );
  assert.ok(
    monacoEditor.includes("ariaLabel: translate(label)"),
    "editor ariaLabel translated before Monaco puts it in the skip wrapper",
  );
  assert.ok(
    monacoEditor.includes("onLocaleChange("),
    "locale switch re-renders so link text + ariaLabel re-translate",
  );
});

test("every composed step string is a core key translated in all locales", () => {
  // Derive the composed strings from the Translator steps the same
  // way the components compose them, so adding/renaming a step
  // without promoting its editor/skip strings fails here instead of
  // silently falling back to English (dynamic translate() call
  // sites cannot be scanned by check-i18n).
  const translator = readFileSync(
    path.join(SRC, "components/TranslatorPageClient.tsx"),
    "utf8",
  );
  const steps = [...translator.matchAll(/label: "([^"]+)"/g)].map((m) => m[1]);
  assert.ok(steps.length >= 7, `expected the translator steps, got ${steps}`);
  const composed = [
    ...steps.map((step) => `${step} editor`),
    ...steps.map((step) => `Skip past ${step} editor`),
    "Skip past editor",
  ];
  const core = new Set(
    JSON.parse(readFileSync(path.join(WEB, "scripts/i18n-core-keys.json"), "utf8")),
  );
  const literalsDir = path.join(WEB, "public/i18n/literals");
  const locales = readdirSync(literalsDir).filter((f) => f.endsWith(".json"));
  assert.ok(locales.length >= 30, `expected all locale files, got ${locales.length}`);
  for (const key of composed) {
    assert.ok(core.has(key), `${JSON.stringify(key)} is not a core i18n key`);
    for (const file of locales) {
      const map = JSON.parse(readFileSync(path.join(literalsDir, file), "utf8"));
      assert.ok(
        typeof map[key] === "string" && map[key].trim() && map[key] !== key,
        `${file}: ${JSON.stringify(key)} missing or left as English`,
      );
    }
  }
});
