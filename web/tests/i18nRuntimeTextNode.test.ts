/**
 * i18n runtime text-node regression (round 40, pricing count-wait
 * flake): the runtime translator stores each text node's original
 * value and re-processes the whole body on mount/route change
 * (RuntimeI18nProvider double-RAF reloadTranslations). React updates
 * text in place on the same node (pricing stat "…" -> "112" once
 * GET /api/pricing lands), so a re-processing pass that ran after
 * the fetch reverted the stat to the stale "…" permanently — the
 * overview/chips from the same fetch summed to 112 while the stat
 * cards never matched, and React never rewrites a node it believes
 * already holds "112". Reproduced ~1-in-8 profile->pricing
 * navigations in headless Chromium before the fix.
 *
 * nextTrackedText must therefore adopt an in-place app update as
 * the new original, while a locale switch (current value still the
 * previously applied translation) re-translates the stored
 * original.
 *
 * Run with: node --test web/tests/i18nRuntimeTextNode.test.ts
 */
import { test } from "node:test";
import assert from "node:assert/strict";

import { nextTrackedText } from "../src/i18n/trackedText.ts";

const identity = (text: string) => text;
const es: Record<string, string> = {
  Providers: "Proveedores",
  "Total Models": "Total de modelos",
};
const toEs = (text: string) => es[text] ?? text;
const toEn = identity;

test("in-place app update is adopted, not reverted to the placeholder", () => {
  // Loading render: stat shows "…", first i18n pass tracks it.
  const first = nextTrackedText(undefined, "…", identity);
  assert.equal(first.value, "…");
  // Fetch lands; React rewrites the same text node to "112".
  // The mount/route re-processing pass must keep "112".
  const second = nextTrackedText(first, "112", identity);
  assert.equal(second.value, "112");
  assert.equal(second.originalText, "112");
  // And it stays adopted on later passes and further updates.
  assert.equal(nextTrackedText(second, "112", identity).value, "112");
  assert.equal(nextTrackedText(second, "113", identity).value, "113");
});

test("first pass translates and tracks the applied value", () => {
  const first = nextTrackedText(undefined, "Providers", toEs);
  assert.equal(first.value, "Proveedores");
  assert.equal(first.originalText, "Providers");
  assert.equal(first.appliedText, "Proveedores");
});

test("locale switch re-translates the stored original", () => {
  const spanish = nextTrackedText(undefined, "Total Models", toEs);
  assert.equal(spanish.value, "Total de modelos");
  // DOM still shows the applied Spanish text; switching back to
  // English must restore the original, not adopt the translation
  // as a new original.
  const english = nextTrackedText(spanish, spanish.appliedText, toEn);
  assert.equal(english.value, "Total Models");
  assert.equal(english.originalText, "Total Models");
});

test("in-place app update in a translated locale is adopted and translated", () => {
  const first = nextTrackedText(undefined, "Providers", toEs);
  // App replaces the label with new English text on the same node.
  const second = nextTrackedText(first, "Total Models", toEs);
  assert.equal(second.originalText, "Total Models");
  assert.equal(second.value, "Total de modelos");
});
