/**
 * Unit tests for the U2 Sidebar update guidance
 * (web/src/shared/utils/updateGuidance.ts) and honest backend-error
 * extraction (web/src/shared/utils/backendError.ts). Run with:
 *
 *   node --test web/tests/updateGuidance.test.ts
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  UPDATE_APPLY_CMD,
  UPDATE_CHECK_CMD,
  buildUpdateGuidance,
} from "../src/shared/utils/updateGuidance.ts";
import {
  backendErrorMessage,
  isBackendFailure,
} from "../src/shared/utils/backendError.ts";

test("update commands surface the CLI check/apply flow", () => {
  assert.equal(UPDATE_CHECK_CMD, "openproxy settings update --check");
  assert.equal(UPDATE_APPLY_CMD, "openproxy settings update --apply");
});

test("guidance names versions and does not promise an in-app install", () => {
  const g = buildUpdateGuidance("v1.2.3", "1.2.2");
  assert.match(g.headline, /v1\.2\.3 is available/);
  assert.match(g.headline, /you are on v1\.2\.2/);
  assert.match(g.body, /can't install updates itself/);
  assert.equal(g.checkCmd, UPDATE_CHECK_CMD);
  assert.equal(g.applyCmd, UPDATE_APPLY_CMD);
  const all = `${g.headline} ${g.body}`;
  assert.doesNotMatch(all, /close OpenProxy and install/i);
  assert.doesNotMatch(all, /separate window/i);
  assert.doesNotMatch(all, /installing .* from npm/i);
});

test("guidance tolerates missing versions", () => {
  const g = buildUpdateGuidance(null);
  assert.match(g.headline, /new OpenProxy version/);
  assert.equal(buildUpdateGuidance(" 2.0.0 ").headline.includes("v2.0.0"), true);
});

test("backendErrorMessage extracts Rust error/message shapes", () => {
  // 501 honest not-wired
  assert.equal(
    backendErrorMessage(
      { error: "Version update not wired in Rust server" },
      "fallback",
    ),
    "Version update not wired in Rust server",
  );
  // 403 gated update
  assert.equal(
    backendErrorMessage(
      {
        success: false,
        message: "Update is only available in production build (9router CLI)",
      },
      "fallback",
    ),
    "Update is only available in production build (9router CLI)",
  );
  assert.equal(backendErrorMessage({}, "fallback"), "fallback");
  assert.equal(backendErrorMessage(null, "fallback"), "fallback");
  assert.equal(backendErrorMessage({ error: "  " }, "fallback"), "fallback");
  assert.equal(backendErrorMessage("nope", "fallback"), "fallback");
});

test("isBackendFailure treats !ok and success:false as failure", () => {
  assert.equal(isBackendFailure({ ok: false }, { error: "x" }), true);
  assert.equal(isBackendFailure({ ok: true }, { success: false }), true);
  assert.equal(isBackendFailure({ ok: true }, { success: true }), false);
  assert.equal(isBackendFailure({ ok: true }, {}), false);
  assert.equal(isBackendFailure({ ok: true }, null), false);
});
