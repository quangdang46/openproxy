/**
 * Unit tests for web/src/components/media-providers/exampleModel.ts —
 * the default-model sync behind useSyncedDefaultModel (exampleShared).
 * The catalog loads async, so cards start with selectedModel="" and
 * must adopt the first catalog model when it arrives, without ever
 * overwriting an explicit user selection. Run with:
 *
 *   node --test web/tests/exampleModel.test.ts
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import { defaultModelSelection } from "../src/components/media-providers/exampleModel.ts";

const models = [{ id: "model-a" }, { id: "model-b" }];

test("empty selection syncs to first catalog model on load", () => {
  assert.equal(defaultModelSelection("", models, false), "model-a");
});

test("no models yet: nothing to sync", () => {
  assert.equal(defaultModelSelection("", [], false), null);
});

test("non-empty selection is preserved", () => {
  assert.equal(defaultModelSelection("model-b", models, false), null);
  assert.equal(defaultModelSelection("typed-manually", models, false), null);
});

test("explicit user selection is never overwritten, even if cleared", () => {
  assert.equal(defaultModelSelection("", models, true), null);
  assert.equal(defaultModelSelection("model-b", models, true), null);
});
